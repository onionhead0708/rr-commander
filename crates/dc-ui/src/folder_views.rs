// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The remembered sorting and view of folders as the UI uses them: one
//! store for all panels, kept as a GPUI global, and written to
//! `folders.toml` off the UI thread (ADR-000100).

use std::{path::PathBuf, time::Duration};

use dc_config::{FolderKey, FolderView, FolderViewOptions, FolderViews, Resolved};
use gpui::{App, Context, Global, Task};

use crate::{config::Config, model::Sort};

/// How often changes are written.
const SAVE_EVERY: Duration = Duration::from_secs(5);

/// The remembered folders and the file they go to.
pub struct FolderStore {
    views: FolderViews,
    file: Option<PathBuf>,
}

impl Global for FolderStore {}

impl FolderStore {
    /// Reads `file`, if there is one; the store then belongs in the app's
    /// globals.
    pub fn load(file: Option<PathBuf>) -> Self {
        let views = file.as_deref().map(FolderViews::load).unwrap_or_default();
        Self { views, file }
    }

    /// The options, with the global.
    fn options(cx: &App) -> FolderViewOptions {
        Config::get(cx).settings.folder_views.clone()
    }

    /// Whether panels remember folders at all.
    pub fn enabled(cx: &App) -> bool {
        cx.has_global::<Self>() && Config::get(cx).settings.folder_views.remember
    }

    /// What `key` shows.
    pub fn resolve(key: &FolderKey, cx: &mut App) -> Option<Resolved> {
        if !Self::enabled(cx) {
            return None;
        }
        let options = Self::options(cx);
        Some(cx.global_mut::<Self>().views.resolve(key, &options))
    }

    /// The user chose `view` for `key`; whether it has an entry now.
    pub fn remember(key: &FolderKey, view: FolderView, cx: &mut App) -> bool {
        if !Self::enabled(cx) {
            return false;
        }
        let options = Self::options(cx);
        cx.global_mut::<Self>().views.remember(key, view, &options)
    }

    /// Whether `key` has an entry of its own.
    pub fn has_own(key: &FolderKey, cx: &App) -> bool {
        Self::enabled(cx) && cx.global::<Self>().views.has_own(key)
    }

    /// Drops the entry of `key`, and with `tree` those below it too; how
    /// many.
    pub fn forget(key: &FolderKey, tree: bool, cx: &mut App) -> usize {
        if !cx.has_global::<Self>() {
            return 0;
        }
        let views = &mut cx.global_mut::<Self>().views;
        if tree {
            views.forget_tree(key)
        } else {
            usize::from(views.forget(key))
        }
    }

    /// "Forget all" of the options page: how many folders were in the file.
    pub fn forget_all(cx: &mut App) -> usize {
        if cx.has_global::<Self>() {
            cx.global_mut::<Self>().views.forget_all()
        } else {
            0
        }
    }

    /// How many folders are kept in the file.
    pub fn count(cx: &App) -> usize {
        if cx.has_global::<Self>() {
            cx.global::<Self>().views.count()
        } else {
            0
        }
    }

    /// Writes what changed, on a thread of its own.
    fn write_changes(cx: &mut App) -> Option<impl Future<Output = ()> + use<>> {
        let max = Config::get(cx).settings.folder_views.max_folders;
        let store = cx.global_mut::<Self>();
        let file = store.file.clone()?;
        let changes = store.views.take_changes();
        if changes.is_empty() {
            return None;
        }
        Some(crate::location::file_task(move || {
            if let Err(err) = changes.write(&file, max) {
                tracing::warn!("remembered folders not saved: {err}");
            }
        }))
    }

    /// Writes the changes within a few seconds of each one, from now on.
    pub fn keep<T: 'static>(cx: &mut Context<T>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(SAVE_EVERY).await;
                if this.update(cx, |_, _| ()).is_err() {
                    break;
                }
                let write = cx.update(Self::write_changes);
                if let Some(write) = write {
                    write.await;
                }
            }
        })
    }

    /// At the end of the program: what is left to write.
    pub fn at_end(cx: &mut App) -> impl Future<Output = ()> + use<> {
        let write = if cx.has_global::<Self>() {
            Self::write_changes(cx)
        } else {
            None
        };
        async move {
            if let Some(write) = write {
                write.await;
            }
        }
    }
}

/// The key's view as the panel has it: sort and the rest.
pub(crate) fn sort_of(view: &FolderView) -> Sort {
    Sort::from_key(&view.sort, view.descending).unwrap_or(Sort {
        descending: view.descending,
        ..Sort::default()
    })
}
