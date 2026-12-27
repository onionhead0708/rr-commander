// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The commit window (`cm_GitCommit`, ADR-000164): all changed files of a
//! repository with a tick for "staged", and the message.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use dc_git::{Activity, Change, Discard, Git, GitError, Kind, Last, Repo};
use gpui::{
    AnyWindowHandle, App, AppContext as _, ClickEvent, Context, Entity, FocusHandle, Global,
    KeyDownEvent, ListHorizontalSizingBehavior, Render, ScrollStrategy, SharedString, Subscription,
    UniformListScrollHandle, WeakEntity, Window, div, prelude::*, px, size, uniform_list,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Root, TitleBar,
    checkbox::Checkbox,
    input::{Enter, InputEvent, Textarea, TextareaState},
    scroll::{Scrollbar, ScrollbarMode},
};

use crate::{
    buttons::{ButtonIcon, ButtonRow, icon_button},
    config::Config,
    dialog::button,
    file_box::{self, FileBox},
    git::{Comparison, NO_GIT, Repository, compare_task, error_text, git, no_repository, trust},
    git_actions,
    git_merge::{Merged, merge_task, name_of, solved_question, stage_kept},
    git_remote::{Remote, trust_question},
    i18n::{tr, trf},
    workspace::Workspace,
};

const ROW: f32 = 24.0;

/// Messages not committed yet, by the repository's root.
#[derive(Default)]
struct Drafts(HashMap<PathBuf, String>);

impl Global for Drafts {}

/// The open windows, by the repository's root.
#[derive(Default)]
struct Windows(HashMap<PathBuf, AnyWindowHandle>);

impl Global for Windows {}

impl Workspace {
    /// `cm_GitCommit`: opens the window of the repository (or raises it).
    pub(crate) fn open_commit_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repository) = self.active_panel().read(cx).repository().cloned() else {
            return self.show_message(no_repository(cx).into(), cx);
        };
        if repository.read(cx).is_untrusted() {
            return self.show_git_problem(self.active, window, cx);
        }
        let root = repository.read(cx).root().to_owned();
        if let Some(handle) = cx.default_global::<Windows>().0.get(&root).copied()
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return;
        }
        let workspace = cx.entity().downgrade();
        let main = window.window_handle();
        let bounds = gpui::Bounds::centered(None, size(px(820.0), px(640.0)), cx);
        let opened = cx.open_window(
            crate::chrome::window_options(bounds, size(px(560.0), px(420.0))),
            |window, cx| {
                window.set_window_title(tr("Commit — RR Commander"));
                let view = cx.new(|cx| CommitWindow::new(workspace, main, repository, window, cx));
                cx.new(|cx| Root::new(view, window, cx))
            },
        );
        match opened {
            Ok(handle) => {
                let windows = &mut cx.default_global::<Windows>().0;
                windows.insert(root, handle.into());
            }
            Err(err) => tracing::error!("cannot open the commit window: {err:#}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tick {
    Off,
    /// Staged, and changed again.
    Half,
    On,
}

/// A file in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    change: Change,
    /// Its name in the last commit, if that was another one.
    was: Option<PathBuf>,
}

impl Row {
    fn tick(&self) -> Tick {
        match self.change.kind {
            Kind::Tracked {
                staged: true,
                changed,
                ..
            } => match changed {
                true => Tick::Half,
                false => Tick::On,
            },
            _ => Tick::Off,
        }
    }

    fn word(&self) -> &'static str {
        match self.change.kind {
            Kind::Conflict => tr("conflict"),
            Kind::Tracked { removed, gone, .. } if removed || gone => tr("deleted"),
            Kind::Tracked { .. } if self.was.is_some() => tr("renamed"),
            Kind::Tracked { added: false, .. } => tr("changed"),
            _ => tr("new"),
        }
    }

    fn text(&self) -> String {
        let name = |path: &Path| path.display().to_string().replace(char::is_control, "�");
        match &self.was {
            Some(was) => format!("{} → {}", name(was), name(&self.change.path)),
            None => name(&self.change.path),
        }
    }

    /// The comparison that shows most of what is different.
    fn comparison(&self) -> Comparison {
        match self.tick() {
            Tick::On => Comparison::Staged,
            _ => Comparison::Head,
        }
    }
}

/// The rows for `changes`; a renamed file is one row.
fn rows(changes: Vec<Change>, renames: Vec<(PathBuf, PathBuf)>) -> Vec<Row> {
    let mut was: HashMap<PathBuf, PathBuf> =
        renames.into_iter().map(|(old, new)| (new, old)).collect();
    let old: std::collections::HashSet<PathBuf> = was.values().cloned().collect();
    let mut rows: Vec<Row> = changes
        .into_iter()
        .filter(|change| match change.kind {
            Kind::Repository | Kind::Ignored => false,
            Kind::Tracked { removed: true, .. } => !old.contains(&change.path),
            _ => true,
        })
        .map(|change| Row {
            was: match change.kind {
                Kind::Tracked { added: true, .. } => was.remove(&change.path),
                _ => None,
            },
            change,
        })
        .collect();
    // What stops a commit first; else by name, with a tick or without.
    rows.sort_by(|a, b| {
        let key = |row: &Row| row.change.kind != Kind::Conflict;
        (key(a), &a.change.path).cmp(&(key(b), &b.change.path))
    });
    rows
}

/// What git says about the repository.
struct Contents {
    rows: Vec<Row>,
    last: Option<Last>,
    activity: Option<Activity>,
    prepared: Option<String>,
}

fn read(git: &Git, repo: &Repo, trusted: bool) -> Result<Contents, GitError> {
    // The root: all of them.
    let changes = git.changes(repo, trusted, &[PathBuf::new()])?;
    Ok(Contents {
        rows: rows(changes, git.renames(repo)?),
        last: git.last(repo)?,
        activity: repo.activity(),
        prepared: repo.prepared_message(),
    })
}

/// A question in the window.
struct Question {
    text: String,
    files: Option<FileBox>,
    note: String,
    then: Then,
    /// The file can be kept, which `then` does, or deleted.
    delete: Option<Vec<Change>>,
}

enum Then {
    Stage(Vec<Change>),
    /// Stage a file that the other side deleted.
    Keep(Vec<Change>),
    Discard(Discard),
    /// Trust the repository, and commit.
    Trust,
    /// Commit a merge without any changes.
    Merge,
}

/// The window.
pub(crate) struct CommitWindow {
    workspace: WeakEntity<Workspace>,
    /// The workspace's window.
    main: AnyWindowHandle,
    repository: Entity<Repository>,
    repo: Repo,
    focus: FocusHandle,
    message: Entity<TextareaState>,
    rows: Vec<Row>,
    longest: Option<usize>,
    cursor: usize,
    scroll: UniformListScrollHandle,
    last: Option<Last>,
    activity: Option<Activity>,
    amend: bool,
    /// Push after committing.
    push: bool,
    /// The message of the other mode, amending or not.
    other: Option<String>,
    question: Option<Question>,
    /// What git is doing for us now.
    busy: Option<&'static str>,
    /// The files are being read, and again after that.
    reading: bool,
    again: bool,
    loaded: bool,
    status: String,
    /// What git and the hooks say about a commit that failed.
    failure: Option<Vec<SharedString>>,
    _subscriptions: Vec<Subscription>,
}

impl CommitWindow {
    fn new(
        workspace: WeakEntity<Workspace>,
        main: AnyWindowHandle,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let repo = repository.read(cx).repo().clone();
        let draft = cx.default_global::<Drafts>().0.get(&repo.root).cloned();
        let message = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(tr("What this commit does"))
                .default_value(draft.unwrap_or_default())
        });
        message.update(cx, |message, cx| message.focus(window, cx));
        let subscriptions = vec![
            cx.subscribe(&message, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.keep_draft(cx);
                }
            }),
            cx.observe_in(&repository, window, |this, _, window, cx| {
                this.reload(window, cx)
            }),
            // Files may have been changed that nobody watches.
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.reload(window, cx);
                }
            }),
        ];
        let mut this = Self {
            workspace,
            main,
            repository,
            repo,
            focus: cx.focus_handle(),
            message,
            rows: Vec::new(),
            longest: None,
            cursor: 0,
            scroll: UniformListScrollHandle::new(),
            last: None,
            activity: None,
            amend: false,
            push: false,
            other: None,
            question: None,
            busy: None,
            reading: false,
            again: false,
            loaded: false,
            status: String::new(),
            failure: None,
            _subscriptions: subscriptions,
        };
        this.reload(window, cx);
        this
    }

    fn keep_draft(&mut self, cx: &mut Context<Self>) {
        // The one of the last commit is not a draft.
        if !self.amend {
            let text = self.message.read(cx).value().to_string();
            let root = self.repo.root.clone();
            cx.default_global::<Drafts>().0.insert(root, text);
        }
    }

    fn set_message(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.message
            .update(cx, |message, cx| message.set_value(text, window, cx));
        self.keep_draft(cx);
    }

    /// Runs `work` with git off the UI thread.
    fn with_git<T: Send + 'static, W>(
        &self,
        work: W,
        cx: &App,
    ) -> impl Future<Output = Result<T, Refusal>> + use<T, W>
    where
        W: FnOnce(&Git, &Repo, bool) -> Result<T, GitError> + Send + 'static,
    {
        let settings = &Config::get(cx).settings.git;
        let trusted = crate::git::is_trusted(settings, &self.repo.root);
        let (program, repo) = (settings.program.clone(), self.repo.clone());
        crate::location::file_task(move || {
            let git = git(&program).ok_or_else(|| Refusal::Text(tr(NO_GIT).to_owned()))?;
            work(&git, &repo, trusted).map_err(|err| match err {
                GitError::WouldRun(programs) => Refusal::WouldRun(programs),
                err => Refusal::Text(error_text(err)),
            })
        })
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.reading {
            self.again = true;
            return;
        }
        self.reading = true;
        let work = self.with_git(read, cx);
        cx.spawn_in(window, async move |this, cx| {
            let contents = work.await;
            this.update_in(cx, |this, window, cx| {
                this.reading = false;
                match contents {
                    Ok(contents) => this.show(contents, window, cx),
                    Err(refusal) => this.status = refusal.text(),
                }
                if std::mem::take(&mut this.again) {
                    this.reload(window, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn show(&mut self, contents: Contents, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.rows.get(self.cursor);
        let at = at.map(|row| row.change.path.clone());
        self.rows = contents.rows;
        let same = at.and_then(|at| self.rows.iter().position(|row| row.change.path == at));
        let most = self.rows.len().saturating_sub(1);
        self.cursor = same.unwrap_or(self.cursor.min(most));
        self.longest = (0..self.rows.len()).max_by_key(|&i| self.rows[i].text().chars().count());
        self.last = contents.last;
        self.activity = contents.activity;
        self.loaded = true;
        if self.amend && !self.can_amend() {
            self.toggle_amend(window, cx);
        }
        if let Some(prepared) = contents.prepared
            && !self.amend
            && self.message.read(cx).value().trim().is_empty()
        {
            self.set_message(prepared, window, cx);
        }
    }

    fn can_amend(&self) -> bool {
        // git refuses in the middle of these, or in a rebase changes a commit
        // that has nothing to do with the conflict.
        let between = matches!(
            self.activity,
            Some(Activity::Merge | Activity::Rebase | Activity::CherryPick | Activity::Revert)
        );
        self.last.is_some() && !between
    }

    fn toggle_amend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || !self.amend && !self.can_amend() {
            return;
        }
        let text = self.message.read(cx).value().to_string();
        let other = self.other.replace(text);
        self.amend = !self.amend;
        let last = || self.last.as_ref().map(|last| last.message.clone());
        let text = other.or_else(|| last().filter(|_| self.amend));
        self.set_message(text.unwrap_or_default(), window, cx);
        cx.notify();
    }

    // --- the files ----------------------------------------------------------

    fn move_cursor(&mut self, to: usize, cx: &mut Context<Self>) {
        self.cursor = to.min(self.rows.len().saturating_sub(1));
        self.scroll
            .scroll_to_item(self.cursor, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Stages or unstages the file under the cursor.
    fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(self.cursor) else {
            return;
        };
        let changes = vec![row.change.clone()];
        match row.tick() {
            Tick::On => self.write(Git::unstage, changes, window, cx),
            _ => self.stage(changes, window, cx),
        }
    }

    fn toggle_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let changes = self.rows.iter().map(|row| row.change.clone()).collect();
        match self.all() {
            Tick::On => self.write(Git::unstage, changes, window, cx),
            _ => self.stage(changes, window, cx),
        }
    }

    /// The tick for all files together.
    fn all(&self) -> Tick {
        let has = |tick| self.rows.iter().any(|row| row.tick() == tick);
        match (has(Tick::On), has(Tick::Half), has(Tick::Off)) {
            (true, false, false) => Tick::On,
            (false, false, _) => Tick::Off,
            _ => Tick::Half,
        }
    }

    fn stage(&mut self, changes: Vec<Change>, window: &mut Window, cx: &mut Context<Self>) {
        let conflicts = git_actions::conflicts(&changes);
        if conflicts.is_empty() {
            return self.write(Git::stage, changes, window, cx);
        }
        let (text, note) = git_actions::resolve_question();
        self.ask(
            Question {
                text,
                files: Some(FileBox::new(conflicts.into_iter().map(|path| ("", path)))),
                note,
                then: Then::Stage(changes),
                delete: None,
            },
            window,
            cx,
        );
    }

    fn write(
        &mut self,
        write: fn(&Git, &Repo, bool, &[Change]) -> Result<(), GitError>,
        changes: Vec<Change>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() || changes.is_empty() {
            return;
        }
        self.busy = Some("");
        self.status.clear();
        let work = self.with_git(
            move |git, repo, trusted| write(git, repo, trusted, &changes),
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let done = work.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = None;
                if let Err(refusal) = done {
                    this.status = refusal.text();
                }
                this.changed(window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// We changed something: reads the files here, and for the panels.
    fn changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.repository
            .update(cx, |repository, cx| repository.look_now(cx));
        self.reload(window, cx);
        cx.notify();
    }

    fn compare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(self.cursor) else {
            return;
        };
        if row.change.kind == Kind::Conflict {
            let change = row.change.clone();
            return self.solve(change, window, cx);
        }
        let (path, comparison) = (row.change.path.clone(), row.comparison());
        let work = compare_task(&self.repo, comparison, path, cx);
        self.status.clear();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let sides = work.await;
            this.update_in(cx, |this, _, cx| {
                this.status = match sides {
                    Ok(Some(paths)) => {
                        let workspace = this.workspace.clone();
                        // Its messages are shown in the main window, maybe
                        // behind this one.
                        workspace
                            .update(cx, |ws, cx| {
                                ws.clear_message();
                                ws.run_differ(&paths, false, cx);
                                ws.message().unwrap_or_default().to_owned()
                            })
                            .unwrap_or_default()
                    }
                    Ok(None) => tr("no differences").to_owned(),
                    Err(err) => err,
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Opens a file in conflict in the merge tool.
    fn solve(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        let work = merge_task(&self.repo, change.path.clone(), cx);
        self.status = tr("Opened in the merge tool").to_owned();
        cx.notify();
        let (main, workspace) = (self.main, self.workspace.clone());
        let repository = self.repository.clone();
        cx.spawn_in(window, async move |this, cx| {
            let merged = work.await;
            let here = {
                let (merged, change) = (merged.clone(), change.clone());
                this.update_in(cx, |this, window, cx| {
                    this.solved(change, merged, window, cx)
                })
            };
            if here.is_err() {
                // This window was closed meanwhile.
                main.update(cx, |_, window, cx| {
                    workspace.update(cx, |ws, cx| {
                        ws.git_merged(repository, change.path, merged, window, cx)
                    })
                })
                .ok();
            }
        })
        .detach();
    }

    fn solved(
        &mut self,
        change: Change,
        merged: Merged,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = name_of(&change.path);
        self.status.clear();
        cx.notify();
        let question = match merged {
            Merged::Open(text) => {
                self.status = text;
                return self.changed(window, cx);
            }
            // Another one is being answered.
            _ if self.question.is_some() || self.busy.is_some() => {
                self.status = trf!("{name}: stage it if the conflict is solved", name);
                return;
            }
            Merged::Solved { before } => {
                let (text, note) = solved_question(&before);
                Question {
                    text,
                    files: Some(FileBox::new(std::iter::once(("", change.path.as_path())))),
                    note,
                    then: Then::Stage(vec![change]),
                    delete: None,
                }
            }
            Merged::Gone { question } => Question {
                text: question,
                files: None,
                note: tr("Keep the file, or delete it? A deleted file goes to the trash.")
                    .to_owned(),
                then: Then::Keep(vec![change.clone()]),
                delete: Some(vec![change]),
            },
        };
        self.ask(question, window, cx);
    }

    fn delete_conflict(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(changes) = self.question.take().and_then(|question| question.delete) else {
            return;
        };
        cx.notify();
        let done = self.when_done(window, cx);
        let repository = self.repository.clone();
        self.workspace
            .update(cx, |ws, cx| {
                ws.git_delete_conflict(&repository, changes, done, cx)
            })
            .ok();
    }

    /// Reads the files again, when the main window has done something.
    fn when_done(&self, window: &Window, cx: &Context<Self>) -> impl FnOnce(&mut App) + use<> {
        let own = window.window_handle();
        let this = cx.weak_entity();
        move |cx: &mut App| {
            own.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| this.changed(window, cx)).ok();
            })
            .ok();
        }
    }

    fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(self.cursor) else {
            return;
        };
        let what = Discard::of(
            std::slice::from_ref(&row.change),
            std::slice::from_ref(&row.change.path),
        );
        if what.is_empty() {
            self.status = git_actions::nothing_to_discard(&what).to_owned();
            return cx.notify();
        }
        let (text, note) = git_actions::question(&what);
        self.ask(
            Question {
                text,
                files: Some(FileBox::new(git_actions::listed(&what))),
                note,
                then: Then::Discard(what),
                delete: None,
            },
            window,
            cx,
        );
    }

    // --- questions ----------------------------------------------------------

    fn ask(&mut self, question: Question, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_none() {
            self.question = Some(question);
            // Enter is an answer now, not a new line.
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    fn answer(&mut self, yes: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(question) = self.question.take() else {
            return;
        };
        cx.notify();
        match question.then {
            _ if !yes => {}
            Then::Stage(changes) => self.write(Git::stage, changes, window, cx),
            Then::Keep(changes) => self.write(stage_kept, changes, window, cx),
            Then::Discard(what) => {
                let done = self.when_done(window, cx);
                let repo = self.repo.clone();
                self.workspace
                    .update(cx, |ws, cx| ws.discard_then(repo, what, done, cx))
                    .ok();
            }
            Then::Trust => match trust(&self.repo.root, cx) {
                Ok(()) => self.commit_now(window, cx),
                Err(err) => self.status = err,
            },
            Then::Merge => self.commit_now(window, cx),
        }
    }

    // --- committing ---------------------------------------------------------

    /// Why there is nothing to commit, if so.
    fn obstacle(&self, cx: &App) -> Option<&'static str> {
        if !self.loaded {
            return Some(tr("Still reading the files"));
        }
        if self.rows.iter().any(|r| r.change.kind == Kind::Conflict) {
            return Some(tr("Solve the conflicts and stage the files first"));
        }
        // A merge may well change nothing.
        if !self.any_staged() && !self.amend && self.activity != Some(Activity::Merge) {
            return Some(tr("Nothing is staged: tick the files to commit"));
        }
        if self.message.read(cx).value().trim().is_empty() {
            return Some(tr("Write a message first"));
        }
        if self.push && self.amend && self.last.as_ref().is_some_and(|last| last.pushed) {
            return Some(tr("The server would refuse the changed commit"));
        }
        None
    }

    fn any_staged(&self) -> bool {
        self.rows.iter().any(|row| row.tick() != Tick::Off)
    }

    fn commit(&mut self, push: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.question.is_some() {
            return;
        }
        self.push = push;
        self.failure = None;
        cx.notify();
        if let Some(obstacle) = self.obstacle(cx) {
            self.status = obstacle.to_owned();
            return;
        }
        // Files may just have been unstaged, and with them the merge.
        let merge = self.activity == Some(Activity::Merge);
        if merge && !self.any_staged() && !self.rows.is_empty() {
            let question = Question {
                text: tr("Commit this merge without any staged changes?").to_owned(),
                files: None,
                note: tr("What the other branch changed is then left out for good.").to_owned(),
                then: Then::Merge,
                delete: None,
            };
            return self.ask(question, window, cx);
        }
        self.commit_now(window, cx);
    }

    fn commit_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = Some(tr("Committing…"));
        self.status.clear();
        let amend = self.amend;
        let message = self.message.read(cx).value().to_string();
        let work = self.with_git(
            move |git, repo, trusted| {
                git.commit(repo, trusted, &message, amend)?;
                // The commit is made, whatever comes now.
                Ok(git.last(repo).ok().flatten())
            },
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let done = work.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = None;
                match done {
                    Ok(last) => this.committed(last, window, cx),
                    Err(Refusal::WouldRun(programs)) => {
                        let (text, note) = trust_question(&this.repo.root);
                        let programs = programs.iter().map(|name| ("", Path::new(name)));
                        let question = Question {
                            text,
                            files: Some(FileBox::new(programs)),
                            note,
                            then: Then::Trust,
                            delete: None,
                        };
                        this.ask(question, window, cx);
                    }
                    Err(Refusal::Text(text)) => {
                        this.status = tr("Not committed").to_owned();
                        this.failure = Some(text.lines().map(|l| l.to_owned().into()).collect());
                    }
                }
                // Hooks may have changed files too.
                this.changed(window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn committed(&mut self, last: Option<Last>, window: &mut Window, cx: &mut Context<Self>) {
        // A message begun before amending is still wanted.
        let next = match std::mem::take(&mut self.amend) {
            true => self.other.take(),
            false => None,
        };
        self.other = None;
        self.set_message(next.unwrap_or_default(), window, cx);
        self.status = match last {
            Some(last) => {
                let title = last.message.lines().next().unwrap_or_default().to_owned();
                trf!("Committed {}: {}", last.id, title)
            }
            None => tr("Committed").to_owned(),
        };
        if std::mem::take(&mut self.push) {
            // Its questions are asked in the main window.
            let (workspace, repository) = (self.workspace.clone(), self.repository.clone());
            self.main
                .update(cx, |_, window, cx| {
                    window.activate_window();
                    workspace.update(cx, |ws, cx| {
                        ws.git_remote_of(repository, Remote::Push, window, cx)
                    })
                })
                .ok();
            return window.remove_window();
        }
        // With files left there may be another commit to make.
        if self.rows.iter().all(|row| row.tick() == Tick::On) {
            let status = self.status.clone();
            self.workspace
                .update(cx, |ws, cx| ws.show_message(status, cx))
                .ok();
            window.remove_window();
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if let Some(question) = &self.question {
            match key {
                "enter" | "y" => self.answer(true, window, cx),
                "escape" | "n" => self.answer(false, window, cx),
                _ => {
                    if let Some(files) = &question.files
                        && file_box::is_key(key)
                    {
                        files.on_key(key);
                    }
                }
            }
            cx.stop_propagation();
            return cx.notify();
        }
        let in_list = self.focus.is_focused(window);
        const PAGE: usize = 10;
        match key {
            "escape" => window.remove_window(),
            "enter" if modifiers.secondary() => self.commit(false, window, cx),
            "enter" if in_list => self.compare(window, cx),
            "space" if in_list => self.toggle(window, cx),
            "delete" if in_list => self.discard(window, cx),
            "tab" if in_list => {
                self.message
                    .update(cx, |message, cx| message.focus(window, cx));
            }
            "up" if in_list => self.move_cursor(self.cursor.saturating_sub(1), cx),
            "down" if in_list => self.move_cursor(self.cursor + 1, cx),
            "pageup" if in_list => self.move_cursor(self.cursor.saturating_sub(PAGE), cx),
            "pagedown" if in_list => self.move_cursor(self.cursor + PAGE, cx),
            "home" if in_list => self.move_cursor(0, cx),
            "end" if in_list => self.move_cursor(usize::MAX, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    // --- drawing ------------------------------------------------------------

    fn render_tick(&self, tick: Tick, cx: &App) -> gpui::Div {
        let theme = cx.theme();
        div()
            .size(px(14.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_xs()
            .border_1()
            .border_color(theme.muted_foreground)
            .text_size(px(11.0))
            .when(tick != Tick::Off, |d| {
                d.bg(theme.primary)
                    .border_color(theme.primary)
                    .text_color(theme.primary_foreground)
                    .child(if tick == Tick::On { "✓" } else { "–" })
            })
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        // The empty one at the end keeps the last file clear of the
        // scrollbar.
        let Some(row) = self.rows.get(index) else {
            return div().h(px(ROW)).into_any_element();
        };
        let theme = cx.theme().clone();
        let cursor = index == self.cursor;
        div()
            .id(index)
            .h(px(ROW))
            .min_w_full()
            .pr(px(20.0))
            .flex()
            .flex_row()
            .items_center()
            .whitespace_nowrap()
            .border_1()
            .border_color(gpui::transparent_black())
            .when(cursor, |d| {
                d.bg(theme.list_active)
                    .border_color(theme.list_active_border)
            })
            .when(!cursor, |d| d.hover(|d| d.bg(theme.list_hover)))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                window.focus(&this.focus, cx);
                this.move_cursor(index, cx);
                if event.click_count() == 2 {
                    this.compare(window, cx);
                }
            }))
            .child(
                div()
                    .id(("tick", index))
                    .h_full()
                    .w(px(30.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .child(self.render_tick(row.tick(), cx))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        window.focus(&this.focus, cx);
                        this.move_cursor(index, cx);
                        this.toggle(window, cx);
                    })),
            )
            .child(
                div()
                    .w(px(80.0))
                    .flex_none()
                    .text_color(theme.muted_foreground)
                    .child(row.word()),
            )
            .child(div().flex_none().child(row.text()))
            .into_any_element()
    }

    fn render_question(&self, question: &Question, cx: &mut Context<Self>) -> gpui::Div {
        let theme = cx.theme().clone();
        let answer = |id: &'static str, text: &'static str, yes: bool| {
            button(&theme, id.into(), text.into(), yes).on_click(
                cx.listener(move |this, _: &ClickEvent, window, cx| this.answer(yes, window, cx)),
            )
        };
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::black().opacity(0.35))
            .child(
                div()
                    .w(px(520.0))
                    .p_3()
                    .gap_2()
                    .flex()
                    .flex_col()
                    .bg(theme.popover)
                    .text_color(theme.popover_foreground)
                    .border_1()
                    .border_color(theme.border)
                    .rounded_md()
                    .shadow_lg()
                    .child(question.text.clone())
                    .children(question.files.as_ref().map(|files| files.render(&theme)))
                    .child(question.note.clone())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .justify_end()
                            .map(|buttons| match question.delete {
                                None => buttons
                                    .child(answer("yes", tr("Yes"), true))
                                    .child(answer("no", tr("No"), false)),
                                Some(_) => buttons
                                    .child(answer("yes", tr("Keep"), true))
                                    .child(
                                        button(&theme, "delete".into(), tr("Delete").into(), false)
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, window, cx| {
                                                    this.delete_conflict(window, cx)
                                                },
                                            )),
                                    )
                                    .child(answer("no", tr("Cancel"), false)),
                            }),
                    ),
            )
    }
}

/// Why git did not do it.
enum Refusal {
    Text(String),
    WouldRun(Vec<String>),
}

impl Refusal {
    fn text(self) -> String {
        match self {
            Self::Text(text) => text,
            Self::WouldRun(programs) => error_text(GitError::WouldRun(programs)),
        }
    }
}

impl Render for CommitWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let line = || div().flex().flex_row().items_center().gap_2().flex_none();
        let place = format!(
            "{}   {}",
            self.repo.root.display(),
            self.repository.read(cx).line().unwrap_or_default()
        );
        let staged = self.rows.iter().filter(|r| r.tick() != Tick::Off).count();
        let count = trf!("{} of {} files staged", staged, self.rows.len());
        let list = uniform_list(
            "changes",
            self.rows.len() + 1,
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                range.map(|index| this.render_row(index, cx)).collect()
            }),
        )
        .track_scroll(&self.scroll)
        .with_width_from_item(self.longest)
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .size_full();
        let empty = (self.loaded && self.rows.is_empty()).then(|| {
            div()
                .absolute()
                .top_2()
                .left_2()
                .text_color(theme.muted_foreground)
                .child(tr("Nothing has changed since the last commit."))
        });
        let warning = (self.amend && self.last.as_ref().is_some_and(|last| last.pushed)).then(|| {
            div()
                .flex_none()
                .text_color(theme.danger)
                .child(tr("This commit is already on the server. If you change it, the next push is refused."))
        });
        let failure = self.failure.as_ref().map(|lines| {
            div()
                .id("failure")
                .flex_none()
                .max_h(px(150.0))
                .overflow_y_scroll()
                .p_2()
                .border_1()
                .border_color(theme.danger)
                .rounded_sm()
                .font_family(theme.mono_font_family.clone())
                .text_size(px(12.0))
                .children(lines.iter().map(|line| {
                    // An empty line would have no height.
                    let line = if line.is_empty() {
                        " ".into()
                    } else {
                        line.clone()
                    };
                    div().child(line)
                }))
        });
        let status = match self.busy {
            Some(busy) if !busy.is_empty() => busy.to_owned(),
            _ => self.status.clone(),
        };
        let commit_text = match self.amend {
            true => tr("Amend (Ctrl+Enter)"),
            false => tr("Commit (Ctrl+Enter)"),
        };
        let commit_text = match cfg!(target_os = "macos") {
            true => commit_text.replace("Ctrl+Enter", "⌘↩"),
            false => commit_text.to_owned(),
        };

        div()
            .id("commit-window")
            .relative()
            .track_focus(&self.focus)
            // The field would put in a line first.
            .capture_action(cx.listener(|this, enter: &Enter, window, cx| {
                if enter.secondary {
                    cx.stop_propagation();
                    this.commit(false, window, cx);
                }
            }))
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.0))
            .when(crate::chrome::own_title_bar(window), |this| {
                this.child(TitleBar::new().child(div().flex_1().text_center().child(tr("Commit"))))
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p_3()
                    .gap_2()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex_none()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(theme.muted_foreground)
                            .child(place),
                    )
                    .child(
                        line()
                            .child(
                                div()
                                    .id("all")
                                    .w(px(30.0))
                                    .flex()
                                    .justify_center()
                                    .cursor_pointer()
                                    .child(self.render_tick(self.all(), cx))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.toggle_all(window, cx)
                                    })),
                            )
                            .child(div().flex_1().child(count))
                            .child(div().text_color(theme.muted_foreground).child(
                                match self.rows.get(self.cursor) {
                                    Some(row) if row.change.kind == Kind::Conflict => {
                                        tr("Space: stage   Enter: solve conflict")
                                    }
                                    _ => tr("Space: stage   Enter: compare   Del: discard"),
                                },
                            )),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h(px(80.0))
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.colors.list)
                            .overflow_hidden()
                            .child(list)
                            .children(empty)
                            .child(Scrollbar::new(&self.scroll).mode(ScrollbarMode::Always)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .child(Textarea::new(&self.message).h(px(130.0))),
                    )
                    .children(warning)
                    .children(failure)
                    .child(
                        line()
                            .child(
                                Checkbox::new("amend")
                                    .label(tr("Amend the last commit"))
                                    .checked(self.amend)
                                    .disabled(!self.can_amend())
                                    .on_click(cx.listener(|this, _: &bool, window, cx| {
                                        this.toggle_amend(window, cx)
                                    })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_color(theme.muted_foreground)
                                    .child(status),
                            )
                            .child(
                                ButtonRow::new()
                                    .accept(
                                        icon_button(
                                            &theme,
                                            "commit",
                                            ButtonIcon::Check,
                                            commit_text,
                                            true,
                                        )
                                        .on_click(
                                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                                this.commit(false, window, cx)
                                            }),
                                        ),
                                    )
                                    .other(
                                        icon_button(
                                            &theme,
                                            "push",
                                            ButtonIcon::Upload,
                                            match self.amend {
                                                true => tr("Amend & Push"),
                                                false => tr("Commit & Push"),
                                            },
                                            false,
                                        )
                                        .on_click(
                                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                                this.commit(true, window, cx)
                                            }),
                                        ),
                                    )
                                    .cancel(
                                        icon_button(
                                            &theme,
                                            "close",
                                            ButtonIcon::Cross,
                                            tr("Close"),
                                            false,
                                        )
                                        .on_click(|_, window, _| window.remove_window()),
                                    ),
                            ),
                    ),
            )
            .children(
                self.question
                    .as_ref()
                    .map(|question| self.render_question(question, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracked(path: &str, x: char, y: char) -> Change {
        Change {
            path: path.into(),
            kind: Kind::Tracked {
                staged: x != '.',
                added: x == 'A',
                removed: x == 'D',
                changed: y != '.',
                gone: y == 'D',
                no_contents: false,
            },
        }
    }

    fn other(path: &str, kind: Kind) -> Change {
        Change {
            path: path.into(),
            kind,
        }
    }

    #[test]
    fn a_row_for_each_file() {
        let changes = vec![
            tracked("both", 'M', 'M'),
            tracked("gone", '.', 'D'),
            tracked("new", 'A', '.'),
            tracked("old", 'D', '.'),
            tracked("removed", 'D', '.'),
            other("untracked", Kind::Untracked),
            other("z", Kind::Conflict),
            other("inner", Kind::Repository),
        ];
        let rows = rows(changes, vec![("old".into(), "new".into())]);
        let shown: Vec<_> = rows
            .iter()
            .map(|row| (row.tick(), row.word(), row.text()))
            .collect();
        let row = |tick, word, text: &str| (tick, word, text.to_owned());
        assert_eq!(
            shown,
            [
                row(Tick::Off, "conflict", "z"),
                row(Tick::Half, "changed", "both"),
                row(Tick::Off, "deleted", "gone"),
                row(Tick::On, "renamed", "old → new"),
                row(Tick::On, "deleted", "removed"),
                row(Tick::Off, "new", "untracked"),
            ]
        );
    }
}
