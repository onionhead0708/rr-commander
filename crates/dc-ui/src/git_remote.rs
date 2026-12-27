// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Fetching, pulling and pushing (ADR-000165). They are operations like
//! copying, so they show how far they are and can be stopped.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use dc_core::{OpContext, OpError, OpOutcome, Operation, Progress};
use dc_git::{
    Activity, Applied, Destination, Git, GitError, Join, Joined, Pulled, Push, Pushed, Repo,
    Stashed, Switch, Talk, Upstream,
};
use gpui::{Context, Entity, Window};

use crate::{
    config::Config,
    file_box::FileBox,
    git::{NO_GIT, Repository, error_text, git, is_trusted, no_repository, trust},
    i18n::{tr, trf},
    ops::Planned,
    workspace::Workspace,
};

/// What to do with the server, to finish what that began, or another work of
/// git that can take a while.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Remote {
    Fetch,
    Pull,
    /// Finds out where to first.
    Push,
    PushTo(Destination),
    Join(Upstream, Join),
    Switch(Switch),
    /// Puts the changes in git's stash, `new` files too.
    Stash {
        message: String,
        new: bool,
    },
    StashAndSwitch(Switch),
    Unstash {
        entry: Stashed,
        remove: bool,
    },
    DropStashed(Stashed),
    Continue,
    Abort,
}

impl Remote {
    fn name(&self) -> String {
        match self {
            Self::Fetch => tr("Fetch").to_owned(),
            Self::Pull => tr("Pull").to_owned(),
            Self::Push => tr("Push").to_owned(),
            Self::PushTo(to) => trf!("Push to {}", to.name()),
            Self::Join(upstream, Join::Merge) => trf!("Merge {}", upstream.name()),
            Self::Join(upstream, Join::Rebase) => trf!("Rebase onto {}", upstream.name()),
            Self::Switch(to) | Self::StashAndSwitch(to) => trf!("Switch to {}", to.name()),
            Self::Stash { .. } | Self::Unstash { .. } | Self::DropStashed(_) => {
                tr("git's stash").to_owned()
            }
            Self::Continue => tr("Continue").to_owned(),
            Self::Abort => tr("Abort").to_owned(),
        }
    }

    /// The same for a terminal.
    fn args(&self) -> Option<Vec<String>> {
        let args = |args: &[&str]| Some(args.iter().map(|arg| (*arg).to_owned()).collect());
        match self {
            Self::Fetch => args(&["fetch"]),
            Self::Pull => args(&["pull", "--ff-only"]),
            Self::PushTo(to) => Some(to.args()),
            _ => None,
        }
    }
}

/// How it ended, if it was not stopped.
#[derive(Debug)]
enum End {
    Fetched,
    Pulled(Pulled),
    Pushed(Pushed),
    Joined(Joined),
    Switched,
    Stashed,
    Unstashed(Applied),
    Dropped,
    Aborted,
}

type Slot<T> = Arc<Mutex<Option<Result<T, GitError>>>>;

type Work<T> = Box<dyn FnMut(&Git, &mut Talk<'_>) -> Result<T, GitError> + Send>;

/// git at work as an operation.
pub(crate) struct GitOperation<T> {
    name: String,
    program: String,
    work: Work<T>,
    end: Slot<T>,
}

impl<T: Send> GitOperation<T> {
    /// The second gets how it ended, and nothing if it was stopped.
    pub(crate) fn new(
        name: String,
        program: String,
        work: impl FnMut(&Git, &mut Talk<'_>) -> Result<T, GitError> + Send + 'static,
    ) -> (Self, Slot<T>) {
        let end = Slot::default();
        let operation = Self {
            name,
            program,
            work: Box::new(work),
            end: end.clone(),
        };
        (operation, end)
    }
}

fn work(
    git: &Git,
    repo: &Repo,
    trusted: bool,
    what: &Remote,
    talk: &mut Talk<'_>,
) -> Result<End, GitError> {
    Ok(match what {
        Remote::Fetch => {
            git.fetch(repo, trusted, talk)?;
            End::Fetched
        }
        Remote::Pull => End::Pulled(git.pull(repo, trusted, talk)?),
        Remote::PushTo(to) => End::Pushed(git.push(repo, trusted, to, talk)?),
        Remote::Join(upstream, how) => End::Joined(git.join(repo, trusted, upstream, *how, talk)?),
        Remote::Switch(to) => {
            git.switch(repo, trusted, to, talk)?;
            End::Switched
        }
        Remote::Stash { message, new } => {
            git.stash(repo, trusted, message, *new, talk)?;
            End::Stashed
        }
        Remote::StashAndSwitch(to) => {
            crate::git_stash::switch_without_changes(git, repo, trusted, to, talk)?;
            End::Switched
        }
        Remote::Unstash { entry, remove } => {
            End::Unstashed(git.unstash(repo, trusted, entry, *remove, talk)?)
        }
        Remote::DropStashed(entry) => {
            git.drop_stashed(repo, trusted, entry)?;
            End::Dropped
        }
        Remote::Continue => End::Joined(git.go_on(repo, trusted, talk)?),
        Remote::Abort => {
            git.abort(repo, trusted, talk)?;
            End::Aborted
        }
        Remote::Push => unreachable!("is given a destination first"),
    })
}

impl<T: Send> Operation for GitOperation<T> {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        let git = git(&self.program).ok_or_else(|| OpError::Invalid(tr(NO_GIT).into()))?;
        let control = ctx.control().clone();
        let mut said = |line: &str, percent: Option<u8>| {
            ctx.progress(&Progress {
                step: line.to_owned(),
                total_files: 100,
                done_files: percent.unwrap_or(0).into(),
                ..Progress::default()
            });
        };
        let end = (self.work)(
            &git,
            &mut Talk {
                stopped: &|| control.is_cancelled(),
                said: &mut said,
            },
        );
        if matches!(end, Err(GitError::Stopped)) {
            return Err(OpError::Aborted);
        }
        if let Err(err) = &end {
            tracing::info!("{}: {err}", self.name);
        }
        // The workspace says how it went, and may have a question.
        let complete = end.is_ok();
        if let Ok(mut slot) = self.end.lock() {
            *slot = Some(end);
        }
        Ok(OpOutcome { complete })
    }
}

impl Workspace {
    /// `cm_GitFetch` and the others, for the repository of the active panel.
    pub(crate) fn git_remote(&mut self, what: Remote, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repository) = self.active_panel().read(cx).repository().cloned() else {
            return self.show_message(no_repository(cx).into(), cx);
        };
        let activity = repository.read(cx).repo().activity();
        match what {
            // It wants a message.
            Remote::Continue if activity == Some(Activity::Merge) => {
                self.open_commit_window(window, cx)
            }
            Remote::Abort => {
                let Some(name) = activity.and_then(activity_name) else {
                    let text = tr("There is no merge or rebase to abort");
                    return self.show_message(text.into(), cx);
                };
                let question = trf!(
                    "Abort the {name}? The files go back to how they were before it. Conflicts \
                     you have solved, and changes made since then, are lost.",
                    name
                );
                self.open_confirm(
                    question,
                    move |this, window, cx| {
                        this.git_remote_of(repository.clone(), Remote::Abort, window, cx)
                    },
                    window,
                    cx,
                );
            }
            what => self.git_remote_of(repository, what, window, cx),
        }
    }

    /// The same without the question before aborting.
    pub(crate) fn git_remote_of(
        &mut self,
        repository: Entity<Repository>,
        what: Remote,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if what == Remote::Push {
            return self.git_push(repository, window, cx);
        }
        if repository.read(cx).busy {
            let text = tr("git is still busy with this repository");
            return self.show_message(text.into(), cx);
        }
        repository.update(cx, |repository, _| repository.busy = true);
        let repo = repository.read(cx).repo().clone();
        let settings = &Config::get(cx).settings.git;
        let trusted = is_trusted(settings, &repo.root);
        let (operation, end) = {
            let what = what.clone();
            GitOperation::new(what.name(), settings.program.clone(), move |git, talk| {
                work(git, &repo, trusted, &what, talk)
            })
        };
        let planned = Planned {
            name: what.name(),
            operation: Box::new(operation),
        };
        let window = window.window_handle();
        self.start_then(planned, false, cx, move |_, _, cx| {
            repository.update(cx, |repository, cx| {
                repository.busy = false;
                repository.look_now(cx);
            });
            let Some(end) = end.lock().ok().and_then(|mut end| end.take()) else {
                return;
            };
            // Not in here: the window is at work with us.
            cx.spawn(async move |this, cx| {
                window
                    .update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| {
                            this.git_remote_ended(repository, what, end, window, cx)
                        })
                    })
                    .ok();
            })
            .detach();
        });
    }

    fn git_push(
        &mut self,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let repo = repository.read(cx).repo().clone();
        let program = Config::get(cx).settings.git.program.clone();
        let work = crate::location::file_task(move || {
            let git = git(&program).ok_or_else(|| tr(NO_GIT).to_owned())?;
            git.destination(&repo).map_err(explain)
        });
        cx.spawn_in(window, async move |this, cx| {
            let found = work.await;
            this.update_in(cx, |this, window, cx| match found {
                Ok(Push::To(to)) => {
                    this.git_remote_of(repository, Remote::PushTo(to), window, cx);
                }
                Ok(Push::New(to)) => this.ask_where(repository, to, window, cx),
                Err(err) => this.show_message(err, cx),
            })
            .ok();
        })
        .detach();
    }

    /// The branch is not on the server yet.
    fn ask_where(
        &mut self,
        repository: Entity<Repository>,
        to: Vec<Destination>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(first) = to.first() else {
            return;
        };
        let title = trf!(
            "The branch {} is not on the server yet. Create it?",
            &first.branch
        );
        let mut rows: Vec<_> = to
            .iter()
            .map(|to| (trf!("Create {}", to.name()), String::new()))
            .collect();
        rows.push((tr("Cancel").to_owned(), String::new()));
        self.git_choose(
            title,
            rows,
            move |this, index, window, cx| {
                if let Some(to) = to.get(index) {
                    let what = Remote::PushTo(to.clone());
                    this.git_remote_of(repository.clone(), what, window, cx);
                }
            },
            window,
            cx,
        );
    }

    pub(crate) fn git_choose(
        &mut self,
        title: String,
        rows: Vec<(String, String)>,
        on_choose: impl Fn(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Something else was opened while git was working.
        if self.dialog.is_some() {
            return self.show_message(title, cx);
        }
        self.open_choose(title, rows, 0, on_choose, window, cx);
    }

    fn git_remote_ended(
        &mut self,
        repository: Entity<Repository>,
        what: Remote,
        end: Result<End, GitError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let err = match end {
            Ok(End::Pulled(Pulled::Diverged {
                ahead,
                behind,
                upstream,
            })) => {
                let title = trf!(
                    "You have {} new commit(s), and {} has {}. How shall they be joined?",
                    ahead,
                    upstream.name(),
                    behind
                );
                let rows = [
                    (tr("Merge"), tr("with a commit that joins both")),
                    (tr("Rebase"), tr("yours are put after theirs")),
                    (tr("Cancel"), tr("nothing is changed")),
                ];
                let rows = rows.map(|(a, b)| (a.to_owned(), b.to_owned())).to_vec();
                return self.git_choose(
                    title,
                    rows,
                    move |this, index, window, cx| {
                        let how = match index {
                            0 => Join::Merge,
                            1 => Join::Rebase,
                            _ => return,
                        };
                        let what = Remote::Join(upstream.clone(), how);
                        this.git_remote_of(repository.clone(), what, window, cx);
                    },
                    window,
                    cx,
                );
            }
            Ok(end) => return self.show_message(said(&what, &end, &repository, cx), cx),
            Err(err) => err,
        };
        // Something else was opened while git was working.
        if self.dialog.is_some() {
            return self.show_message(format!("{}: {}", what.name(), explain(err)), cx);
        }
        match err {
            GitError::WouldRun(programs) => {
                let root = repository.read(cx).root().to_owned();
                let (question, note) = trust_question(&root);
                self.open_confirm_files(
                    question,
                    lines(programs.iter().map(String::as_str)),
                    note,
                    move |this, window, cx| match trust(&root, cx) {
                        Ok(()) => this.git_remote_of(repository.clone(), what.clone(), window, cx),
                        Err(err) => this.show_message(err, cx),
                    },
                    window,
                    cx,
                );
            }
            GitError::Behind(name) => {
                let question = trf!(
                    "Not pushed: {name} has commits you do not have yet. Pull them now?",
                    name
                );
                self.open_confirm(
                    question,
                    move |this, window, cx| {
                        this.git_remote_of(repository.clone(), Remote::Pull, window, cx)
                    },
                    window,
                    cx,
                );
            }
            GitError::Failed(text) if what.args().is_some() => {
                let root = repository.read(cx).root().to_owned();
                let args = what.args().unwrap_or_default();
                self.offer_terminal(what.name(), &text, args, root, window, cx);
            }
            GitError::Loose => {
                let question = tr(
                    "The current commit is on no branch, and would be hard to find again. Make a \
                     new branch for it first?",
                );
                self.open_confirm(
                    question,
                    move |this, window, cx| this.git_new_branch(repository.clone(), "", window, cx),
                    window,
                    cx,
                );
            }
            // Mostly changes that are in the way.
            GitError::Local(text) if let Remote::Switch(to) = &what => {
                let new = matches!(to, Switch::New(_));
                let changed = repository
                    .read(cx)
                    .status()
                    .is_some_and(|status| !status.is_clean());
                if new || !changed {
                    return self.show_message(format!("{}: {text}", what.name()), cx);
                }
                self.git_switch_blocked(repository, to.clone(), &text, window, cx);
            }
            GitError::InTheWay(files) => {
                self.open_confirm_files(
                    tr("These files are changed here too. Show the changed files?"),
                    FileBox::new(files.iter().map(|file| ("", file.as_path()))),
                    tr(
                        "Nothing was brought back. Commit or discard the changes, or put them \
                         aside too, then try again.",
                    ),
                    |this, window, cx| this.git_show_changed(window, cx),
                    window,
                    cx,
                );
            }
            err => self.show_message(format!("{}: {}", what.name(), explain(err)), cx),
        }
    }

    /// What git said, and whether to try the same in a terminal.
    pub(crate) fn offer_terminal(
        &mut self,
        name: String,
        text: &str,
        args: Vec<String>,
        dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_confirm_files(
            trf!("{name}: it did not work. Try it in a terminal?", name),
            lines(text.lines()),
            tr("There git can ask for a password, or whether a server is the right one."),
            move |this, _, cx| this.git_in_terminal(args.clone(), dir.clone(), cx),
            window,
            cx,
        );
    }

    fn git_in_terminal(&mut self, args: Vec<String>, root: PathBuf, cx: &mut Context<Self>) {
        let program = Config::get(cx).settings.git.program.clone();
        let terminals = crate::toolbar::Tools::get(cx).terminals().clone();
        let start = move || {
            let git = git(&program).ok_or_else(|| std::io::Error::other(tr(NO_GIT)))?;
            let program = git.program().display().to_string();
            let line = std::iter::once(program.as_str())
                .chain(args.iter().map(String::as_str))
                .map(dc_core::params::quote)
                .collect::<Vec<_>>()
                .join(" ");
            dc_platform::launch::run_in_terminal(&line, &root, true, &terminals)
        };
        self.start_program(tr("Cannot open a terminal").to_owned(), start, cx);
    }
}

fn lines<'a>(lines: impl Iterator<Item = &'a str>) -> FileBox {
    // git sets file names off with a tab, which has no sign of its own.
    let lines: Vec<_> = lines.map(|line| line.replace('\t', "    ")).collect();
    FileBox::new(lines.iter().map(|line| ("", Path::new(line))))
}

/// What stands above and below the programs that would run.
pub(crate) fn trust_question(root: &Path) -> (String, String) {
    (
        trf!("Trust the repository {}?", root.display().to_string()),
        tr(
            "This runs programs that the repository brings along. Only say yes if you know \
             where it is from.",
        )
        .to_owned(),
    )
}

fn activity_name(activity: Activity) -> Option<&'static str> {
    match activity {
        Activity::Merge => Some(tr("merge")),
        Activity::Rebase => Some(tr("rebase")),
        Activity::CherryPick => Some(tr("cherry-pick")),
        Activity::Revert => Some(tr("revert")),
        Activity::Bisect => None,
    }
}

/// How it went, in words.
fn said(what: &Remote, end: &End, repository: &Entity<Repository>, cx: &gpui::App) -> String {
    match end {
        End::Fetched => tr("Fetched. The branch below the panel shows what is new").to_owned(),
        End::Pulled(Pulled::Nothing { ahead: 0 }) => tr("Already up to date").to_owned(),
        End::Pulled(Pulled::Nothing { ahead }) => {
            trf!("Nothing new to pull. Commits to push: {ahead}", ahead)
        }
        End::Pulled(Pulled::Forward { commits }) => trf!("Pulled new commits: {commits}", commits),
        // Asked about.
        End::Pulled(Pulled::Diverged { .. }) => String::new(),
        End::Pushed(Pushed::Nothing) => tr("The server already has everything").to_owned(),
        End::Pushed(Pushed::Done) => match what {
            Remote::PushTo(to) => trf!("Pushed to {}", to.name()),
            _ => tr("Pushed").to_owned(),
        },
        End::Joined(Joined::Done) => match what {
            Remote::Join(..) => trf!("{}: done. You can push now", what.name()),
            _ => tr("Finished. You can push now").to_owned(),
        },
        End::Joined(Joined::Conflicts) => match repository.read(cx).repo().activity() {
            Some(Activity::Merge) => {
                tr("There are conflicts. Solve them with Git ▸ Solve conflict, then commit")
                    .to_owned()
            }
            _ => tr(
                "There are conflicts. Solve them with Git ▸ Solve conflict, then choose \
                 Commands ▸ Git ▸ Continue",
            )
            .to_owned(),
        },
        End::Switched => match what {
            Remote::Switch(to) => trf!("Switched to {}", to.name()),
            Remote::StashAndSwitch(to) => trf!(
                "Switched to {}. Your changes are in git's stash: Commands ▸ Git ▸ Apply git stash",
                to.name()
            ),
            _ => String::new(),
        },
        End::Stashed => {
            tr("Your changes are in git's stash. Commands ▸ Git ▸ Apply git stash brings them back")
                .to_owned()
        }
        End::Unstashed(Applied::Done) => tr("Your changes are back").to_owned(),
        End::Unstashed(Applied::Unstaged) => {
            tr("Your changes are back, but nothing of them is staged any more").to_owned()
        }
        End::Unstashed(Applied::Conflicts) => tr(
            "There are conflicts. Solve them with Git ▸ Solve conflict. The changes are still in \
             git's stash too",
        )
        .to_owned(),
        End::Dropped => tr("Deleted from git's stash").to_owned(),
        End::Aborted => tr("Aborted. The files are as before").to_owned(),
    }
}

/// Why not, and what to do about it.
pub(crate) fn explain(err: GitError) -> String {
    match err {
        GitError::Unfinished(activity) => match activity_name(activity) {
            Some(name) => trf!("Finish or abort the {name} first", name),
            None => error_text(err),
        },
        GitError::NothingOpen => tr("There is nothing to continue").to_owned(),
        GitError::NoBranch => tr("No branch is checked out here").to_owned(),
        GitError::NoCommit => tr("There is no commit yet").to_owned(),
        GitError::NoRemote => tr("This repository has no server (git remote)").to_owned(),
        GitError::NoUpstream(name) => {
            trf!(
                "The branch {name} is not on the server yet. Push it first",
                name
            )
        }
        GitError::Gone(name) => trf!("{name} is no longer on the server", name),
        GitError::NotCommitted => tr("The last commit does not have this file").to_owned(),
        GitError::NotPushed => {
            tr("The last commit is not on the server yet. Push it first").to_owned()
        }
        GitError::NoChanges => tr("There are no changes to put aside").to_owned(),
        GitError::NotStashed => tr("This is not in git's stash any more").to_owned(),
        GitError::NoWebsite => tr("The website of this server is not known").to_owned(),
        err => error_text(err),
    }
}
