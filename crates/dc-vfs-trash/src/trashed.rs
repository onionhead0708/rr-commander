// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What is in the trash: listing, restoring and purging (upstream
//! `doublecmd/src/filesources/recyclebin/` on Windows, `trash:///` through
//! `gio` on Linux). Not available on macOS, which has no API for it.

use dc_core::journal::Action;
use std::{
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use dc_core::{
    ask::{Choice, Question},
    entry::{EntryKind, FileEntry},
    operation::{OpContext, OpError, OpOutcome, Operation, Progress},
    source::{Capabilities, FileSource, Listing, SourceError},
};
pub use trash::TrashItem;
use trash::{TrashItemSize, os_limited};

use crate::message;

/// One item in the trash.
#[derive(Clone, Debug)]
pub struct TrashedItem {
    /// The trash's own record (its id is what restore and purge use).
    pub item: TrashItem,
    /// Name, kind, size and deletion time (as `modified`) for a panel.
    pub entry: FileEntry,
}

impl TrashedItem {
    /// Where it was before it was trashed.
    pub fn original_path(&self) -> PathBuf {
        self.item.original_path()
    }

    /// When it was trashed.
    pub fn deleted(&self) -> Option<SystemTime> {
        deleted_at(&self.item)
    }
}

fn deleted_at(item: &TrashItem) -> Option<SystemTime> {
    u64::try_from(item.time_deleted)
        .ok()
        .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
}

fn trash_error(path: &Path, err: &trash::Error) -> SourceError {
    SourceError::Io {
        path: path.to_owned(),
        source: io::Error::other(message(err)),
    }
}

/// Everything in the trash, newest first. Blocking: may read many
/// `.trashinfo` files.
pub fn list() -> Result<Vec<TrashedItem>, SourceError> {
    let items = os_limited::list().map_err(|err| trash_error(Path::new("trash:"), &err))?;
    let mut out: Vec<_> = items
        .into_iter()
        .map(|item| {
            let size = os_limited::metadata(&item).ok().map(|m| m.size);
            let (kind, size) = match size {
                Some(TrashItemSize::Entries(_)) => (EntryKind::Dir, 0),
                Some(TrashItemSize::Bytes(bytes)) => (EntryKind::File, bytes),
                None => (EntryKind::File, 0),
            };
            let deleted = deleted_at(&item);
            TrashedItem {
                entry: FileEntry {
                    name: item.name.clone(),
                    kind,
                    size,
                    modified: deleted,
                    accessed: None,
                    created: None,
                    mode: None,
                    uid: None,
                    gid: None,
                    attributes: None,
                },
                item,
            }
        })
        .collect();
    out.sort_by_key(|t| std::cmp::Reverse(t.item.time_deleted));
    Ok(out)
}

/// Puts trashed items back where they were. An item whose original place
/// is taken is asked about (Retry after moving the other away, Skip,
/// Skip all, Abort); nothing is overwritten.
pub struct RestoreOperation {
    items: Vec<TrashItem>,
}

impl RestoreOperation {
    /// Restores `items` (from [`list`]).
    pub fn new(items: Vec<TrashItem>) -> Self {
        Self { items }
    }
}

impl Operation for RestoreOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        each_item(ctx, &self.items, "restore", |item| {
            os_limited::restore_all([item.clone()])
        })
    }
}

/// Deletes trashed items for good ("empty trash" is all of [`list`]).
pub struct PurgeOperation {
    items: Vec<TrashItem>,
}

impl PurgeOperation {
    /// Purges `items` (from [`list`]).
    pub fn new(items: Vec<TrashItem>) -> Self {
        Self { items }
    }
}

impl Operation for PurgeOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        each_item(ctx, &self.items, "delete", |item| {
            os_limited::purge_all([item.clone()])
        })
    }
}

/// Runs `f` on each item with progress and the usual error question.
fn each_item(
    ctx: &mut OpContext,
    items: &[TrashItem],
    action: &'static str,
    f: impl Fn(&TrashItem) -> Result<(), trash::Error>,
) -> Result<OpOutcome, OpError> {
    let mut progress = Progress {
        total_files: items.len() as u64,
        ..Progress::default()
    };
    let mut skip_errors = false;
    let mut complete = true;
    for item in items {
        ctx.check()?;
        progress.current_from = item.original_path();
        ctx.progress(&progress);
        // Of this item; a retry must not hide that another one failed.
        let mut done = true;
        while let Err(err) = f(item) {
            let path = match &err {
                trash::Error::RestoreCollision { path, .. } => path.clone(),
                _ => item.original_path(),
            };
            tracing::debug!(path = %path.display(), "{action}: {err:?}");
            ctx.failed(action, &path, &message(&err));
            done = false;
            if skip_errors {
                break;
            }
            let err = io::Error::other(message(&err));
            let answer = ctx.ask(Question::error(path, action, &err));
            ctx.check()?;
            match answer.choice {
                Choice::Retry => done = true,
                Choice::Skip => break,
                Choice::SkipAll => {
                    skip_errors = true;
                    break;
                }
                _ => return Err(OpError::Aborted),
            }
        }
        complete &= done;
        if done {
            let what = match action {
                "restore" => Action::Restore,
                _ => Action::Delete,
            };
            ctx.done(what, &item.original_path(), None);
        }
        progress.done_files += 1;
        ctx.progress(&progress);
    }
    ctx.progress_now(&progress);
    Ok(OpOutcome { complete })
}

/// The trash as a flat, read-only directory for a panel: listing `/` gives
/// one entry per trashed item. Names may repeat (the same name trashed
/// twice); operations go through [`list`]'s ids, not paths.
#[derive(Clone, Copy, Debug, Default)]
pub struct TrashFileSource;

impl FileSource for TrashFileSource {
    fn capabilities(&self) -> Capabilities {
        Capabilities::LIST
    }

    fn list(&self, dir: &Path, batch_size: usize) -> Result<Listing, SourceError> {
        if dir != Path::new("/") && dir != Path::new("") {
            return Err(SourceError::Unsupported);
        }
        let entries: Vec<_> = list()?.into_iter().map(|t| t.entry).collect();
        let batches: Vec<_> = entries
            .chunks(batch_size.max(1))
            .map(|chunk| Ok(chunk.to_vec()))
            .collect();
        Ok(Box::new(batches.into_iter()))
    }

    fn real_path(&self, _: &Path) -> Option<PathBuf> {
        None
    }
}
