// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Counting files, directories and bytes under a set of entries (upstream
//! `TFileSourceCalcStatisticsOperation`,
//! `doublecmd/src/filesources/filesystem/ufilesystemcalcstatisticsoperation.pas`):
//! `cm_CalculateSpace`, folder sizes on Space and `cm_CountDirContent`.
//!
//! Differences from upstream: symbolic links are counted but never followed
//! (upstream's folder-size worker does the same, `ufileviewworker.pas:1063`;
//! `cm_CalculateSpace` asks whether to follow each link instead), and
//! directories that cannot be read are counted in
//! [`Statistics::errors`] and skipped (upstream `SkipErrors`).

use std::path::Path;

use crate::{Aborted, Control, EntryKind, FileEntry, FileSource};

/// What [`calc_statistics`] found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Statistics {
    /// Files that are not directories or links (sockets, FIFOs and devices
    /// count as files, as upstream).
    pub files: u64,
    /// Directories, the given ones included.
    pub dirs: u64,
    /// Symbolic links (not followed).
    pub links: u64,
    /// Bytes in [`Self::files`].
    pub size: u64,
    /// Directories or entries that could not be read.
    pub errors: u64,
}

/// Number of entries asked for per listing batch.
const BATCH: usize = 512;

/// Counts `entries` of `dir` in `source` and everything below the
/// directories among them. Blocking; checks `control` between entries and
/// returns `Err(Aborted)` once it is cancelled.
pub fn calc_statistics(
    source: &dyn FileSource,
    dir: &Path,
    entries: &[FileEntry],
    control: &Control,
) -> Result<Statistics, Aborted> {
    let mut stats = Statistics::default();
    let mut pending = Vec::new();
    for entry in entries {
        count(entry, dir, &mut stats, &mut pending);
    }
    while let Some(path) = pending.pop() {
        control.check()?;
        let listing = match source.list_with(&path, BATCH, control) {
            Ok(listing) => listing,
            Err(err) => {
                tracing::debug!("statistics: {err}");
                stats.errors += 1;
                continue;
            }
        };
        for batch in listing {
            control.check()?;
            match batch {
                Ok(batch) => {
                    for entry in &batch {
                        count(entry, &path, &mut stats, &mut pending);
                    }
                }
                Err(err) => {
                    tracing::debug!("statistics: {err}");
                    stats.errors += 1;
                }
            }
        }
    }
    Ok(stats)
}

fn count(
    entry: &FileEntry,
    dir: &Path,
    stats: &mut Statistics,
    pending: &mut Vec<std::path::PathBuf>,
) {
    match entry.kind {
        EntryKind::Symlink { .. } => stats.links += 1,
        EntryKind::Dir => {
            stats.dirs += 1;
            pending.push(dir.join(&entry.name));
        }
        _ => {
            stats.files += 1;
            stats.size += entry.size;
        }
    }
}
