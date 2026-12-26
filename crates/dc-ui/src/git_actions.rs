// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Staging, unstaging and discarding changes (ADR-000162).

use std::path::{Path, PathBuf};

use dc_core::{OpContext, OpError, OpOutcome, Operation};
use dc_dnd::Staging;
use dc_git::{Change, Discard, Git, GitError, Kind, Repo};
use dc_vfs_trash::{TrashOperation, TrashOptions};
use gpui::{App, Context, Entity, Window};

use crate::{
    config::Config,
    file_box::FileBox,
    git::{NO_GIT, Repository, error_text, git, is_trusted, no_repository},
    i18n::{tr, trf},
    ops::Planned,
    workspace::Workspace,
};

/// What can be done with the selected files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GitAction {
    Stage,
    Unstage,
    Discard,
}

/// [`Git::stage`] and the like.
type Write = fn(&Git, &Repo, bool, &[Change]) -> Result<(), GitError>;

/// The selection, and the git to work on it with.
struct Job {
    repository: Entity<Repository>,
    repo: Repo,
    trusted: bool,
    program: String,
    /// From the repository's root.
    wanted: Vec<PathBuf>,
}

impl Workspace {
    /// `cm_GitStage`, `cm_GitUnstage`, `cm_GitDiscard` for the selection.
    pub(crate) fn git_action(
        &mut self,
        action: GitAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = self.active_panel().read(cx);
        let Some(repository) = panel.repository().cloned() else {
            return self.show_message(no_repository(cx).into(), cx);
        };
        let wanted = panel.git_targets();
        if wanted.is_empty() {
            return self.show_message(tr("No files selected").into(), cx);
        }
        let repo = repository.read(cx).repo().clone();
        let settings = &Config::get(cx).settings.git;
        let job = Job {
            trusted: is_trusted(settings, &repo.root),
            program: settings.program.clone(),
            repository,
            repo,
            wanted,
        };
        let (repo, program, trusted) = (job.repo.clone(), job.program.clone(), job.trusted);
        let wanted = job.wanted.clone();
        let work = crate::location::file_task(move || {
            let git = git(&program).ok_or_else(|| tr(NO_GIT).to_owned())?;
            git.changes(&repo, trusted, &wanted).map_err(error_text)
        });
        cx.spawn_in(window, async move |this, cx| {
            let changes = work.await;
            this.update_in(cx, |this, window, cx| match changes {
                Ok(changes) => match action {
                    GitAction::Stage => this.git_stage(job, changes, window, cx),
                    GitAction::Unstage => this.git_unstage(job, changes, cx),
                    GitAction::Discard => this.git_discard(job, &changes, window, cx),
                },
                Err(err) => this.show_message(err, cx),
            })
            .ok();
        })
        .detach();
    }

    fn git_stage(
        &mut self,
        job: Job,
        changes: Vec<Change>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is = |kind: Kind| changes.iter().filter(|c| c.kind == kind).count();
        let any = changes.iter().any(|change| {
            matches!(
                change.kind,
                Kind::Tracked { changed: true, .. } | Kind::Conflict | Kind::Untracked
            )
        });
        if !any {
            let text = match is(Kind::Repository) {
                0 => tr("Nothing to stage here"),
                _ => tr("A repository inside another one is not staged"),
            };
            return self.show_message(text.into(), cx);
        }
        let conflicts = conflicts(&changes);
        if conflicts.is_empty() {
            return self.git_write(&job, changes, Git::stage, cx);
        }
        let files = FileBox::new(conflicts.into_iter().map(|path| ("", path)));
        let (question, note) = resolve_question();
        self.git_ask(
            question,
            files,
            note,
            move |this, _, cx| this.git_write(&job, changes.clone(), Git::stage, cx),
            window,
            cx,
        );
    }

    fn git_unstage(&mut self, job: Job, changes: Vec<Change>, cx: &mut Context<Self>) {
        let staged = |change: &Change| matches!(change.kind, Kind::Tracked { staged: true, .. });
        if !changes.iter().any(staged) {
            return self.show_message(tr("Nothing is staged here").into(), cx);
        }
        self.git_write(&job, changes, Git::unstage, cx);
    }

    fn git_write(&mut self, job: &Job, changes: Vec<Change>, write: Write, cx: &mut Context<Self>) {
        self.git_write_to(&job.repository, changes, write, cx);
    }

    /// Runs `write` off the UI thread, then reads the status.
    pub(crate) fn git_write_to(
        &mut self,
        repository: &Entity<Repository>,
        changes: Vec<Change>,
        write: Write,
        cx: &mut Context<Self>,
    ) {
        self.git_write_then(repository, changes, write, |_| {}, cx);
    }

    /// The same with something to do afterwards.
    pub(crate) fn git_write_then(
        &mut self,
        repository: &Entity<Repository>,
        changes: Vec<Change>,
        write: Write,
        then: impl FnOnce(&mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        let repository = repository.clone();
        let repo = repository.read(cx).repo().clone();
        let settings = &Config::get(cx).settings.git;
        let (program, trusted) = (settings.program.clone(), is_trusted(settings, &repo.root));
        let work = crate::location::file_task(move || {
            let git = git(&program).ok_or_else(|| tr(NO_GIT).to_owned())?;
            write(&git, &repo, trusted, &changes).map_err(error_text)
        });
        cx.spawn(async move |this, cx| {
            let done = work.await;
            repository.update(cx, |repository, cx| repository.look_now(cx));
            if let Err(err) = done {
                this.update(cx, |this, cx| this.show_message(err, cx)).ok();
            }
            cx.update(then);
        })
        .detach();
    }

    fn git_discard(
        &mut self,
        job: Job,
        changes: &[Change],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let what = Discard::of(changes, &job.wanted);
        if what.is_empty() {
            let text = nothing_to_discard(&what);
            return self.show_message(text.into(), cx);
        }
        let (question, note) = question(&what);
        let files = FileBox::new(listed(&what));
        let panel = self.active_panel().clone();
        let run = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            let planned = plan_discard(job.repo.clone(), what.clone(), cx);
            this.start_operation(planned, false, Some(panel.clone()), None, cx);
        };
        self.git_ask(question, files, note, run, window, cx);
    }

    /// Discards `what` without a question; `done` runs when that has ended.
    pub(crate) fn discard_then(
        &mut self,
        repo: Repo,
        what: Discard,
        done: impl FnOnce(&mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        let planned = plan_discard(repo, what, cx);
        self.start_operation_then(planned, Box::new(done), cx);
    }

    /// Asks Yes/No, unless something else was opened while git was working.
    #[allow(clippy::too_many_arguments)]
    fn git_ask(
        &mut self,
        question: String,
        files: FileBox,
        note: String,
        on_yes: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog.is_none() {
            self.open_confirm_files(question, files, note, on_yes, window, cx);
        }
    }
}

/// Moves `paths` to the trash.
pub(crate) fn plan_trash(paths: Vec<PathBuf>) -> Planned {
    Planned {
        name: tr("Delete").to_owned(),
        operation: Box::new(trash(paths)),
    }
}

pub(crate) fn trash(paths: Vec<PathBuf>) -> TrashOperation {
    let options = TrashOptions {
        // The question was asked already.
        confirm_read_only_hidden: false,
        ..TrashOptions::default()
    };
    TrashOperation::new(paths, options)
}

fn plan_discard(repo: Repo, what: Discard, cx: &App) -> Planned {
    let settings = &Config::get(cx).settings.git;
    Planned {
        name: tr("Discard changes").to_owned(),
        operation: Box::new(DiscardOperation {
            program: settings.program.clone(),
            trusted: is_trusted(settings, &repo.root),
            repo,
            what,
            staging: Staging::default_location(),
            trash: Box::new(trash),
        }),
    }
}

pub(crate) fn conflicts(changes: &[Change]) -> Vec<&Path> {
    let conflict = |change: &&Change| change.kind == Kind::Conflict;
    let paths = changes.iter().filter(conflict);
    paths.map(|change| change.path.as_path()).collect()
}

/// What stands above and below files in conflict that are to be staged.
/// That is easily done with a folder, and git then no longer knows.
pub(crate) fn resolve_question() -> (String, String) {
    (
        tr("Mark these files as resolved?").to_owned(),
        tr("They were in conflict. Staging tells git that this is solved.").to_owned(),
    )
}

/// Why, if [`Discard::is_empty`].
pub(crate) fn nothing_to_discard(what: &Discard) -> &'static str {
    if what.only_staged > 0 {
        tr("These changes are staged. Unstage them first to discard them")
    } else if what.left_out > 0 {
        tr("Files in conflict and repositories are not discarded")
    } else {
        tr("Nothing to discard here")
    }
}

/// The files of the question, with what is the matter with each.
pub(crate) fn listed(what: &Discard) -> impl Iterator<Item = (&'static str, &Path)> {
    [
        (tr("changed"), &what.changed),
        (tr("deleted"), &what.gone),
        (tr("new"), &what.untracked),
    ]
    .into_iter()
    .flat_map(|(kind, paths)| paths.iter().map(move |path| (kind, path.as_path())))
}

/// What stands above and below the files.
pub(crate) fn question(what: &Discard) -> (String, String) {
    let question = match listed(what).count() {
        1 => tr("Discard the changes in this file?").to_owned(),
        count => trf!("Discard the changes in these {count} files?", count),
    };
    let mut note = Vec::new();
    if !what.changed.is_empty() || !what.untracked.is_empty() {
        note.push(tr("Your versions go to the trash. What is staged stays.").to_owned());
    }
    if !what.gone.is_empty() {
        note.push(tr("Deleted files come back.").to_owned());
    }
    if what.left_out > 0 {
        let count = what.left_out;
        note.push(trf!(
            "Left out, as in conflict or repositories: {count}",
            count
        ));
    }
    (question, note.join("\n"))
}

/// Puts the user's versions in the trash and has git write the staged ones.
struct DiscardOperation {
    program: String,
    repo: Repo,
    trusted: bool,
    what: Discard,
    staging: Staging,
    trash: Box<dyn Fn(Vec<PathBuf>) -> TrashOperation + Send>,
}

impl Operation for DiscardOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        let git = git(&self.program).ok_or_else(|| OpError::Invalid(tr(NO_GIT).into()))?;
        let (repo, what) = (&self.repo, &self.what);
        let mut back = [what.changed.clone(), what.gone.clone()].concat();

        // Nothing may move that does not come back.
        let scratch = self.staging.session_dir(uuid::Uuid::new_v4());
        let possible = crate::copies::make_private_dir(&scratch)
            .map_err(|err| err.to_string())
            .and_then(|()| {
                git.try_restore(repo, self.trusted, &back, &scratch)
                    .map_err(error_text)
            });
        let _ = std::fs::remove_dir_all(&scratch);
        possible.map_err(|err| {
            OpError::Invalid(trf!(
                "Nothing was discarded, as git cannot bring the files back: {err}",
                err
            ))
        })?;
        ctx.check()?;

        let paths = what.changed.iter().chain(&what.untracked);
        let paths = paths.map(|path| repo.root.join(path)).collect();
        let trashed = (self.trash)(paths).run(ctx);
        if trashed.is_err() {
            // Stopped halfway: those in the trash still come back.
            back = what.changed.clone();
        }
        let left = git.restore(repo, self.trusted, &back).map_err(|err| {
            let err = error_text(err);
            OpError::Invalid(trf!(
                "Your files are in the trash, but git did not write the staged ones: {err}",
                err
            ))
        })?;
        let complete = trashed?.complete && left.is_empty();
        Ok(OpOutcome { complete })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dc_core::{
        ask::{Answer, Choice, Question},
        control::Control,
    };
    use std::{fs, process::Command};

    /// A folder as the trash, that refuses files called `refused`.
    struct FakeTrash(PathBuf);

    impl dc_vfs_trash::Trasher for FakeTrash {
        fn trash(&self, path: &Path) -> Result<(), String> {
            let name = path.file_name().unwrap();
            if name == "refused" {
                return Err("no".into());
            }
            fs::rename(path, self.0.join(name)).map_err(|err| err.to_string())
        }
    }

    struct Setup {
        temp: tempfile::TempDir,
        repo: Repo,
    }

    impl Setup {
        fn new(files: &[&str]) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("project");
            fs::create_dir(temp.path().join("trash")).unwrap();
            fs::create_dir(&root).unwrap();
            let run = |args: &[&str]| {
                let done = Command::new("git")
                    .current_dir(&root)
                    .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                    .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
                    .args(args)
                    .output()
                    .unwrap();
                assert!(done.status.success(), "git {args:?}");
            };
            run(&["init", "-q"]);
            run(&["config", "core.autocrlf", "false"]);
            for file in files {
                fs::write(root.join(file), "old").unwrap();
            }
            run(&["add", "."]);
            run(&["commit", "-qm", "one"]);
            for file in files {
                fs::write(root.join(file), "mine").unwrap();
            }
            let repo = dc_git::find(&root).unwrap().repo;
            Self { temp, repo }
        }

        fn read(&self, file: &str) -> Option<String> {
            fs::read_to_string(self.temp.path().join(file)).ok()
        }

        fn discard(&self, files: &[&str], answer: Choice) -> Result<bool, OpError> {
            let wanted: Vec<PathBuf> = files.iter().map(PathBuf::from).collect();
            let git = Git::locate("").unwrap();
            let changes = git.changes(&self.repo, false, &wanted).unwrap();
            let bin = self.temp.path().join("trash");
            let mut operation = DiscardOperation {
                program: String::new(),
                repo: self.repo.clone(),
                trusted: false,
                what: Discard::of(&changes, &wanted),
                staging: Staging::at(self.temp.path().join("staging")),
                trash: Box::new(move |paths| {
                    let bin = Box::new(FakeTrash(bin.clone()));
                    TrashOperation::with_trasher(paths, TrashOptions::default(), bin)
                }),
            };
            let asker = Box::new(move |_: &Question| Answer::from(answer));
            let mut ctx = OpContext::new(Control::new(), asker, None);
            operation.run(&mut ctx).map(|outcome| outcome.complete)
        }
    }

    #[test]
    fn my_version_is_in_the_trash_and_the_old_one_is_back() {
        let setup = Setup::new(&["a", "b"]);
        fs::write(setup.repo.root.join("new"), "new").unwrap();
        assert!(setup.discard(&["a", "new"], Choice::Abort).unwrap());
        assert_eq!(setup.read("trash/a").unwrap(), "mine");
        assert_eq!(setup.read("trash/new").unwrap(), "new");
        assert_eq!(setup.read("project/a").unwrap(), "old");
        assert_eq!(setup.read("project/new"), None);
        assert_eq!(setup.read("project/b").unwrap(), "mine");
        // Nothing is left of the trial.
        let staging = setup.temp.path().join("staging");
        assert_eq!(fs::read_dir(staging).unwrap().count(), 0);
    }

    #[test]
    fn a_file_the_trash_refuses_stays_and_the_others_come_back() {
        for answer in [Choice::Skip, Choice::Abort] {
            let setup = Setup::new(&["a", "refused", "z"]);
            let done = setup.discard(&["a", "refused", "z"], answer);
            assert!(!done.unwrap_or(false));
            assert_eq!(setup.read("project/refused").unwrap(), "mine");
            assert_eq!(setup.read("project/a").unwrap(), "old");
            // After stopping nothing more is touched.
            let last = if answer == Choice::Skip {
                "old"
            } else {
                "mine"
            };
            assert_eq!(setup.read("project/z").unwrap(), last);
        }
    }

    #[test]
    fn nothing_moves_if_git_cannot_bring_it_back() {
        let setup = Setup::new(&["a"]);
        fs::write(setup.repo.git_dir.join("index.lock"), "").unwrap();
        assert!(setup.discard(&["a"], Choice::Abort).is_err());
        assert_eq!(setup.read("project/a").unwrap(), "mine");
        assert_eq!(setup.read("trash/a"), None);
    }

    #[test]
    fn the_question() {
        let paths = |list: &[&str]| list.iter().map(PathBuf::from).collect::<Vec<_>>();
        let both = Discard {
            changed: paths(&["a"]),
            untracked: paths(&["n"]),
            left_out: 2,
            ..Discard::default()
        };
        let list: Vec<_> = listed(&both).collect();
        assert_eq!(list, [("changed", Path::new("a")), ("new", Path::new("n"))]);
        let (text, note) = question(&both);
        assert!(text.contains("2 files") && note.contains("trash") && note.ends_with(": 2"));
        let (_, note) = question(&Discard {
            gone: paths(&["a"]),
            ..Discard::default()
        });
        assert_eq!(note, "Deleted files come back.");
    }
}
