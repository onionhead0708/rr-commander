// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A commit of a repository shown like a folder (ADR-000170):
//! `git:///home/me/project@main(1a2b3c4d5e6f)/src`.

use std::{
    ffi::OsString,
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, RwLock},
    time::SystemTime,
};

use dc_core::{Control, EntryKind, FileEntry, FileSource, Listing, SourceError};
use dc_dnd::{Cancel, FilePromise, Staging};
use dc_git::{GitError, Name, Named, Repo, Snapshot, Status};
use dc_vfs_local::LocalFileSource;
use gpui::{Context, Window};

use crate::{
    config::Config,
    git::{NO_GIT, error_text, git, is_trusted, no_repository},
    i18n::{tr, trf},
    location::Location,
    pick_list::Picked,
    workspace::Workspace,
};

pub(crate) const SCHEME: &str = "git://";

/// So much of a commit's number is shown. Enough for the largest
/// repositories.
const DIGITS: usize = 12;

/// So many commits are offered.
const COMMITS: usize = 300;

/// A commit of a repository.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GitVersion {
    /// The top folder of the repository.
    pub root: PathBuf,
    /// What the user chose it by. It may be the name of another commit by
    /// now. Empty for a commit's number.
    pub name: String,
    /// The start of the commit's number.
    pub id: String,
}

fn is_id(text: &str) -> bool {
    (7..=64).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

impl GitVersion {
    pub(crate) fn new(root: &Path, name: &str, id: &str) -> Self {
        let short: String = id.chars().take(DIGITS).collect();
        // `1a2b3c4 (1a2b3c4d5e6f)` says nothing.
        let name = if id.starts_with(name) { "" } else { name };
        Self {
            root: root.to_owned(),
            name: name.to_owned(),
            id: short,
        }
    }

    /// `main`, or the commit's number.
    pub fn title(&self) -> &str {
        match self.name.is_empty() {
            true => &self.id,
            false => &self.name,
        }
    }

    /// Reads what [`Display`](fmt::Display) wrote after the scheme, with a
    /// folder. Looks at nothing on the disk.
    pub fn parse(text: &str) -> Option<(Self, PathBuf)> {
        for (at, _) in text.match_indices('@') {
            let (root, rest) = (&text[..at], &text[at + 1..]);
            // A name can have a `/` in it, but its `@` is written as `%40`.
            let until = rest.find('@').unwrap_or(rest.len());
            let end = |id_end: usize| {
                let after = &rest[id_end..];
                (after.is_empty() || after.starts_with('/')).then_some(after)
            };
            let made = |name: &str, id: &str, folder: &str| {
                let folder = Path::new("/").join(folder.trim_start_matches('/'));
                let version = Self {
                    root: root.into(),
                    name: name.replace("%40", "@").replace("%25", "%"),
                    id: id.to_owned(),
                };
                (version, crate::location::normalize(&folder))
            };
            let id_end = rest.find('/').unwrap_or(rest.len());
            if is_id(&rest[..id_end]) {
                return Some(made("", &rest[..id_end], &rest[id_end..]));
            }
            for (open, _) in rest[..until].match_indices('(') {
                let Some(length) = rest[open..].find(')') else {
                    break;
                };
                let id = &rest[open + 1..open + length];
                if open > 0
                    && is_id(id)
                    && let Some(folder) = end(open + length + 1)
                {
                    return Some(made(&rest[..open], id, folder));
                }
            }
        }
        None
    }
}

impl fmt::Display for GitVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (root, id) = (dc_core::slashes(&self.root), &self.id);
        if self.name.is_empty() {
            return write!(f, "{SCHEME}{root}@{id}");
        }
        let name = self.name.replace('%', "%25").replace('@', "%40");
        write!(f, "{SCHEME}{root}@{name}({id})")
    }
}

// --- reading ----------------------------------------------------------------

/// As in the settings; file sources are opened where those are out of reach.
static SETTINGS: RwLock<Option<dc_config::Git>> = RwLock::new(None);

pub(crate) fn configure(config: &Config) {
    *SETTINGS.write().unwrap_or_else(|e| e.into_inner()) = Some(config.settings.git.clone());
}

fn settings() -> dc_config::Git {
    let settings = SETTINGS.read().unwrap_or_else(|e| e.into_inner());
    settings.clone().unwrap_or_default()
}

type Opened = Vec<(GitVersion, Arc<Snapshot>)>;

/// Those used last. A commit never changes, so what is known of one stays
/// true.
static OPENED: Mutex<Opened> = Mutex::new(Vec::new());
const KEPT: usize = 4;

fn opened() -> MutexGuard<'static, Opened> {
    OPENED.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn open_repository(root: &Path) -> Result<Repo, String> {
    let place = dc_git::find(root).filter(|place| place.prefix.as_os_str().is_empty());
    let place = place.ok_or_else(|| trf!("{}: not a git repository", root.display()))?;
    Ok(place.repo)
}

/// The files of `version`. Blocks.
pub(crate) fn snapshot(version: &GitVersion) -> Result<Arc<Snapshot>, String> {
    if let Some((_, known)) = opened().iter().find(|(v, _)| v == version) {
        return Ok(known.clone());
    }
    let git = git(&settings().program).ok_or_else(|| tr(NO_GIT).to_owned())?;
    let repo = open_repository(&version.root)?;
    let snapshot = Arc::new(git.snapshot(&repo, &version.id).map_err(error_text)?);
    remember(version, &snapshot);
    Ok(snapshot)
}

fn remember(version: &GitVersion, snapshot: &Arc<Snapshot>) {
    let mut opened = opened();
    opened.retain(|(known, _)| known != version);
    if opened.len() >= KEPT {
        opened.remove(0);
    }
    opened.push((version.clone(), snapshot.clone()));
}

pub(crate) fn open(version: &GitVersion) -> Result<Arc<dyn FileSource>, SourceError> {
    let failed = |err| SourceError::Io {
        path: version.to_string().into(),
        source: io::Error::other(err),
    };
    Ok(snapshot(version).map_err(failed)?)
}

/// Writes `wanted` (paths in the commit) to the same paths below the new
/// folder `dest`.
fn export(
    version: &GitVersion,
    wanted: &[PathBuf],
    dest: &Path,
    stopped: &dyn Fn() -> bool,
) -> io::Result<()> {
    let snapshot = snapshot(version).map_err(io::Error::other)?;
    fs::create_dir(dest)?;
    let trusted = is_trusted(&settings(), &version.root);
    snapshot
        .export(trusted, wanted, dest, stopped)
        .map_err(|err| match err {
            GitError::Stopped => io::ErrorKind::Interrupted.into(),
            err => io::Error::other(error_text(err)),
        })?;
    set_times(dest, snapshot.time())
}

/// The files get the time they are listed with.
fn set_times(dir: &Path, time: SystemTime) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            set_times(&entry.path(), time)?;
        } else if kind.is_file() {
            let file = fs::File::options().write(true).open(entry.path())?;
            file.set_modified(time)?;
        }
    }
    Ok(())
}

/// Writes `names` of the folder `dir` side by side into `dest`.
pub(crate) fn copy_out(
    version: &GitVersion,
    dir: &Path,
    names: &[OsString],
    dest: &Path,
    stopped: &dyn Fn() -> bool,
) -> io::Result<()> {
    let scratch = scratch_in(dest)?;
    let all = scratch.path().join("files");
    let wanted: Vec<PathBuf> = names.iter().map(|name| dir.join(name)).collect();
    export(version, &wanted, &all, stopped)?;
    for wanted in &wanted {
        if let Some(name) = wanted.file_name() {
            let from = all.join(wanted.strip_prefix("/").unwrap_or(wanted));
            fs::rename(from, dest.join(name))?;
        }
    }
    Ok(())
}

/// A folder that only the user can look into, on the same disk as `dir`.
pub(crate) fn scratch_in(dir: &Path) -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".dblcmdr-");
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    builder.tempdir_in(dir)
}

/// The files `wanted`, by their path from the folder `dir` of the commit, in
/// a temporary folder; and where `dir` is in it.
pub(crate) fn temporary(
    version: &GitVersion,
    dir: &Path,
    wanted: &[String],
    control: &Control,
) -> io::Result<(tempfile::TempDir, PathBuf)> {
    let temp = dc_vfs_archive::transfer::temp_dir()?;
    let all = temp.path().join("files");
    let wanted: Vec<PathBuf> = wanted.iter().map(|rel| dir.join(rel)).collect();
    export(version, &wanted, &all, &|| control.is_cancelled())?;
    let base = all.join(dir.strip_prefix("/").unwrap_or(dir));
    Ok((temp, base))
}

/// A file or folder of a commit, written when it is needed.
pub(crate) struct GitPromise {
    pub version: GitVersion,
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
}

impl FilePromise for GitPromise {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_dir(&self) -> bool {
        self.is_dir
    }

    // No size: line ends can make it another one.

    fn write_to(&self, dest: &Path, cancel: &Cancel) -> io::Result<()> {
        let parent = dest.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let scratch = scratch_in(parent)?;
        let all = scratch.path().join("files");
        let wanted = std::slice::from_ref(&self.path);
        let done = export(&self.version, wanted, &all, &|| cancel.is_cancelled());
        cancel.check()?;
        done?;
        let from = all.join(self.path.strip_prefix("/").unwrap_or(&self.path));
        fs::rename(from, dest)
    }
}

/// A copy of the file `path` to look at. It is kept for a day.
pub(crate) fn to_look_at(
    version: &GitVersion,
    path: &Path,
    staging: &Staging,
) -> Result<PathBuf, String> {
    let dir = staging.session_dir(uuid::Uuid::new_v4());
    let made = (|| {
        crate::copies::make_private_dir(&dir)?;
        let all = dir.join(&version.id);
        export(version, &[path.to_owned()], &all, &|| false)?;
        let file = all.join(path.strip_prefix("/").unwrap_or(path));
        // Changes would be lost, so programs should say so.
        if file.symlink_metadata()?.is_file() {
            let mut permissions = file.metadata()?.permissions();
            permissions.set_readonly(true);
            fs::set_permissions(&file, permissions)?;
        }
        Ok::<_, io::Error>(file)
    })();
    made.map_err(|err| {
        let _ = fs::remove_dir_all(&dir);
        err.to_string()
    })
}

/// The working folder without what git does not follow: its own folder,
/// ignored files, and repositories in it. What the commit has is shown all
/// the same, or it would seem to be missing, and be overwritten.
pub(crate) struct Tracked {
    /// The compared folder, there and in the commit.
    dir: PathBuf,
    inner: PathBuf,
    /// The compared folder from the top of the repository.
    prefix: PathBuf,
    status: Status,
    snapshot: Arc<Snapshot>,
}

impl Tracked {
    /// `None` if `dir` is not in the repository of `version`.
    pub fn open(
        dir: &Path,
        version: &GitVersion,
        inner: &Path,
    ) -> Result<Option<Arc<Self>>, String> {
        let Some(place) = dc_git::find(dir).filter(|place| place.repo.root == version.root) else {
            return Ok(None);
        };
        let settings = settings();
        let git = git(&settings.program).ok_or_else(|| tr(NO_GIT).to_owned())?;
        let trusted = is_trusted(&settings, &version.root);
        Ok(Some(Arc::new(Self {
            dir: dir.to_owned(),
            inner: inner.to_owned(),
            prefix: place.prefix,
            status: git.status(&place.repo, trusted).map_err(error_text)?,
            snapshot: snapshot(version)?,
        })))
    }

    fn shows(&self, path: &Path, entry: &FileEntry) -> bool {
        if entry.name == ".git" {
            return false;
        }
        let Ok(from_here) = path.strip_prefix(&self.dir) else {
            return true;
        };
        let followed = !self.status.state(&self.prefix.join(from_here)).ignored
            && !(entry.is_dir_like() && dc_git::is_repository(path));
        followed
            || self
                .snapshot
                .has(&self.inner.join(from_here))
                .unwrap_or(true)
    }
}

/// [`Tracked`] as a file source.
pub(crate) struct TrackedFiles(pub Arc<Tracked>);

impl FileSource for TrackedFiles {
    fn capabilities(&self) -> dc_core::Capabilities {
        LocalFileSource.capabilities()
    }

    fn list(&self, dir: &Path, batch_size: usize) -> Result<Listing, SourceError> {
        let listing = LocalFileSource.list(dir, batch_size)?;
        let (tracked, dir) = (self.0.clone(), dir.to_owned());
        Ok(Box::new(listing.map(move |batch| {
            let mut batch = batch?;
            batch.retain(|entry| tracked.shows(&dir.join(&entry.name), entry));
            for entry in &mut batch {
                // To git a link is a file.
                if let EntryKind::Symlink { target_is_dir, .. } = &mut entry.kind {
                    *target_is_dir = None;
                }
            }
            Ok(batch)
        })))
    }

    fn real_path(&self, path: &Path) -> Option<PathBuf> {
        LocalFileSource.real_path(path)
    }
}

/// Whether the local file `path` is what git keeps as `contents`, without
/// regard to line ends that git changes. A link is compared by its target.
fn is_as_kept(path: &Path, contents: &[u8]) -> io::Result<bool> {
    let about = path.symlink_metadata()?;
    if about.is_symlink() {
        return Ok(fs::read_link(path)?.as_os_str().as_encoded_bytes() == contents);
    }
    Ok(about.len() == contents.len() as u64 && fs::read(path)? == contents)
}

/// Compares files (paths from the compared folders) of the commit's folder
/// `inner` with those in the local folder `dir`. Tells `found` of each.
pub(crate) fn compare_with_local(
    (version, inner): (&GitVersion, &Path),
    dir: &Path,
    files: &[String],
    control: &Control,
    found: &mut dyn FnMut(usize, bool),
) -> Result<(), String> {
    let snapshot = snapshot(version)?;
    // Most are the same. The others may only have other line ends.
    let mut others = Vec::new();
    for (at, rel) in files.iter().enumerate() {
        if control.is_cancelled() {
            return Ok(());
        }
        let local = dc_core::sync::full_path(dir, rel);
        let same = snapshot
            .read(&inner.join(rel))
            .and_then(|contents| is_as_kept(&local, &contents));
        match same {
            Ok(true) => found(at, true),
            Ok(false) if local.is_symlink() => found(at, false),
            Ok(false) => others.push(at),
            Err(err) => tracing::warn!("comparing {rel}: {err}"),
        }
    }
    if others.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = others.iter().map(|at| files[*at].clone()).collect();
    let (_temp, there) = match temporary(version, inner, &names, control) {
        Err(_) if control.is_cancelled() => return Ok(()),
        done => done.map_err(|err| err.to_string())?,
    };
    for at in others {
        let paths = [&there, dir].map(|base| dc_core::sync::full_path(base, &files[at]));
        if paths[0].is_symlink() {
            found(at, false);
            continue;
        }
        match dc_vfs_local::same::same_content(&paths[0], &paths[1], control, &mut |_| {}) {
            Ok(Some(same)) => found(at, same),
            Ok(None) => return Ok(()),
            Err(err) => tracing::warn!("comparing {}: {err}", files[at]),
        }
    }
    Ok(())
}

/// Compares files of two commits.
pub(crate) fn compare_commits(
    (left, in_left): (&GitVersion, &Path),
    (right, in_right): (&GitVersion, &Path),
    files: &[String],
    control: &Control,
    found: &mut dyn FnMut(usize, bool),
) -> Result<(), String> {
    let (left, right) = (snapshot(left)?, snapshot(right)?);
    for (at, rel) in files.iter().enumerate() {
        if control.is_cancelled() {
            break;
        }
        let id = |side: &Snapshot, dir: &Path| {
            let id = side.contents_id(&dir.join(rel)).map_err(error_text)?;
            Ok::<_, String>(id.unwrap_or_default())
        };
        let ids = [id(&left, in_left)?, id(&right, in_right)?];
        // Two repositories can count in different ways.
        let same = match ids[0].len() == ids[1].len() {
            true => ids[0] == ids[1],
            false => {
                let read = |side: &Snapshot, dir: &Path| {
                    side.read(&dir.join(rel)).map_err(|err| err.to_string())
                };
                read(&left, in_left)? == read(&right, in_right)?
            }
        };
        found(at, same);
    }
    Ok(())
}

// --- commands ---------------------------------------------------------------

/// The nearest folder around `folder` that `snapshot` has.
fn nearest(snapshot: &Snapshot, folder: &Path) -> PathBuf {
    let folder = Path::new("/").join(folder);
    let found = folder.ancestors().find(|folder| snapshot.is_folder(folder));
    found.unwrap_or(Path::new("/")).to_owned()
}

fn row(named: &Named) -> (String, String) {
    let time = crate::format::time(named.time);
    let detail = match named.kind {
        Name::Branch => trf!("branch, {time}", time),
        Name::Remote => trf!("branch of a server, {time}", time),
        Name::Tag => trf!("tag, {time}", time),
        Name::Commit => format!("{}, {time}", named.subject),
    };
    (named.name.clone(), detail)
}

impl Workspace {
    /// The repository of the active panel, or of the commit in it, and the
    /// folder there.
    fn git_folder(&self, cx: &Context<Self>) -> Option<(PathBuf, PathBuf)> {
        if !Config::get(cx).settings.git.enabled {
            return None;
        }
        let panel = self.active_panel().read(cx);
        if let Location::Git { version, path } = panel.location() {
            let folder = path.strip_prefix("/").unwrap_or(path);
            return Some((version.root.clone(), folder.to_owned()));
        }
        let root = panel.repository()?.read(cx).root().to_owned();
        Some((root, panel.git_prefix().unwrap_or(Path::new("")).to_owned()))
    }

    /// `cm_GitOpenVersion`: chooses a branch, a tag or a commit, and shows
    /// its files in the panel.
    pub(crate) fn git_open_version(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((root, folder)) = self.git_folder(cx) else {
            return self.show_message(no_repository(cx).into(), cx);
        };
        let at = root.clone();
        let work = crate::location::file_task(move || {
            let git = git(&settings().program).ok_or_else(|| tr(NO_GIT).to_owned())?;
            let repo = open_repository(&at)?;
            git.named(&repo, COMMITS).map_err(error_text)
        });
        cx.spawn_in(window, async move |this, cx| {
            let named = work.await;
            this.update_in(cx, |this, window, cx| {
                let named = match named {
                    Ok(named) => named,
                    Err(err) => return this.show_message(err, cx),
                };
                // Something else was opened while git was working.
                if this.dialog.is_some() {
                    return;
                }
                this.open_pick_list(
                    tr("Open the files of a branch, a tag or a commit").to_owned(),
                    named.iter().map(row).collect(),
                    tr("Another one: type its name or number"),
                    move |this, picked, window, cx| {
                        let name = match picked {
                            Picked::Row(row) => named[row].name.clone(),
                            Picked::Other(typed) => typed,
                        };
                        if name.is_empty() {
                            return;
                        }
                        this.git_open_named(root.clone(), folder.clone(), name, window, cx);
                    },
                    window,
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }

    fn git_open_named(
        &mut self,
        root: PathBuf,
        folder: PathBuf,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = self.active_panel().clone();
        let here = panel.read(cx).location().clone();
        let work = crate::location::file_task(move || {
            find_version(&root, &name).map(|(version, snapshot)| Location::Git {
                path: nearest(&snapshot, &folder),
                version,
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let found = work.await;
            this.update(cx, |this, cx| match found {
                Ok(location) => panel.update(cx, |panel, cx| {
                    // The user has gone elsewhere meanwhile.
                    if *panel.location() == here {
                        panel.navigate(location, None, cx);
                    }
                }),
                Err(err) => this.show_message(err, cx),
            })
            .ok();
        })
        .detach();
    }

    /// `cm_GitCompareFolder`: the folder with the last commit; from a commit
    /// in the panel, that commit with the working folder.
    pub(crate) fn git_compare_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((root, folder)) = self.git_folder(cx) else {
            return self.show_message(no_repository(cx).into(), cx);
        };
        let location = self.active_panel().read(cx).location().clone();
        let work = crate::location::file_task(move || {
            if let Location::Git { .. } = &location {
                let working = root.join(&folder);
                return match working.is_dir() {
                    true => Ok((location, Location::Local(working))),
                    false => Err(trf!("{}: there is no such folder", working.display())),
                };
            }
            let (version, snapshot) = find_version(&root, "HEAD")?;
            let path = Path::new("/").join(&folder);
            if !snapshot.is_folder(&path) {
                return Err(tr("The last commit does not have this folder").to_owned());
            }
            Ok((Location::Git { version, path }, location))
        });
        cx.spawn_in(window, async move |this, cx| {
            let sides = work.await;
            this.update_in(cx, |this, window, cx| match sides {
                Ok(sides) => this.compare_dirs(sides, window, cx),
                Err(err) => this.show_message(err, cx),
            })
            .ok();
        })
        .detach();
    }
}

/// The commit that `name` stands for now. Blocks.
fn find_version(root: &Path, name: &str) -> Result<(GitVersion, Arc<Snapshot>), String> {
    let git = git(&settings().program).ok_or_else(|| tr(NO_GIT).to_owned())?;
    let repo = open_repository(root)?;
    let snapshot = git.snapshot(&repo, name).map_err(|err| match err {
        GitError::NoSuchVersion(name) => {
            trf!("There is no branch, tag or commit called {name}", name)
        }
        err => error_text(err),
    })?;
    let version = GitVersion::new(root, name, snapshot.id());
    let snapshot = Arc::new(snapshot);
    remember(&version, &snapshot);
    Ok((version, snapshot))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_back() {
        let id = "0123456789abcdef0123456789abcdef01234567";
        for (root, name) in [
            ("/home/me/project", "main"),
            ("/home/me@work/pro ject", "feature/a@b%40(x)"),
            ("/r", "0123456"),
            ("/a@b/c", ""),
            ("/r", "HEAD"),
        ] {
            let version = GitVersion::new(Path::new(root), name, id);
            for folder in ["/", "/src/ü (1)", "/a@b/c(0123456)"] {
                let location = Location::Git {
                    version: version.clone(),
                    path: folder.into(),
                };
                let text = location.to_string();
                assert_eq!(Location::parse_url(&text).unwrap(), location, "{text}");
            }
        }
        let main = GitVersion::new(Path::new("/r"), "main", id);
        assert_eq!(main.to_string(), "git:///r@main(0123456789ab)");
        let number = GitVersion::new(Path::new("/r"), "0123456", id);
        assert_eq!(number.to_string(), "git:///r@0123456789ab");
        for bad in ["git://", "git:///r", "git:///r@main", "git:///r@main(x)"] {
            assert!(Location::parse_url(bad).is_err(), "{bad}");
        }
    }
}
