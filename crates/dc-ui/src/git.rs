// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The repositories the panels are in (ADR-000172). Each has one
//! [`Repository`], shared by all panels, that reads its status off the UI
//! thread and again when something changes.

use std::{
    collections::HashMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use dc_core::WatchEvent;
use dc_dnd::Staging;
use dc_git::{Activity, Git, GitError, Mark, Repo, Status, Version};
use dc_vfs_local::watch::LocalWatch;
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    App, AppContext as _, BorrowAppContext as _, Context, Entity, Global, Image, ImageFormat, Task,
    WeakEntity, Window,
};

use crate::{
    config::Config,
    i18n::{tr, trf},
    workspace::{SideId, Workspace},
};

/// Time from the end of a look at a repository to the next one: this, or
/// longer if looking takes long.
const SHORTEST_GAP: Duration = Duration::from_secs(1);
const LONGEST_GAP: Duration = Duration::from_secs(30);

fn gap(took: Duration) -> Duration {
    (took * 5).clamp(SHORTEST_GAP, LONGEST_GAP)
}

/// Why a repository has no status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    /// Its configuration names programs, and the user has not said yes.
    NotTrusted,
    /// git's own words.
    Refused(String),
    /// There is no git: as if there were no repository.
    NoGit,
}

/// A repository shown in a panel.
pub(crate) struct Repository {
    repo: Repo,
    status: Option<Arc<Status>>,
    problem: Option<Problem>,
    running: bool,
    /// Something changed while git was looking.
    again: bool,
    /// When the last look ended, and how long it took.
    ended: Option<Instant>,
    took: Duration,
    /// An operation with the server is running.
    pub(crate) busy: bool,
    /// Waits for the next look.
    timer: Option<Task<()>>,
    watch: Option<LocalWatch>,
    /// Takes what the watch reports.
    _changes: Task<()>,
    changed: mpsc::UnboundedSender<()>,
}

/// All that are shown, by their root.
#[derive(Default)]
struct Repositories(HashMap<PathBuf, WeakEntity<Repository>>);

impl Global for Repositories {}

/// The one for `repo`, for as long as somebody keeps it.
pub(crate) fn repository(repo: Repo, cx: &mut App) -> Entity<Repository> {
    let known = &cx.default_global::<Repositories>().0;
    if let Some(found) = known.get(&repo.root).and_then(WeakEntity::upgrade)
        && found.read(cx).repo == repo
    {
        return found;
    }
    let root = repo.root.clone();
    let new = cx.new(|cx| Repository::new(repo, cx));
    let known = &mut cx.default_global::<Repositories>().0;
    known.retain(|_, repository| repository.upgrade().is_some());
    known.insert(root, new.downgrade());
    new
}

impl Repository {
    fn new(repo: Repo, cx: &mut Context<Self>) -> Self {
        let (changed, mut changes) = mpsc::unbounded();
        let task = cx.spawn(async move |this, cx| {
            while changes.next().await.is_some() {
                if this.update(cx, |this, cx| this.look(cx)).is_err() {
                    break;
                }
            }
        });
        Self {
            repo,
            status: None,
            problem: None,
            running: false,
            again: false,
            ended: None,
            took: Duration::ZERO,
            busy: false,
            timer: None,
            watch: None,
            _changes: task,
            changed,
        }
    }

    pub(crate) fn repo(&self) -> &Repo {
        &self.repo
    }

    pub(crate) fn root(&self) -> &Path {
        &self.repo.root
    }

    pub(crate) fn status(&self) -> Option<&Arc<Status>> {
        self.status.as_ref()
    }

    /// Reads the status again: now, or soon if that was just done.
    pub(crate) fn look(&mut self, cx: &mut Context<Self>) {
        if self.running {
            self.again = true;
            return;
        }
        if self.timer.is_some() {
            return;
        }
        let wait = self.ended.map_or(Duration::ZERO, |at| {
            gap(self.took).saturating_sub(at.elapsed())
        });
        if wait.is_zero() {
            return self.look_now(cx);
        }
        self.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |this, cx| {
                this.timer = None;
                this.look_now(cx);
            })
            .ok();
        }));
    }

    pub(crate) fn look_now(&mut self, cx: &mut Context<Self>) {
        if self.running {
            self.again = true;
            return;
        }
        self.running = true;
        self.again = false;
        let settings = &Config::get(cx).settings;
        let program = settings.git.program.clone();
        let trusted = is_trusted(&settings.git, &self.repo.root);
        let filter = settings.auto_refresh.watch_filter(Some(&self.repo.root));
        // First the watch, so that no change falls in between.
        let sink = (self.watch.is_none() && !filter.is_empty()).then(|| self.changed.clone());
        let repo = self.repo.clone();
        let work = crate::location::file_task(move || {
            let watch = sink.and_then(|sink| watch(&repo, sink));
            let started = Instant::now();
            let status = match git(&program) {
                Some(git) => git.status(&repo, trusted).map_err(|err| match err {
                    GitError::NotTrusted => Problem::NotTrusted,
                    err => Problem::Refused(err.to_string()),
                }),
                None => Err(Problem::NoGit),
            };
            (watch, status, started.elapsed())
        });
        cx.spawn(async move |this, cx| {
            let (watch, status, took) = work.await;
            this.update(cx, |this, cx| {
                if watch.is_some() {
                    this.watch = watch;
                }
                tracing::debug!(root = %this.repo.root.display(), ?took, "git status");
                this.running = false;
                this.ended = Some(Instant::now());
                this.took = took;
                let (status, problem) = match status {
                    Ok(status) => (Some(status), None),
                    Err(problem) => (None, Some(problem)),
                };
                if this.status.as_deref() != status.as_ref() || this.problem != problem {
                    if let Some(Problem::Refused(text)) = &problem {
                        tracing::debug!("git: {text}");
                    }
                    this.status = status.map(Arc::new);
                    this.problem = problem;
                    cx.notify();
                }
                if std::mem::take(&mut this.again) {
                    this.look(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn is_untrusted(&self) -> bool {
        self.problem == Some(Problem::NotTrusted)
    }

    /// For the line under the panel: the branch, or what is wrong.
    pub(crate) fn line(&self) -> Option<String> {
        if let Some(problem) = &self.problem {
            return match problem {
                Problem::NotTrusted => Some(tr("git: not trusted").to_owned()),
                Problem::Refused(_) => Some(tr("git: error").to_owned()),
                Problem::NoGit => None,
            };
        }
        self.status.as_deref().map(head_line)
    }
}

/// "main ↑2 ↓1 merging".
fn head_line(status: &Status) -> String {
    let head = &status.head;
    let mut line = match (&head.branch, &head.commit) {
        (Some(branch), _) => branch.clone(),
        (None, Some(commit)) => format!("({})", commit.get(..8).unwrap_or(commit)),
        (None, None) => String::new(),
    };
    if let Some((ahead, behind)) = head.ahead_behind {
        for (sign, count) in [("↑", ahead), ("↓", behind)] {
            if count > 0 {
                line.push_str(&format!(" {sign}{count}"));
            }
        }
    }
    if let Some(activity) = status.activity {
        line.push(' ');
        line.push_str(match activity {
            Activity::Merge => tr("merging"),
            Activity::Rebase => tr("rebasing"),
            Activity::CherryPick => tr("cherry-picking"),
            Activity::Revert => tr("reverting"),
            Activity::Bisect => tr("bisecting"),
        });
    }
    line
}

pub(crate) fn is_trusted(settings: &dc_config::Git, root: &Path) -> bool {
    root.to_str()
        .is_some_and(|root| settings.trusted.iter().any(|t| t == root))
}

/// The git program, looked for until there is one.
pub(crate) fn git(configured: &str) -> Option<Git> {
    static FOUND: Mutex<Option<(String, Git)>> = Mutex::new(None);
    let mut found = FOUND.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((of, git)) = &*found
        && of == configured
    {
        return Some(git.clone());
    }
    let git = Git::locate(configured)?;
    *found = Some((configured.to_owned(), git.clone()));
    Some(git)
}

/// Tells `sink` when git has done something in `repo`.
fn watch(repo: &Repo, sink: mpsc::UnboundedSender<()>) -> Option<LocalWatch> {
    let matters = |name: &OsStr| dc_git::repo::matters(name);
    let report = Box::new(move |events: Vec<WatchEvent>| {
        let any = events.iter().any(|event| match event {
            WatchEvent::Created(name) | WatchEvent::Changed(name) | WatchEvent::Deleted(name) => {
                matters(name)
            }
            WatchEvent::Renamed { from, to } => matters(from) || matters(to),
            WatchEvent::SelfDeleted | WatchEvent::NeedReload => true,
        });
        if any {
            let _ = sink.unbounded_send(());
        }
    });
    let filter = dc_core::WatchFilter::all();
    dc_vfs_local::watch::watch(&repo.git_dir, filter, report)
        .inspect_err(|err| tracing::debug!("git folder not watched: {err}"))
        .ok()
}

/// Whether `path` is on another computer. Reads the list of mounts.
pub(crate) fn on_network(path: &Path) -> bool {
    let drives = dc_platform::mounts::drives();
    is_on_network(path, &drives)
}

fn is_on_network(path: &Path, drives: &[dc_platform::mounts::Drive]) -> bool {
    if cfg!(windows) && path.to_string_lossy().starts_with(r"\\") {
        return true;
    }
    drives
        .iter()
        .filter(|drive| path.starts_with(&drive.path))
        .max_by_key(|drive| drive.path.components().count())
        .is_some_and(|drive| drive.is_network())
}

/// The sign in the corner of an icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Sign {
    Status(Mark),
    /// The folder is a repository of its own.
    Repository,
}

impl Sign {
    /// In words, for the tooltip.
    pub(crate) fn text(self, folder: bool) -> &'static str {
        match self {
            Self::Repository => tr("repository"),
            Self::Status(mark) => match (mark, folder) {
                (Mark::Conflict, false) => tr("conflict"),
                (Mark::Conflict, true) => tr("has conflicts"),
                (Mark::Mixed, _) => tr("staged, changed again"),
                (Mark::Changed, false) => tr("changed"),
                (Mark::Changed, true) => tr("has changed files"),
                (Mark::Staged, false) => tr("staged"),
                (Mark::Staged, true) => tr("has staged files"),
                (Mark::Untracked, false) => tr("untracked"),
                (Mark::Untracked, true) => tr("has untracked files"),
            },
        }
    }

    /// The picture. All differ in shape too, not only in colour.
    fn svg(self, dark: bool) -> String {
        const GREEN: &str = "#16a34a";
        const ORANGE: &str = "#ea7a0c";
        const PLUS: &str = "M8 1.6v12.8M1.6 8h12.8";
        let disc = |color: &str| format!(r#"<circle cx="8" cy="8" r="6.6" fill="{color}"/>"#);
        let line = |path: &str| {
            format!(
                r##"<path d="{path}" fill="none" stroke="#fff" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"/>"##
            )
        };
        let sign = match self {
            Self::Status(Mark::Conflict) => format!(
                r##"<path d="M8 .9 15.4 14.6H.6Z" fill="#dc2626" stroke="#dc2626" stroke-linejoin="round"/>{}"##,
                line("M8 6v3.4M8 12.4v.1")
            ),
            Self::Status(Mark::Changed) => disc(ORANGE),
            Self::Status(Mark::Mixed) => format!(
                r#"{}<path d="M8 1.4a6.6 6.6 0 0 0 0 13.2Z" fill="{GREEN}"/>"#,
                disc(ORANGE)
            ),
            Self::Status(Mark::Staged) => {
                format!("{}{}", disc(GREEN), line("M4.9 8.3 7.2 10.6 11.2 5.9"))
            }
            // Without a disc: in one, a plus this small looks like a ring.
            Self::Status(Mark::Untracked) => {
                format!(
                    r#"<path d="{PLUS}" fill="none" stroke="{}" stroke-width="4"/>"#,
                    // Not blue: folders are.
                    if dark { "#d08bff" } else { "#9333ea" }
                )
            }
            Self::Repository => format!(
                r##"<rect x="1.4" y="1.4" width="13.2" height="13.2" rx="3" fill="#6b7280"/>{}"##,
                line("M5.5 4.5v7M10.5 4.8v.4c0 2.6-5 1.6-5 4.6")
            ),
        };
        // An edge apart from the icon below.
        let edge = if dark { "#1c1c1f" } else { "#fff" };
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="-1 -1 18 18"><g stroke="{edge}" stroke-width="3" stroke-linejoin="round">{}</g>{sign}</svg>"#,
            match self {
                Self::Status(Mark::Conflict) => r#"<path d="M8 .9 15.4 14.6H.6Z"/>"#,
                Self::Status(Mark::Untracked) =>
                    r#"<path d="M8 1.6v12.8M1.6 8h12.8" stroke-width="7"/>"#,
                Self::Repository => r#"<rect x="1.4" y="1.4" width="13.2" height="13.2" rx="3"/>"#,
                _ => r#"<circle cx="8" cy="8" r="6.6"/>"#,
            }
        )
    }

    pub(crate) fn picture(self, dark: bool) -> Arc<Image> {
        type Pictures = HashMap<(Sign, bool), Arc<Image>>;
        static PICTURES: LazyLock<Mutex<Pictures>> = LazyLock::new(Default::default);
        let mut pictures = PICTURES.lock().unwrap_or_else(|e| e.into_inner());
        let picture = pictures.entry((self, dark)).or_insert_with(|| {
            let svg = self.svg(dark).into_bytes();
            Arc::new(Image::from_bytes(ImageFormat::Svg, svg))
        });
        picture.clone()
    }
}

pub(crate) const NO_REPOSITORY: &str = "This folder is not in a git repository";
pub(crate) const NO_GIT: &str = "git is not installed, or not found";

/// What to compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Comparison {
    /// The working file with the last commit.
    Head,
    /// The working file with what is staged.
    Index,
    /// What is staged with the last commit.
    Staged,
}

pub(crate) fn error_text(err: GitError) -> String {
    match err {
        GitError::NotTrusted => tr("git: not trusted").to_owned(),
        err => err.to_string(),
    }
}

/// The two files to compare, the older one first; `None` if they are equal.
fn sides(
    git: &Git,
    repo: &Repo,
    trusted: bool,
    comparison: Comparison,
    file: &Path,
    staging: &Staging,
) -> Result<Option<[PathBuf; 2]>, String> {
    let dir = staging.session_dir(uuid::Uuid::new_v4());
    let made = (|| {
        crate::copies::make_private_dir(&dir).map_err(|err| err.to_string())?;
        let extract = |version| {
            git.extract(repo, trusted, version, file, &dir)
                .map_err(error_text)
        };
        let working = || {
            let path = repo.root.join(file);
            if path.symlink_metadata().is_ok() {
                return Ok(path);
            }
            // Deleted: an empty one stands for it.
            let empty = dir.join(file.file_name().unwrap_or_default());
            std::fs::write(&empty, "").map_err(|err| err.to_string())?;
            Ok::<_, String>(empty)
        };
        let pair = match comparison {
            Comparison::Head => [extract(Version::Head)?, working()?],
            Comparison::Index => [extract(Version::Staged)?, working()?],
            Comparison::Staged => [extract(Version::Head)?, extract(Version::Staged)?],
        };
        let equal = same_contents(&pair[0], &pair[1]).map_err(|err| err.to_string())?;
        Ok((!equal).then_some(pair))
    })();
    if !matches!(made, Ok(Some(_))) {
        let _ = std::fs::remove_dir_all(&dir);
    }
    made
}

pub(crate) fn same_contents(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::io::{BufReader, Read as _};
    let (a, b) = (std::fs::File::open(a)?, std::fs::File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut a, mut b) = (BufReader::new(a).bytes(), BufReader::new(b).bytes());
    loop {
        match (a.next().transpose()?, b.next().transpose()?) {
            (None, None) => return Ok(true),
            (x, y) if x != y => return Ok(false),
            _ => {}
        }
    }
}

/// Gets the two files for `comparison` of `file` (from the root) ready, off
/// the UI thread.
pub(crate) fn compare_task(
    repo: &Repo,
    comparison: Comparison,
    file: PathBuf,
    cx: &App,
) -> impl Future<Output = Result<Option<[PathBuf; 2]>, String>> + use<> {
    let settings = &Config::get(cx).settings.git;
    let trusted = is_trusted(settings, &repo.root);
    let (program, repo) = (settings.program.clone(), repo.clone());
    crate::location::file_task(move || {
        let git = git(&program).ok_or_else(|| tr(NO_GIT).to_owned())?;
        let staging = Staging::default_location();
        sides(&git, &repo, trusted, comparison, &file, &staging)
    })
}

/// Remembers that the user trusts the repository at `root`.
pub(crate) fn trust(root: &Path, cx: &mut App) -> Result<(), String> {
    let name = root.to_str().map(str::to_owned).ok_or_else(|| {
        tr("The name of this folder is not valid text; it cannot be trusted").to_owned()
    })?;
    cx.update_global::<Config, _>(|config, _| {
        let trusted = &mut config.settings.git.trusted;
        if !trusted.contains(&name) {
            trusted.push(name);
        }
        config.save()
    })
    .map_err(|err| trf!("Not saved: {err}", err))
}

impl Workspace {
    /// `cm_GitDiffHead`, `cm_GitDiffIndex`, `cm_GitDiffStaged`: versions of
    /// the file under the cursor in the external diff tool.
    pub(crate) fn git_compare(&mut self, comparison: Comparison, cx: &mut Context<Self>) {
        let panel = self.active_panel().read(cx);
        let Some(repository) = panel.repository() else {
            return self.show_message(tr(NO_REPOSITORY).into(), cx);
        };
        let row = panel.model().cursor_row();
        let is_file = row.is_some_and(|row| !row.entry.is_dir_like());
        let Some((file, _)) = panel.git_file(cx).filter(|_| is_file) else {
            return self.show_message(tr("Put the cursor on a file to compare").into(), cx);
        };
        let name = file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let work = compare_task(repository.read(cx).repo(), comparison, file, cx);
        cx.spawn(async move |this, cx| {
            let sides = work.await;
            this.update(cx, |this, cx| match sides {
                Ok(Some(paths)) => this.run_differ(&paths, false, cx),
                Ok(None) => this.show_message(trf!("{name}: no differences", name), cx),
                Err(err) => this.show_message(format!("{name}: {err}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// A click on the line of [`Repository::line`]: what is wrong, and the
    /// question whether to trust the repository.
    pub(crate) fn show_git_problem(
        &mut self,
        side: SideId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = self.side_panel(side).clone();
        let Some(repository) = panel.read(cx).repository().cloned() else {
            return self.show_message(tr(NO_REPOSITORY).into(), cx);
        };
        let read = repository.read(cx);
        let root = read.root().to_owned();
        match read.problem.clone() {
            None => self.show_message(tr("This repository needs no permission").into(), cx),
            Some(Problem::NoGit) => self.show_message(tr(NO_GIT).into(), cx),
            Some(Problem::Refused(text)) => self.show_message(text, cx),
            Some(Problem::NotTrusted) => {
                let name = root.display().to_string();
                let question = trf!(
                    "Trust the repository {name}? Its configuration names programs that git \
                     would run to read the status. Only say yes if you know where it is from.",
                    name
                );
                self.open_confirm(
                    question,
                    move |this, _, cx| {
                        if let Err(err) = trust(&root, cx) {
                            this.show_message(err, cx);
                        }
                        repository.update(cx, |repository, cx| repository.look(cx));
                    },
                    window,
                    cx,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> String {
        head_line(&Status::parse(text.replace('|', "\0").as_bytes()))
    }

    #[test]
    fn the_line_under_the_panel() {
        assert_eq!(line("# branch.oid 1|# branch.head main"), "main");
        assert_eq!(line("# branch.head main|# branch.ab +0 -0"), "main");
        assert_eq!(line("# branch.head main|# branch.ab +2 -1"), "main ↑2 ↓1");
        assert_eq!(
            line("# branch.oid 0123456789ab|# branch.head (detached)"),
            "(01234567)"
        );
        let mut status = Status::parse(b"# branch.head main");
        status.activity = Some(Activity::Merge);
        assert_eq!(head_line(&status), "main merging");
    }

    #[test]
    fn slow_repositories_are_looked_at_less_often() {
        assert_eq!(gap(Duration::from_millis(20)), SHORTEST_GAP);
        assert_eq!(gap(Duration::from_secs(2)), Duration::from_secs(10));
        assert_eq!(gap(Duration::from_secs(60)), LONGEST_GAP);
    }

    #[test]
    fn the_sides_of_a_comparison() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let run = |args: &[&str]| {
            let done = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
                .args(args)
                .output()
                .unwrap();
            assert!(done.status.success(), "git {args:?}");
        };
        std::fs::create_dir(&root).unwrap();
        let file = root.join("a");
        run(&["init", "-q"]);
        std::fs::write(&file, "one").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "one"]);
        std::fs::write(&file, "two").unwrap();

        let git = Git::locate("").unwrap();
        let repo = dc_git::find(&root).unwrap().repo;
        let staging = Staging::at(temp.path().join("staging"));
        let texts = |comparison| {
            let name = Path::new("a");
            let sides = sides(&git, &repo, false, comparison, name, &staging);
            let read = |path: PathBuf| std::fs::read_to_string(path).unwrap();
            sides.unwrap().map(|pair| pair.map(read))
        };
        let pair = |a: &str, b: &str| Some([a.to_owned(), b.to_owned()]);
        assert_eq!(texts(Comparison::Staged), None);
        // Nothing is left of a comparison there was no need for.
        assert_eq!(std::fs::read_dir(staging.root()).unwrap().count(), 0);
        assert_eq!(texts(Comparison::Head), pair("one", "two"));
        run(&["add", "a"]);
        assert_eq!(texts(Comparison::Index), None);
        std::fs::write(&file, "three").unwrap();
        assert_eq!(texts(Comparison::Head), pair("one", "three"));
        assert_eq!(texts(Comparison::Index), pair("two", "three"));
        assert_eq!(texts(Comparison::Staged), pair("one", "two"));
        std::fs::remove_file(&file).unwrap();
        assert_eq!(texts(Comparison::Head), pair("one", ""));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn network_drives() {
        let drives = dc_platform::mounts::parse_mountinfo(
            "1 0 8:1 / / rw - ext4 /dev/sda1 rw\n\
             2 1 0:40 / /mnt/share rw - nfs4 server:/x rw\n\
             3 2 8:2 / /mnt/share/disk rw - ext4 /dev/sdb1 rw\n",
        );
        let network = |path: &str| is_on_network(Path::new(path), &drives);
        assert!(!network("/home/me"));
        assert!(network("/mnt/share/project"));
        assert!(!network("/mnt/shared"));
        assert!(!network("/mnt/share/disk/project"));
    }
}
