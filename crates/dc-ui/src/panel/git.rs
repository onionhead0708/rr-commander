// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What a panel shows of git (ADR-000172).

use std::{
    collections::HashSet,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
};

use dc_git::{Mark, State, Status};
use gpui::{Context, Entity, Subscription};

use super::{FilePanel, RowRef};
use crate::i18n::tr;
use crate::model::{Row, SortColumn};
use crate::{
    config::Config,
    git::{Repository, Sign, on_network, repository},
};

/// The repository a panel is in.
pub(super) struct InRepository {
    repository: Entity<Repository>,
    /// The panel's folder from the repository's root; `None` while the panel
    /// goes elsewhere. The repository is kept until it is known whether the
    /// new place is in it, or its status would have to be read again.
    prefix: Option<PathBuf>,
    /// What the rows were last sorted for.
    sorted: Option<Sorted>,
    _observed: Subscription,
}

/// The status, the panel's folder, its rows and how many repositories are
/// among them.
type Sorted = (Option<Arc<Status>>, Option<PathBuf>, u64, usize);

impl FilePanel {
    /// The repository shown, if any.
    pub(crate) fn repository(&self) -> Option<&Entity<Repository>> {
        let git = self.git.as_ref()?;
        git.prefix.as_ref().map(|_| &git.repository)
    }

    /// Looks which repository the panel is in, and reads its status again.
    pub(super) fn find_repository(&mut self, refresh: bool, cx: &mut Context<Self>) {
        if !refresh {
            self.repositories.clear();
            if let Some(git) = &mut self.git {
                git.prefix = None;
            }
        }
        let settings = &Config::get(cx).settings.git;
        let (enabled, network) = (settings.enabled, settings.network);
        let Some(dir) = self.location.local_dir().filter(|_| enabled) else {
            self.git = None;
            self.repositories.clear();
            return;
        };
        let dir = dir.to_owned();
        let look = dir.clone();
        let place = crate::location::file_task(move || {
            if !network && on_network(&look) {
                return None;
            }
            dc_git::find(&look)
        });
        cx.spawn(async move |this, cx| {
            let place = place.await;
            this.update(cx, |this, cx| {
                if this.location.local_dir() != Some(dir.as_path()) {
                    return;
                }
                let Some(place) = place else {
                    if this.git.take().is_some() {
                        cx.notify();
                    }
                    return;
                };
                let repository = repository(place.repo, cx);
                repository.update(cx, |repository, cx| repository.look(cx));
                match &mut this.git {
                    Some(git) if git.repository == repository => git.prefix = Some(place.prefix),
                    git => {
                        *git = Some(InRepository {
                            _observed: cx.observe(&repository, |_, _, cx| cx.notify()),
                            repository,
                            prefix: Some(place.prefix),
                            sorted: None,
                        });
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The panel is looked at again: things may have changed that nobody
    /// watches, such as files deep in the folders shown.
    pub(crate) fn look_at_git_again(&mut self, cx: &mut Context<Self>) {
        if !self.asleep && !self.loading {
            self.refresh_git(cx);
            self.find_inner_repositories(None, cx);
        }
    }

    fn refresh_git(&mut self, cx: &mut Context<Self>) {
        if let Some(repository) = self.repository().cloned() {
            repository.update(cx, |repository, cx| repository.look(cx));
        }
    }

    /// Files in the folder changed, `names` among them.
    pub(super) fn files_changed(&mut self, names: Vec<OsString>, cx: &mut Context<Self>) {
        if names.iter().any(|name| name == ".git") {
            self.find_repository(true, cx);
        } else {
            self.refresh_git(cx);
        }
        self.find_inner_repositories(Some(names.into_iter().collect()), cx);
    }

    /// Looks which folders shown (only those in `names`, if given) are
    /// repositories themselves.
    pub(super) fn find_inner_repositories(
        &mut self,
        names: Option<HashSet<OsString>>,
        cx: &mut Context<Self>,
    ) {
        let settings = &Config::get(cx).settings.git;
        let (wanted, network) = (settings.enabled && settings.marks, settings.network);
        let Some(dir) = self.location.local_dir().filter(|_| wanted && !self.flat) else {
            self.repositories.clear();
            return;
        };
        let dir = dir.to_owned();
        let folders: Vec<OsString> = self
            .model
            .entries()
            .iter()
            .filter(|row| row.entry.is_dir_like())
            .map(|row| &row.entry.name)
            .filter(|name| names.as_ref().is_none_or(|names| names.contains(*name)))
            .cloned()
            .collect();
        if folders.is_empty() {
            if names.is_none() {
                self.repositories.clear();
            }
            return;
        }
        let look = dir.clone();
        let found = crate::location::file_task(move || {
            if !network && on_network(&look) {
                return Vec::new();
            }
            folders
                .into_iter()
                .map(|name| (dc_git::is_repository(&look.join(&name)), name))
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let found = found.await;
            this.update(cx, |this, cx| {
                if this.location.local_dir() != Some(dir.as_path()) {
                    return;
                }
                if names.is_none() {
                    this.repositories.clear();
                }
                for (is, name) in found {
                    if is {
                        this.repositories.insert(name);
                    } else {
                        this.repositories.remove(&name);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn git_state(&self, name: &Path, cx: &gpui::App) -> State {
        let state = || {
            let git = self.git.as_ref()?;
            let path = git.prefix.as_ref()?.join(name);
            Some(git.repository.read(cx).status()?.state(&path))
        };
        state().unwrap_or_default()
    }

    /// The file under the cursor from the repository's root, and its state.
    pub(crate) fn git_file(&self, cx: &gpui::App) -> Option<(PathBuf, State)> {
        let name = Path::new(&self.model.cursor_row()?.entry.name);
        let path = self.git.as_ref()?.prefix.as_ref()?.join(name);
        Some((path, self.git_state(name, cx)))
    }

    /// The file under the cursor from the repository's root, or the folder
    /// shown.
    pub(crate) fn git_place(&self) -> Option<PathBuf> {
        let folder = self.git.as_ref()?.prefix.as_ref()?;
        Some(match self.model.cursor_row() {
            Some(row) => folder.join(&row.entry.name),
            None => folder.clone(),
        })
    }

    /// Selects the changed files, but no folders with some in them. `None`
    /// outside of a repository.
    pub(crate) fn mark_changed(&mut self, cx: &mut Context<Self>) -> Option<usize> {
        self.repository()?;
        let names: HashSet<OsString> = self
            .model
            .entries()
            .iter()
            .filter(|row| !row.entry.is_dir_like())
            .map(|row| &row.entry.name)
            .filter(|name| self.git_state(Path::new(name), cx).mark(false).is_some())
            .cloned()
            .collect();
        self.update_model(cx, |model| {
            model.select_where(true, |row| names.contains(&row.entry.name))
        });
        Some(names.len())
    }

    /// What git says about `rows` together.
    fn state_of(&self, rows: &[&crate::model::Row], cx: &gpui::App) -> State {
        let mut all = State::default();
        for row in rows {
            let state = self.git_state(Path::new(&row.entry.name), cx);
            // A repository inside this one.
            if !(state.untracked && self.repositories.contains(&row.entry.name)) {
                all.add(state);
            }
        }
        all
    }

    /// What git says about the selected files, or the one under the cursor.
    /// Asked for each frame: of a very large selection anything may be.
    pub(crate) fn selection_state(&self, cx: &gpui::App) -> State {
        const MOST: usize = 2000;
        let targets = self.model.targets();
        if targets.len() > MOST {
            return State {
                conflict: true,
                changed: true,
                staged: true,
                untracked: true,
                ignored: false,
            };
        }
        self.state_of(&targets, cx)
    }

    /// Git's commands that make sense for the selection.
    pub(crate) fn git_commands(&self, cx: &gpui::App) -> Vec<&'static str> {
        let Some(repository) = self.repository() else {
            return Vec::new();
        };
        if repository.read(cx).is_untrusted() {
            return vec!["cm_GitTrust"];
        }
        let targets = self.model.targets();
        let all = self.state_of(&targets, cx);
        let mut commands = actions(all);
        if let [row] = targets[..]
            && !row.entry.is_dir_like()
            // Which they work on.
            && self.model.cursor_row().is_some_and(|c| c.entry.name == row.entry.name)
        {
            if all.conflict {
                commands.insert(0, "cm_GitResolve");
            }
            commands.extend(comparisons(all));
            if !all.untracked && !all.ignored {
                commands.push("cm_GitHistory");
            }
        }
        if all.untracked && !all.changed && !all.staged && !all.conflict {
            commands.push("cm_GitIgnore");
        }
        let online = targets.len() == 1 && !all.untracked && !cfg!(windows);
        // Explorer's menu has no submenu for ours, and is long already.
        let all = if cfg!(windows) { 1 } else { usize::MAX };
        commands.extend(self.repository_commands(cx).into_iter().take(all));
        if online {
            commands.push("cm_GitCopyWebAddress");
        }
        commands
    }

    /// The menu items for the repository as a whole; none outside of one.
    pub(crate) fn repository_commands(&self, cx: &gpui::App) -> Vec<&'static str> {
        if !Config::get(cx).settings.git.enabled {
            return Vec::new();
        }
        if self.location.git().is_some() {
            return vec!["cm_GitCompareFolder", "cm_GitOpenVersion"];
        }
        let Some(repository) = self.repository() else {
            return Vec::new();
        };
        let repository = repository.read(cx);
        if repository.is_untrusted() {
            return vec!["cm_GitTrust"];
        }
        match repository.status().and_then(|status| status.activity) {
            Some(dc_git::Activity::Merge) => vec!["cm_GitCommit", "cm_GitAbort"],
            Some(
                dc_git::Activity::Rebase | dc_git::Activity::CherryPick | dc_git::Activity::Revert,
            ) => {
                vec!["cm_GitCommit", "cm_GitContinue", "cm_GitAbort"]
            }
            _ => vec![
                "cm_GitCommit",
                "cm_GitPull",
                "cm_GitPush",
                "cm_GitSwitch",
                "cm_GitStashSave",
                "cm_GitStashList",
                "cm_GitShowChanged",
                "cm_GitCompareFolder",
                "cm_GitOpenVersion",
            ],
        }
    }

    /// The folder, from the repository's root.
    pub(crate) fn git_prefix(&self) -> Option<&Path> {
        self.git.as_ref()?.prefix.as_deref()
    }

    /// The selected files, or the one under the cursor, from the
    /// repository's root.
    pub(crate) fn git_targets(&self) -> Vec<PathBuf> {
        let Some(prefix) = self.git.as_ref().and_then(|git| git.prefix.as_ref()) else {
            return Vec::new();
        };
        let targets = self.model.targets().into_iter();
        targets.map(|row| prefix.join(&row.entry.name)).collect()
    }

    /// The sign on the icon of row `index`.
    pub(super) fn sign(&self, index: usize, cx: &gpui::App) -> Option<Sign> {
        if !Config::get(cx).settings.git.marks {
            return None;
        }
        let Some(RowRef::Entry(row)) = self.model.row(index) else {
            return None;
        };
        let state = self.git_state(Path::new(&row.entry.name), cx);
        let mark = state.mark(row.entry.is_dir_like()).map(Sign::Status);
        mark.or_else(|| {
            self.repositories
                .contains(&row.entry.name)
                .then_some(Sign::Repository)
        })
    }

    /// Whether there is something to say in a State column. Not asked of
    /// [`Self::repository`]: the column would flicker from folder to folder.
    pub(super) fn has_git_status(&self, cx: &gpui::App) -> bool {
        let git = self.git.as_ref();
        git.is_some_and(|git| git.repository.read(cx).status().is_some())
    }

    fn word(&self, row: &Row, cx: &gpui::App) -> Word {
        let name = &row.entry.name;
        let state = self.git_state(Path::new(name), cx);
        Word::of(
            state,
            row.entry.is_dir_like(),
            self.repositories.contains(name),
        )
    }

    pub(super) fn state_text(&self, row: &Row, cx: &gpui::App) -> &'static str {
        self.word(row, cx).text()
    }

    /// Keeps the order right when the panel is sorted by State and there is
    /// a new status, or new files.
    pub(super) fn sort_by_state(&mut self, cx: &gpui::App) {
        if self.model.sort().place(SortColumn::State).is_none() {
            return;
        }
        let Some(git) = &self.git else {
            return self.model.set_states(std::iter::repeat(0));
        };
        let status = git.repository.read(cx).status().cloned();
        // On the way to another folder: the old rows may as well stay.
        if git.prefix.is_none() {
            return;
        }
        let same = |(old, prefix, revision, inner): &Sorted| {
            old.as_ref().map(Arc::as_ptr) == status.as_ref().map(Arc::as_ptr)
                && *prefix == git.prefix
                && *revision == self.model.revision()
                && *inner == self.repositories.len()
        };
        if git.sorted.as_ref().is_some_and(same) {
            return;
        }
        let ranks: Vec<u8> = {
            let rows = self.model.entries().iter();
            rows.map(|row| self.word(row, cx) as u8).collect()
        };
        self.model.set_states(ranks);
        let (revision, inner) = (self.model.revision(), self.repositories.len());
        if let Some(git) = &mut self.git {
            git.sorted = Some((status, git.prefix.clone(), revision, inner));
        }
    }

    /// Whether git leaves out the file in row `index`, which is then drawn
    /// paler.
    pub(super) fn is_ignored(&self, index: usize, cx: &gpui::App) -> bool {
        let Some(RowRef::Entry(row)) = self.model.row(index) else {
            return false;
        };
        Config::get(cx).settings.git.dim_ignored
            && self.git_state(Path::new(&row.entry.name), cx).ignored
    }
}

/// What the State column says, in the order it is sorted by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Word {
    Conflict,
    Changed,
    Mixed,
    Staged,
    Untracked,
    Repository,
    Unchanged,
    Ignored,
}

impl Word {
    /// `repository`: the row is a folder with a repository of its own.
    fn of(state: State, folder: bool, repository: bool) -> Self {
        match state.mark(folder) {
            Some(Mark::Conflict) => Self::Conflict,
            Some(Mark::Changed) => Self::Changed,
            Some(Mark::Mixed) => Self::Mixed,
            Some(Mark::Staged) => Self::Staged,
            Some(Mark::Untracked) => Self::Untracked,
            None if state.ignored => Self::Ignored,
            None if repository => Self::Repository,
            None => Self::Unchanged,
        }
    }

    fn text(self) -> &'static str {
        match self {
            Self::Conflict => tr("conflict"),
            Self::Changed => tr("changed"),
            Self::Mixed => tr("staged + changed"),
            Self::Staged => tr("staged"),
            Self::Untracked => tr("untracked"),
            Self::Repository => tr("repository"),
            // The user's choice, as with the icons.
            Self::Unchanged => "",
            Self::Ignored => tr("ignored"),
        }
    }
}

/// What can be done with files in `state`.
pub(crate) fn actions(state: State) -> Vec<&'static str> {
    let mut commands = Vec::new();
    if state.conflict || state.changed || state.untracked {
        commands.push("cm_GitStage");
    }
    if state.staged {
        commands.push("cm_GitUnstage");
    }
    if state.changed || state.untracked {
        commands.push("cm_GitDiscard");
    }
    commands
}

/// The comparisons that show something for a file in `state`.
pub(crate) fn comparisons(state: State) -> Vec<&'static str> {
    let mut commands = Vec::new();
    if state.conflict || state.changed || state.staged {
        commands.push("cm_GitDiffHead");
    }
    // Without anything staged it is the same as the one before.
    if state.changed && state.staged {
        commands.push("cm_GitDiffIndex");
    }
    if state.staged {
        commands.push("cm_GitDiffStaged");
    }
    commands
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_for_states() {
        let of = |text: &[u8], name: &str, folder| {
            Word::of(Status::parse(text).state(Path::new(name)), folder, false)
        };
        let both = b"1 MM N... 1 1 1 a b d/f";
        assert_eq!(of(both, "d/f", false).text(), "staged + changed");
        assert_eq!(of(both, "d", true).text(), "changed");
        assert_eq!(of(both, "other", false).text(), "");
        assert_eq!(of(b"! out/", "out", true).text(), "ignored");
        assert_eq!(of(b"? new/", "new/x", false).text(), "untracked");
        let inner = Word::of(State::default(), true, true);
        assert_eq!(inner.text(), "repository");
        // What needs attention first, then files as they were.
        assert!(Word::Conflict < Word::Changed && Word::Untracked < Word::Unchanged);
    }

    #[test]
    fn only_comparisons_that_show_something() {
        let state = |changed, staged| State {
            changed,
            staged,
            ..State::default()
        };
        assert!(comparisons(State::default()).is_empty());
        assert_eq!(comparisons(state(true, false)), ["cm_GitDiffHead"]);
        assert_eq!(
            comparisons(state(false, true)),
            ["cm_GitDiffHead", "cm_GitDiffStaged"]
        );
        assert_eq!(comparisons(state(true, true)).len(), 3);
        assert!(actions(State::default()).is_empty());
        assert_eq!(actions(state(false, true)), ["cm_GitUnstage"]);
        assert_eq!(actions(state(true, true)).len(), 3);
    }
}
