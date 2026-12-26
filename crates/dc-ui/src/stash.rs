// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The stash: local files and folders gathered from anywhere, shown in a
//! panel as one list (upstream `TStashFilesBackend`,
//! `doublecmd/src/filesources/stash/`). It only remembers where they are;
//! like upstream's it is empty again after a restart. ADR-000140.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use gpui::{App, Context, Global, Window};

use crate::{i18n::tr, location::Location, workspace::Workspace};

/// The full paths, in order.
#[derive(Default)]
pub(crate) struct Stash(BTreeSet<PathBuf>);

impl Global for Stash {}

/// The folder that the panel is in while it shows the stash.
pub(crate) fn root() -> Location {
    Location::Local(PathBuf::from("/"))
}

impl Stash {
    /// The paths below [`root`], as a flat view names its entries.
    fn listed(&self) -> Vec<PathBuf> {
        let below = |path: &PathBuf| path.strip_prefix("/").unwrap_or(path).to_owned();
        self.0.iter().map(below).collect()
    }

    fn add(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        self.0.extend(paths);
    }

    fn remove(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        for path in paths {
            self.0.remove(&path);
        }
    }
}

/// The full paths of the active panel's selection, or its cursor's entry.
fn chosen(workspace: &Workspace, cx: &App) -> Option<Vec<PathBuf>> {
    let panel = workspace.active_panel().read(cx);
    let Location::Local(dir) = panel.location() else {
        return None;
    };
    let full = |name: &std::ffi::OsStr| dir.join(Path::new(name));
    let targets = panel.model().targets();
    Some(targets.iter().map(|row| full(&row.entry.name)).collect())
}

impl Workspace {
    /// `cm_AddToStash` (`doublecmd/src/umaincommands.pas:5738`).
    pub(crate) fn add_to_stash(&mut self, cx: &mut Context<Self>) {
        if self.active_panel().read(cx).shows_stash() {
            return;
        }
        match chosen(self, cx) {
            Some(paths) => self.stash_paths(paths, cx),
            None => self.show_message(tr("Only local files can go into the stash").into(), cx),
        }
    }

    pub(crate) fn stash_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        cx.default_global::<Stash>().add(paths);
        self.stash_changed(cx);
    }

    /// `cm_RemoveFromStash`: the files stay where they are.
    pub(crate) fn remove_from_stash(&mut self, cx: &mut Context<Self>) {
        if self.active_panel().read(cx).shows_stash()
            && let Some(paths) = chosen(self, cx)
        {
            cx.default_global::<Stash>().remove(paths);
            self.stash_changed(cx);
        }
    }

    /// `cm_EmptyStash`: the files stay where they are.
    pub(crate) fn empty_stash(&mut self, cx: &mut Context<Self>) {
        cx.default_global::<Stash>().0.clear();
        self.stash_changed(cx);
    }

    /// `cm_OpenStash` (upstream has it only in the menu).
    pub(crate) fn open_stash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let listed = cx.default_global::<Stash>().listed();
        self.update_active(cx, |panel, cx| panel.show_stash(listed, cx));
        self.focus_active(window, cx);
    }

    fn stash_changed(&mut self, cx: &mut Context<Self>) {
        let listed = cx.default_global::<Stash>().listed();
        for panel in self.all_panels() {
            if panel.read(cx).shows_stash() {
                panel.update(cx, |panel, cx| panel.show_stash(listed.clone(), cx));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_there_once() {
        let mut stash = Stash::default();
        let paths = |all: &[&str]| all.iter().map(PathBuf::from).collect::<Vec<_>>();
        stash.add(paths(&["/b/x", "/a/x"]));
        stash.add(paths(&["/b/x"]));
        assert_eq!(stash.listed(), paths(&["a/x", "b/x"]));
        stash.remove(paths(&["/a/x", "/nope"]));
        assert_eq!(stash.listed(), paths(&["b/x"]));
    }
}
