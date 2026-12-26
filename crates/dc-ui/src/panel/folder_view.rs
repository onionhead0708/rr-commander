// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A panel and the sorting and view remembered per folder (ADR-000100).
//!
//! What the user chooses in a folder is remembered: a click on a column
//! header, `cm_SortBy*`, `cm_ColumnsView`/`cm_BriefView`/`cm_ThumbnailsView`,
//! a column set. Entering a folder shows what is remembered for it, or what
//! it inherits. Nothing is remembered in a flat view, and loading tabs,
//! hotlist sorts and favorite tabs only show, never remember.

use dc_config::{FolderKey, FolderView};
use gpui::{App, Context};

use super::{FilePanel, PanelEvent};
use crate::{
    config::Config,
    folder_views::{FolderStore, sort_of},
    i18n::{tr, trf},
    model::Sort,
};

impl FilePanel {
    /// The key of the folder shown; none in a flat view, and where a file
    /// system plugin proposes its own columns.
    fn folder_key(&self) -> Option<FolderKey> {
        if self.flat || self.has_proposal() {
            return None;
        }
        self.location.folder_key()
    }

    /// The panel goes to a new place: what is remembered for it is shown,
    /// but for a sort a command asked for.
    pub(super) fn show_remembered_view(&mut self, cx: &mut Context<Self>) {
        let one_off = self.one_off_sort.take();
        if std::mem::take(&mut self.apply_view) {
            self.apply_folder_view(cx);
        }
        if let Some(sort) = one_off {
            self.model.set_sort(sort);
        }
    }

    /// The first listing of a panel nobody restored shows the folder as
    /// remembered.
    pub fn show_remembered_at_start(&mut self) {
        self.apply_view = true;
    }

    /// Shows what the current folder has of its own or inherits.
    fn apply_folder_view(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.folder_key() else {
            return;
        };
        let Some(resolved) = FolderStore::resolve(&key, cx) else {
            return;
        };
        let view = resolved.view;
        self.model.set_sort(sort_of(&view));
        if self.column_set != view.column_set {
            self.set_column_set(view.column_set.clone(), cx);
        }
        self.set_view(view.view, cx);
    }

    /// The user changed sort, view or column set: remembered for the folder
    /// unless that is what it shows anyway.
    pub(super) fn remember_folder_view(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.folder_key() else {
            return;
        };
        if !FolderStore::enabled(cx) {
            return;
        }
        let sort = self.model.sort();
        // The first set is the one an empty name stands for.
        let first = Config::get(cx).layouts.get("").name.clone();
        let column_set = if self.shown_column_set(cx) == first {
            String::new()
        } else {
            self.column_set.clone()
        };
        let view = FolderView {
            view: self.view,
            sort: sort.key(),
            descending: sort.descending,
            column_set,
        };
        FolderStore::remember(&key, view, cx);
        cx.notify();
    }

    /// The user chose another column set.
    pub fn choose_column_set(&mut self, name: String, cx: &mut Context<Self>) {
        self.set_column_set(name, cx);
        self.remember_folder_view(cx);
    }

    /// The user chose another view mode.
    pub fn choose_view(&mut self, view: dc_config::PanelView, cx: &mut Context<Self>) {
        self.set_view(view, cx);
        self.remember_folder_view(cx);
    }

    /// The user chose another sort (`cm_ReverseOrder`).
    pub fn choose_sort(&mut self, sort: Sort, cx: &mut Context<Self>) {
        self.update_model(cx, |model| model.set_sort(sort));
        self.remember_folder_view(cx);
    }

    /// Goes to `location`; `sort` (a hotlist entry's) is shown there
    /// whatever is remembered for it, and is not remembered.
    pub fn navigate_sorted(
        &mut self,
        location: crate::location::Location,
        sort: Option<Sort>,
        cx: &mut Context<Self>,
    ) {
        if let Some(sort) = sort {
            self.update_model(cx, |model| model.set_sort(sort));
            self.one_off_sort = Some(sort);
        }
        self.navigate(location, None, cx);
    }

    /// Whether the folder has a view of its own to reset.
    pub fn has_folder_view(&self, cx: &App) -> bool {
        self.folder_key()
            .is_some_and(|key| FolderStore::has_own(&key, cx))
    }

    /// `cm_ResetFolderView`: the folder shows what it inherits again; with
    /// `tree` the folders below it too.
    pub fn reset_folder_view(&mut self, tree: bool, cx: &mut Context<Self>) {
        let Some(key) = self.folder_key() else {
            cx.emit(PanelEvent::Message(
                tr("No view of its own to reset here").into(),
            ));
            return;
        };
        let count = FolderStore::forget(&key, tree, cx);
        self.apply_folder_view(cx);
        let message = match (tree, count) {
            (_, 0) => tr("Nothing was remembered for this folder").to_owned(),
            (false, _) => tr("View of this folder reset").to_owned(),
            (true, 1) => tr("View of 1 folder reset").to_owned(),
            (true, n) => trf!("View of {n} folders reset", n),
        };
        cx.emit(PanelEvent::Message(message));
        cx.notify();
    }
}
