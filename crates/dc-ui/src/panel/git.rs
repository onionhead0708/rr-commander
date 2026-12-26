// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What a panel shows of git (ADR-000160).

use std::{
    collections::HashSet,
    ffi::OsString,
    path::{Path, PathBuf},
};

use dc_git::State;
use gpui::{Context, Entity, Subscription};

use super::{FilePanel, RowRef};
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
    _observed: Subscription,
}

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

    /// Git's commands that make sense for the selection.
    pub(crate) fn git_commands(&self, cx: &gpui::App) -> Vec<&'static str> {
        let Some(repository) = self.repository() else {
            return Vec::new();
        };
        if repository.read(cx).is_untrusted() {
            return vec!["cm_GitTrust"];
        }
        let targets = self.model.targets();
        let mut all = State::default();
        for row in &targets {
            let name = Path::new(&row.entry.name);
            let state = self.git_state(name, cx);
            // A repository inside this one.
            if !(state.untracked && self.repositories.contains(&row.entry.name)) {
                all.add(state);
            }
        }
        let mut commands = actions(all);
        if let [row] = targets[..]
            && !row.entry.is_dir_like()
            // Which they work on.
            && self.model.cursor_row().is_some_and(|c| c.entry.name == row.entry.name)
        {
            commands.extend(comparisons(all));
        }
        commands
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

/// What can be done with files in `state`.
fn actions(state: State) -> Vec<&'static str> {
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
fn comparisons(state: State) -> Vec<&'static str> {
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
