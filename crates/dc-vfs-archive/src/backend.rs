// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What reads or changes an archive: one of our own [`Format`]s, or a WCX
//! plugin (`dc_plugins::WcxBackend`). The operations that change archives
//! or move files across them work with any combination (ADR-000069).

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use dc_core::{
    entry::EntryKind,
    operation::{OpContext, OpError, Operation as _},
};

use crate::{
    extract::{ExtractOperation, ExtractOptions},
    format::Format,
    index::{Index, normalize, parent},
    write::{PackOptions, delete_own, pack_own, refuse_read_only},
};

/// Which entries to extract where, as in
/// [`crate::ExtractOperation::new`].
#[derive(Clone, Debug)]
pub struct Extraction<'a> {
    /// The archive file.
    pub archive: &'a Path,
    /// The directory in it the items are relative to.
    pub base: &'a str,
    /// Paths in the archive; none means everything below `base`.
    pub items: &'a [String],
    /// The local directory they go to.
    pub dest: &'a Path,
    /// What to do about existing files.
    pub options: ExtractOptions,
}

/// What an extraction did.
#[derive(Debug, Default)]
pub struct Extracted {
    /// Whether nothing was skipped and nothing failed.
    pub complete: bool,
    /// The selected entries that are not directories, by archive path.
    pub selected: HashSet<String>,
    /// Those that were written completely, with where they went.
    pub written: HashMap<String, PathBuf>,
}

/// Which local files to pack where, as in [`crate::PackOperation::new`].
#[derive(Clone, Debug)]
pub struct Packing<'a> {
    /// The archive file; created if it does not exist.
    pub archive: &'a Path,
    /// The directory in it, as the index spells it; `""` is the root.
    pub dest: &'a str,
    /// Absolute local paths.
    pub sources: &'a [PathBuf],
    /// What to do about existing entries.
    pub options: PackOptions,
}

/// What packing did.
#[derive(Debug, Default)]
pub struct Packed {
    /// Whether everything is in the archive.
    pub complete: bool,
    /// The local files and links that are safe in the archive: skipped
    /// ones, those changed meanwhile, and those a plugin's listing does not
    /// confirm are missing. A move deletes these.
    pub files: Vec<PathBuf>,
    /// Whether some were packed but are not in `files`: a move that leaves
    /// them is not complete.
    pub unsure: bool,
    /// The local directories added to or merged into the archive, parents
    /// first.
    pub dirs: Vec<PathBuf>,
}

impl Packed {
    /// Tells the log what went into `archive`.
    pub(crate) fn log(&self, ctx: &OpContext, archive: &Path) {
        for file in &self.files {
            ctx.done(dc_core::journal::Action::Pack, file, Some(archive));
        }
    }
}

/// Which entries to delete.
#[derive(Clone, Copy, Debug)]
pub enum Removal<'a> {
    /// These, directories with everything in them.
    Tree(&'a [String]),
    /// Files that were copied somewhere else, and directories that are only
    /// to go if nothing but these files is in them.
    Copied(&'a [String]),
}

impl Removal<'_> {
    /// The entries of `index` to delete: if a directory is among them, so is
    /// everything in it. And whether that is all that was asked for.
    pub fn resolve(&self, index: &Index) -> (HashSet<String>, bool) {
        let normalized = |paths: &[String]| -> Vec<String> {
            paths.iter().filter_map(|p| normalize(p)).collect()
        };
        match self {
            Self::Tree(paths) => {
                let paths = normalized(paths);
                let all = paths.iter().all(|p| index.get(p).is_some());
                (index.expand(&paths), all)
            }
            Self::Copied(paths) => {
                let listed: HashSet<String> = normalized(paths).into_iter().collect();
                let is_dir = |path: &str| index.is_dir(path);
                // Directories with something in them that stays.
                let mut kept: HashSet<&str> = HashSet::new();
                for item in index.items() {
                    if item.entry.kind != EntryKind::Dir && !listed.contains(&item.path) {
                        let mut dir = parent(&item.path);
                        while !dir.is_empty() && kept.insert(dir) {
                            dir = parent(dir);
                        }
                    }
                }
                let dirs: Vec<String> = listed
                    .iter()
                    .filter(|p| is_dir(p) && !kept.contains(p.as_str()))
                    .cloned()
                    .collect();
                let mut gone = index.expand(&dirs);
                gone.extend(
                    listed
                        .iter()
                        .filter(|p| !is_dir(p) && index.get(p).is_some())
                        .cloned(),
                );
                let all = listed.is_subset(&gone);
                (gone, all)
            }
        }
    }
}

/// A way to change an archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Add entries, creating the archive if needed.
    Pack,
    /// Remove entries.
    Delete,
}

/// Reads and changes archives. Everything blocks; a cancel ends it with
/// [`OpError::Aborted`]. An archive is either changed completely or left as
/// it was.
pub trait ArchiveBackend: Send + Sync {
    /// An error if `archive` cannot be changed like this whatever the files
    /// are. To find out before anything is copied; [`Self::pack`] and
    /// [`Self::delete`] check it themselves.
    fn check(&self, ctx: &mut OpContext, archive: &Path, change: Change) -> Result<(), OpError>;

    /// Copies entries out.
    fn extract(
        &self,
        ctx: &mut OpContext,
        extraction: Extraction<'_>,
    ) -> Result<Extracted, OpError>;

    /// Copies local files in.
    fn pack(&self, ctx: &mut OpContext, packing: Packing<'_>) -> Result<Packed, OpError>;

    /// Deletes entries; whether all of them are gone.
    fn delete(
        &self,
        ctx: &mut OpContext,
        archive: &Path,
        removal: Removal<'_>,
    ) -> Result<bool, OpError>;
}

impl ArchiveBackend for Format {
    fn check(&self, _: &mut OpContext, _: &Path, _: Change) -> Result<(), OpError> {
        refuse_read_only(*self)
    }

    fn extract(&self, ctx: &mut OpContext, what: Extraction<'_>) -> Result<Extracted, OpError> {
        let mut operation = ExtractOperation::new(
            what.archive.to_owned(),
            *self,
            what.base,
            what.items.to_vec(),
            what.dest.to_owned(),
            what.options,
        );
        let complete = operation.run(ctx)?.complete;
        Ok(Extracted {
            complete,
            selected: operation.selected_files().clone(),
            written: operation.extracted().clone(),
        })
    }

    fn pack(&self, ctx: &mut OpContext, packing: Packing<'_>) -> Result<Packed, OpError> {
        pack_own(ctx, *self, packing)
    }

    fn delete(
        &self,
        ctx: &mut OpContext,
        archive: &Path,
        removal: Removal<'_>,
    ) -> Result<bool, OpError> {
        delete_own(ctx, *self, archive, removal)
    }
}

/// An archive with what reads it and what changes it. They need not be the
/// same: we read 7z, but only a plugin writes it.
#[derive(Clone)]
pub struct ArchiveAccess {
    /// The archive file.
    pub archive: PathBuf,
    /// Copies entries out.
    pub reader: Arc<dyn ArchiveBackend>,
    /// Packs and deletes.
    pub writer: Arc<dyn ArchiveBackend>,
}

impl ArchiveAccess {
    /// `archive`, read by `reader` and changed by `writer`.
    pub fn new(
        archive: PathBuf,
        reader: Arc<dyn ArchiveBackend>,
        writer: Arc<dyn ArchiveBackend>,
    ) -> Self {
        Self {
            archive,
            reader,
            writer,
        }
    }
}

/// Read and changed by our own code.
impl From<(PathBuf, Format)> for ArchiveAccess {
    fn from((archive, format): (PathBuf, Format)) -> Self {
        Self::new(archive, Arc::new(format), Arc::new(format))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{Item, dir_entry};
    use dc_core::entry::FileEntry;

    fn index(paths: &[&str]) -> Index {
        Index::from_items(paths.iter().map(|path| Item {
            path: path.trim_end_matches('/').to_owned(),
            entry: FileEntry {
                kind: if path.ends_with('/') {
                    EntryKind::Dir
                } else {
                    EntryKind::File
                },
                ..dir_entry(path)
            },
            hard_link: None,
        }))
    }

    fn resolve(removal: Removal<'_>, index: &Index) -> (Vec<String>, bool) {
        let (gone, all) = removal.resolve(index);
        let mut gone: Vec<_> = gone.into_iter().collect();
        gone.sort();
        (gone, all)
    }

    #[test]
    fn directories_go_with_their_contents() {
        let index = index(&["d/a", "d/e/", "f", "other"]);
        let paths = ["/d".to_owned(), "f".to_owned()];
        let (gone, all) = resolve(Removal::Tree(&paths), &index);
        assert_eq!(gone, ["d", "d/a", "d/e", "f"]);
        assert!(all);
        let paths = ["nope".to_owned()];
        assert_eq!(resolve(Removal::Tree(&paths), &index), (vec![], false));
    }

    #[test]
    fn what_was_not_copied_stays_with_its_directories() {
        // "d/new" came after the entries were copied out.
        let index = index(&["d/a", "d/new", "d/e/", "x/b", "x/e/", "f"]);
        let paths = ["d", "d/a", "x", "x/b", "f"].map(str::to_owned);
        let (gone, all) = resolve(Removal::Copied(&paths), &index);
        assert_eq!(gone, ["d/a", "f", "x", "x/b", "x/e"]);
        assert!(!all);
        let (gone, all) = resolve(Removal::Copied(&paths[2..]), &index);
        assert_eq!(gone, ["f", "x", "x/b", "x/e"]);
        assert!(all);
    }
}
