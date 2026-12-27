// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! `cm_GitResolve`: a file in conflict in an external merge tool (ADR-000168).

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Mutex,
};

use dc_core::compare::{self, INSTALL_HINT, KnownDiffer, MergeFiles};
use dc_dnd::Staging;
use dc_git::{Change, Git, GitError, Kind, Repo, Sides};
use gpui::{App, Context, Entity, Window};

use crate::{
    config::Config,
    file_box::FileBox,
    git::{NO_GIT, Repository, error_text, git, is_trusted, no_repository},
    git_actions::resolve_question,
    i18n::{tr, trf},
    workspace::Workspace,
};

/// A program that merges, and how to call it.
struct Tool {
    program: PathBuf,
    name: String,
    args: Vec<String>,
    /// For files both sides made.
    args_without_base: Vec<String>,
    /// It ends without success if conflicts are left.
    tells: bool,
}

impl Tool {
    fn known(program: PathBuf, known: &KnownDiffer) -> Self {
        let own = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect();
        let merge = &known.merge;
        Self {
            program,
            name: known.name.to_owned(),
            args: own(merge.args),
            args_without_base: own(merge.args_without_base.unwrap_or(merge.args)),
            tells: merge.tells,
        }
    }

    /// The one from the settings, or the differ, or one we find.
    fn find(cx: &App) -> Result<Self, String> {
        let config = Config::get(cx);
        let merge = &config.settings.merge;
        if merge.enabled && !merge.path.trim().is_empty() {
            let program = crate::compare::program_path(config, &merge.path);
            if merge.parameters.trim().is_empty() {
                let known = compare::known_differ(&program).ok_or_else(|| {
                    tr(
                        "Options ▸ Tools ▸ Merge: this program needs parameters, such as \
                         {mine} {base} {theirs} {result}",
                    )
                    .to_owned()
                })?;
                return Ok(Self::known(program, known));
            }
            let args = dc_core::params::split_args(&merge.parameters)
                .ok_or_else(|| tr("Merge parameters: a quote is not closed").to_owned())?;
            return Ok(Self {
                name: program.display().to_string(),
                program,
                args_without_base: args.clone(),
                args,
                tells: false,
            });
        }
        if let Some((program, Some(known))) = crate::compare::differ(cx) {
            return Ok(Self::known(program, known));
        }
        crate::compare::installed_differ()
            .map(|(program, known)| Self::known(program, known))
            .ok_or_else(|| INSTALL_HINT.to_owned())
    }
}

/// What came of it.
#[derive(Clone, Debug)]
pub(crate) enum Merged {
    /// One side deleted the file: keep it or not?
    Gone { question: String },
    /// Seems solved. `before` is the file as it was.
    Solved { before: PathBuf },
    /// Not solved, or not known; in words.
    Open(String),
}

/// The files in a merge tool now.
static AT_WORK: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

struct AtWork(PathBuf);

impl AtWork {
    /// `None` if it is already.
    fn begin(file: PathBuf) -> Option<Self> {
        let mut files = AT_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let new = files.get_or_insert_default().insert(file.clone());
        new.then_some(Self(file))
    }
}

impl Drop for AtWork {
    fn drop(&mut self) {
        let mut files = AT_WORK.lock().unwrap_or_else(|e| e.into_inner());
        files.get_or_insert_default().remove(&self.0);
    }
}

/// Opens `file` (from the root) in the merge tool and waits for its end, off
/// the UI thread. That can take as long as the user likes.
pub(crate) fn merge_task(
    repo: &Repo,
    file: PathBuf,
    cx: &App,
) -> impl Future<Output = Merged> + use<> {
    let settings = &Config::get(cx).settings.git;
    let trusted = is_trusted(settings, &repo.root);
    let (program, repo) = (settings.program.clone(), repo.clone());
    let tool = Tool::find(cx);
    let done = crate::location::off_ui(move || {
        let git = git(&program).ok_or_else(|| tr(NO_GIT).to_owned())?;
        merge(
            &git,
            &repo,
            trusted,
            &file,
            tool,
            &Staging::default_location(),
        )
    });
    async move {
        match done.await {
            Ok(Ok(merged)) => merged,
            Ok(Err(err)) => Merged::Open(err),
            Err(_) => Merged::Open(String::new()),
        }
    }
}

fn merge(
    git: &Git,
    repo: &Repo,
    trusted: bool,
    file: &Path,
    tool: Result<Tool, String>,
    staging: &Staging,
) -> Result<Merged, String> {
    let name = name_of(file);
    let said = |text: String| Ok(Merged::Open(format!("{name}: {text}")));
    let result = repo.root.join(file);
    let Some(_at_work) = AtWork::begin(result.clone()) else {
        return said(tr("is open in the merge tool already").to_owned());
    };
    let dir = staging.session_dir(uuid::Uuid::new_v4());
    crate::copies::make_private_dir(&dir).map_err(|err| err.to_string())?;
    let sides = git.sides(repo, trusted, file, &dir);
    let (base, mine, theirs) = match sides {
        Ok(Sides::Files { base, mine, theirs }) => (base, mine, theirs),
        other => {
            let _ = std::fs::remove_dir_all(&dir);
            return match other {
                Ok(Sides::Gone { mine, theirs }) => Ok(Merged::Gone {
                    question: match (mine, theirs) {
                        (true, true) => trf!("{name} was deleted or renamed on both sides.", name),
                        (true, false) => {
                            trf!("{name}: you deleted it, and they changed it.", name)
                        }
                        _ => trf!("{name}: they deleted it, and you changed it.", name),
                    },
                }),
                Err(GitError::NoConflict) => said(tr("is not in conflict").to_owned()),
                Err(err) => said(error_text(err)),
                Ok(Sides::Files { .. }) => unreachable!("handled above"),
            };
        }
    };
    let tool = tool?;
    // The tool writes over the file, and with it what was solved by hand.
    let before = dir
        .join("before")
        .join(file.file_name().unwrap_or_default());
    let copied =
        std::fs::create_dir_all(dir.join("before")).and_then(|()| std::fs::copy(&result, &before));
    if let Err(err) = copied {
        let _ = std::fs::remove_dir_all(&dir);
        return said(err.to_string());
    }
    let args = match &base {
        Some(_) => &tool.args,
        None => &tool.args_without_base,
    };
    let base = match base {
        Some(base) => base,
        // Both made the file: nothing is what they have in common.
        None => {
            let empty = dir.join("base").join(file.file_name().unwrap_or_default());
            std::fs::create_dir_all(dir.join("base"))
                .and_then(|()| std::fs::write(&empty, ""))
                .map_err(|err| err.to_string())?;
            empty
        }
    };
    let files = MergeFiles {
        base: &base.display().to_string(),
        mine: &mine.display().to_string(),
        theirs: &theirs.display().to_string(),
        result: &result.display().to_string(),
    };
    let args = files.fill_in(args);
    tracing::debug!(program = %tool.program.display(), ?args, "merge tool");
    let success = dc_platform::launch::run_and_wait(&tool.program, &args, &repo.root)
        .map_err(|err| trf!("Cannot start {name}", &tool.name) + &format!(": {err}"))?;

    // Staged by hand while the tool was open.
    if !git.is_in_conflict(repo, file).map_err(error_text)? {
        return said(tr("is resolved already").to_owned());
    }
    let unfinished = || said(tr("the conflict is not solved yet").to_owned());
    if tool.tells && !success {
        return unfinished();
    }
    match crate::git::same_contents(&before, &result) {
        Ok(true) if !success => said(trf!("{tool} ended without a result", &tool.name)),
        // It may have passed the files on to a window that is still open.
        Ok(true) => said(tr("not changed. Stage it when the conflict is solved").to_owned()),
        Ok(false) if dc_git::has_marks(&result).unwrap_or(true) => unfinished(),
        Ok(false) => Ok(Merged::Solved { before }),
        Err(err) => said(err.to_string()),
    }
}

pub(crate) fn name_of(file: &Path) -> String {
    let name = file.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// What stands above and below a file that seems solved.
pub(crate) fn solved_question(before: &Path) -> (String, String) {
    let (question, note) = resolve_question();
    let kept = trf!(
        "The file as it was is kept for a day in {}",
        before.display().to_string()
    );
    (question, format!("{note} {kept}"))
}

/// Stages a file that is to stay.
pub(crate) fn stage_kept(
    git: &Git,
    repo: &Repo,
    trusted: bool,
    changes: &[Change],
) -> Result<(), GitError> {
    // Staging would delete it.
    match any_there(repo, changes) {
        true => git.stage(repo, trusted, changes),
        false => Err(GitError::Failed(
            tr("The file is not there any more").to_owned(),
        )),
    }
}

/// Stages that a file is deleted, if it was.
pub(crate) fn stage_deleted(
    git: &Git,
    repo: &Repo,
    trusted: bool,
    changes: &[Change],
) -> Result<(), GitError> {
    match any_there(repo, changes) {
        // The user stopped it.
        true => Ok(()),
        false => git.stage(repo, trusted, changes),
    }
}

fn any_there(repo: &Repo, changes: &[Change]) -> bool {
    let there = |change: &Change| repo.root.join(&change.path).symlink_metadata().is_ok();
    changes.iter().any(there)
}

impl Workspace {
    /// `cm_GitResolve`, for the file under the cursor.
    pub(crate) fn git_resolve(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self.active_panel().read(cx);
        let Some(repository) = panel.repository().cloned() else {
            return self.show_message(no_repository(cx).into(), cx);
        };
        let file = panel.git_file(cx).filter(|(_, state)| state.conflict);
        let is_file = panel
            .model()
            .cursor_or_gone()
            .is_some_and(|row| !row.entry.is_dir_like());
        let Some((file, _)) = file.filter(|_| is_file) else {
            return self.show_message(tr("Put the cursor on a file in conflict").into(), cx);
        };
        let work = merge_task(repository.read(cx).repo(), file.clone(), cx);
        self.clear_message();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let merged = work.await;
            this.update_in(cx, |this, window, cx| {
                this.git_merged(repository, file, merged, window, cx)
            })
            .ok();
        })
        .detach();
    }

    /// Asks what follows from it.
    pub(crate) fn git_merged(
        &mut self,
        repository: Entity<Repository>,
        file: PathBuf,
        merged: Merged,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        repository.update(cx, |repository, cx| repository.look_now(cx));
        let changes = vec![Change {
            path: file.clone(),
            kind: Kind::Conflict,
        }];
        match merged {
            Merged::Open(text) if text.is_empty() => {}
            Merged::Open(text) => self.show_message(text, cx),
            // Something else was opened while the tool was at work.
            Merged::Solved { .. } if self.dialog.is_some() => {
                let name = name_of(&file);
                let text = trf!("{name}: stage it if the conflict is solved", name);
                self.show_message(text, cx);
            }
            Merged::Solved { before } => {
                let (question, note) = solved_question(&before);
                self.open_confirm_files(
                    question,
                    FileBox::new(std::iter::once(("", file.as_path()))),
                    note,
                    move |this, _, cx| {
                        this.git_write_to(&repository, changes.clone(), Git::stage, cx)
                    },
                    window,
                    cx,
                );
            }
            Merged::Gone { question } => {
                let rows = [
                    (tr("Keep the file"), tr("and mark it as resolved")),
                    (tr("Delete the file"), tr("it goes to the trash")),
                    (tr("Cancel"), tr("it stays in conflict")),
                ];
                let rows = rows.map(|(a, b)| (a.to_owned(), b.to_owned())).to_vec();
                self.git_choose(
                    question,
                    rows,
                    move |this, index, _, cx| match index {
                        0 => this.git_write_to(&repository, changes.clone(), stage_kept, cx),
                        1 => this.git_delete_conflict(&repository, changes.clone(), |_| {}, cx),
                        _ => {}
                    },
                    window,
                    cx,
                );
            }
        }
    }

    /// Puts files in conflict into the trash, and stages that.
    pub(crate) fn git_delete_conflict(
        &mut self,
        repository: &Entity<Repository>,
        changes: Vec<Change>,
        done: impl FnOnce(&mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        let root = repository.read(cx).root().to_owned();
        let paths: Vec<PathBuf> = changes
            .iter()
            .map(|change| root.join(&change.path))
            .filter(|path| path.symlink_metadata().is_ok())
            .collect();
        if paths.is_empty() {
            self.git_write_then(repository, changes, stage_deleted, done, cx);
            return;
        }
        let planned = crate::git_actions::plan_trash(paths);
        let (this, repository) = (cx.weak_entity(), repository.clone());
        let then = move |cx: &mut App| {
            this.update(cx, |this, cx| {
                this.git_write_then(&repository, changes, stage_deleted, done, cx)
            })
            .ok();
        };
        self.start_operation_then(planned, Box::new(then), cx);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Command;

    /// A merge of the file `f` with a conflict in it.
    fn conflict(root: &Path, both_made: bool) -> Repo {
        let git = |args: &[&str]| {
            let mut command = Command::new("git");
            command.current_dir(root).args(args);
            command.env("GIT_CONFIG_GLOBAL", "/dev/null");
            for who in ["AUTHOR", "COMMITTER"] {
                command.env(format!("GIT_{who}_NAME"), "t");
                command.env(format!("GIT_{who}_EMAIL"), "t@t");
            }
            command.output().unwrap()
        };
        let write = |text: &str| std::fs::write(root.join("f"), text).unwrap();
        git(&["init", "-q", "-b", "main"]);
        if both_made {
            git(&["commit", "-q", "--allow-empty", "-m", "1"]);
        } else {
            write("base\n");
            git(&["add", "f"]);
            git(&["commit", "-qm", "1"]);
        }
        git(&["switch", "-qc", "topic"]);
        write("theirs\n");
        git(&["add", "f"]);
        git(&["commit", "-qm", "2"]);
        git(&["switch", "-q", "main"]);
        write("mine\n");
        git(&["add", "f"]);
        git(&["commit", "-qm", "3"]);
        assert!(!git(&["merge", "-q", "topic"]).status.success());
        dc_git::find(root).unwrap().repo
    }

    /// Merges with a shell script that gets base, mine, theirs, result.
    fn with(script: &str, tells: bool, both_made: bool) -> (Merged, String) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("r");
        std::fs::create_dir(&root).unwrap();
        let repo = conflict(&root, both_made);
        let mut args = vec!["-c".to_owned(), script.to_owned(), "tool".to_owned()];
        args.extend(["{base}", "{mine}", "{theirs}", "{result}"].map(str::to_owned));
        let tool = Tool {
            program: "/bin/sh".into(),
            name: "sh".into(),
            args_without_base: args.clone(),
            args,
            tells,
        };
        let staging = Staging::at(temp.path().join("copies"));
        let git = Git::locate("").unwrap();
        let merged = merge(&git, &repo, false, Path::new("f"), Ok(tool), &staging).unwrap();
        if let Merged::Solved { before } = &merged {
            assert!(dc_git::has_marks(before).unwrap());
        }
        (merged, std::fs::read_to_string(root.join("f")).unwrap())
    }

    #[test]
    fn a_tool_that_solves_it() {
        let (merged, text) = with("cat \"$1\" \"$2\" \"$3\" > \"$4\"", true, false);
        assert!(matches!(merged, Merged::Solved { .. }), "{merged:?}");
        assert_eq!(text, "base\nmine\ntheirs\n");
        let (merged, text) = with("cat \"$1\" \"$2\" \"$3\" > \"$4\"", true, true);
        assert!(matches!(merged, Merged::Solved { .. }), "{merged:?}");
        assert_eq!(text, "mine\ntheirs\n");
    }

    #[test]
    fn a_tool_that_does_not() {
        for (script, tells) in [
            ("exit 0", false),
            // A draft.
            ("echo half > \"$4\"; exit 1", true),
            ("echo >> \"$4\"", false),
            // Resolved elsewhere.
            ("echo x > f; git add f", false),
        ] {
            let (merged, _) = with(script, tells, false);
            assert!(matches!(merged, Merged::Open(_)), "{script}: {merged:?}");
        }
        // One whose end says nothing.
        let (merged, _) = with("echo new > \"$4\"; exit 1", false, false);
        assert!(matches!(merged, Merged::Solved { .. }), "{merged:?}");
    }
}
