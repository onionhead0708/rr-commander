// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What goes into an archive: walks the local files and settles conflicts
//! with what is there (upstream `GetFileList` and `FileExists`,
//! `doublecmd/src/filesources/wcxarchive/uwcxarchivecopyinoperation.pas`).
//! Shared by our own formats and the plugin host.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};

use dc_core::{
    ask::{Choice, FileFacts, Question},
    entry::{EntryKind, FileEntry},
    operation::{OpContext, OpError, Progress},
    options::FileExists,
};
use dc_vfs_local::stat_entry;

use crate::{
    index::{Index, join},
    write::PackOptions,
};

/// What a new entry is made from.
#[derive(Clone, Debug)]
pub enum Source {
    /// A directory.
    Dir,
    /// The contents of this file.
    File(PathBuf),
    /// A link with this text.
    Symlink(PathBuf),
}

/// A new entry.
#[derive(Clone, Debug)]
pub struct NewItem {
    /// Its path in the archive.
    pub path: String,
    /// The local item's properties when it was looked at.
    pub entry: FileEntry,
    /// What it is made from.
    pub source: Source,
    /// The local item it is made from.
    pub local: PathBuf,
    /// Its path below the directory it is packed into, with the names as
    /// they are on disk.
    pub below: PathBuf,
    /// The directory the selected item it belongs to is in.
    pub base: PathBuf,
}

impl NewItem {
    /// Whether it is a directory.
    pub fn is_dir(&self) -> bool {
        matches!(self.source, Source::Dir)
    }

    /// Whether the local item is still as it was when it was looked at.
    /// What changed while it was packed is not safe in the archive.
    pub fn is_unchanged(&self) -> bool {
        stat_entry(&self.local).is_ok_and(|now| {
            now.kind == self.entry.kind
                && now.size == self.entry.size
                && now.modified == self.entry.modified
        })
    }
}

/// What to add to an archive.
#[derive(Debug, Default)]
pub struct PackPlan {
    /// The new entries, directories before their contents.
    pub add: Vec<NewItem>,
    /// Entries of the archive that new ones replace.
    pub replaced: HashSet<String>,
    /// Local directories added to or merged into the archive, parents
    /// first (one in the way of a file is not).
    pub dirs: Vec<PathBuf>,
    /// Whether nothing was skipped.
    pub complete: bool,
}

fn io_at(path: &Path) -> impl Fn(io::Error) -> OpError + '_ {
    |source| OpError::Io {
        path: path.to_owned(),
        source,
    }
}

/// Whether both paths lead to the same file.
pub fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Everything below the sources, before conflicts are settled.
struct Walk<'a> {
    ctx: &'a OpContext,
    archive: &'a Path,
    base: &'a Path,
    items: Vec<NewItem>,
    complete: bool,
}

impl Walk<'_> {
    /// The new entries for `path` (archive path `rel`) and below.
    fn add(&mut self, path: &Path, rel: String, below: PathBuf) -> Result<(), OpError> {
        self.ctx.check()?;
        let entry = stat_entry(path).map_err(io_at(path))?;
        // Never pack the archive into itself.
        if same_file(path, self.archive) {
            self.complete = false;
            return Ok(());
        }
        let source = match &entry.kind {
            EntryKind::Dir => Source::Dir,
            EntryKind::Symlink { target, .. } => Source::Symlink(target.clone()),
            EntryKind::File => Source::File(path.to_owned()),
            EntryKind::Special => {
                tracing::debug!(path = %path.display(), "special file not packed");
                self.complete = false;
                return Ok(());
            }
        };
        let is_dir = matches!(source, Source::Dir);
        self.items.push(NewItem {
            path: rel.clone(),
            entry,
            source,
            local: path.to_owned(),
            below: below.clone(),
            base: self.base.to_owned(),
        });
        if is_dir {
            let mut names: Vec<_> = fs::read_dir(path)
                .map_err(io_at(path))?
                .filter_map(|e| e.ok().map(|e| e.file_name()))
                .collect();
            names.sort();
            for name in names {
                let rel = format!("{rel}/{}", name.to_string_lossy());
                self.add(&path.join(&name), rel, below.join(&name))?;
            }
        }
        Ok(())
    }
}

/// `FileExists` against an entry of the archive: overwrite (`true`) or skip
/// (`false`). An answer for all changes `rule`.
fn resolve(
    ctx: &mut OpContext,
    rule: &mut FileExists,
    archive: &Path,
    new: &NewItem,
    old: &FileEntry,
) -> Result<bool, OpError> {
    let decide = |rule| match rule {
        FileExists::Overwrite => Some(true),
        FileExists::Skip => Some(false),
        FileExists::OverwriteOlder => Some(match (new.entry.modified, old.modified) {
            (Some(n), Some(o)) => n > o,
            _ => false,
        }),
        FileExists::OverwriteSmaller => Some(new.entry.size > old.size),
        FileExists::OverwriteLarger => Some(new.entry.size < old.size),
        // Renaming makes no sense inside the archive: ask instead.
        _ => None,
    };
    if let Some(overwrite) = decide(*rule) {
        return Ok(overwrite);
    }
    let source = match &new.source {
        Source::File(p) => p.clone(),
        _ => PathBuf::from(&new.path),
    };
    use Choice::*;
    let question = Question {
        choices: vec![
            Overwrite,
            Skip,
            OverwriteAll,
            SkipAll,
            OverwriteOlder,
            Cancel,
            OverwriteSmaller,
            OverwriteLarger,
        ],
        ..Question::file_exists(
            FileFacts {
                path: source,
                size: new.entry.size,
                modified: new.entry.modified,
            },
            FileFacts {
                path: archive.join(&new.path),
                size: old.size,
                modified: old.modified,
            },
        )
    };
    let answer = ctx.ask(question);
    ctx.check()?;
    *rule = match answer.choice {
        Overwrite => return Ok(true),
        OverwriteAll => FileExists::Overwrite,
        SkipAll => FileExists::Skip,
        OverwriteOlder => FileExists::OverwriteOlder,
        OverwriteSmaller => FileExists::OverwriteSmaller,
        OverwriteLarger => FileExists::OverwriteLarger,
        Cancel => return Err(OpError::Aborted),
        _ => return Ok(false),
    };
    Ok(decide(*rule).unwrap_or(false))
}

/// The items as a tree in a temporary directory in `dir`, at their paths
/// [`NewItem::below`]: hard links, or copies where those cannot be made. For
/// programs that take the names in the archive from the disk.
pub fn stage(items: &[NewItem], dir: &Path) -> io::Result<crate::multiarc::WorkDir> {
    let root = crate::multiarc::extract::work_dir(dir)?;
    for item in items {
        let path = root.path().join(&item.below);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        match &item.source {
            Source::Dir => fs::create_dir_all(&path)?,
            Source::File(local) => {
                if fs::hard_link(local, &path).is_err() {
                    fs::copy(local, &path)?;
                    if let Some(time) = item.entry.modified {
                        let _ = dc_vfs_local::set_modified(&path, time);
                    }
                }
            }
            #[cfg(unix)]
            Source::Symlink(text) => std::os::unix::fs::symlink(text, &path)?,
            #[cfg(not(unix))]
            Source::Symlink(_) => {
                fs::copy(&item.local, &path)?;
            }
        }
    }
    // Last, as writing into directories changes them.
    let dirs = items.iter().filter(|item| item.is_dir());
    crate::place::set_dir_times(
        dirs.map(|item| (root.path().join(&item.below), item.entry.modified))
            .collect(),
    );
    Ok(root)
}

impl PackPlan {
    /// Packing `sources` (absolute local paths) into directory `dest` of
    /// `archive`, which contains `index`. Asks about existing entries.
    pub fn new(
        ctx: &mut OpContext,
        archive: &Path,
        index: &Index,
        dest: &str,
        sources: &[PathBuf],
        options: PackOptions,
    ) -> Result<Self, OpError> {
        if options.rename.is_some() && sources.len() != 1 {
            return Err(OpError::Invalid("a new name needs exactly one item".into()));
        }
        let mut items = Vec::new();
        let mut plan = Self {
            complete: true,
            ..Self::default()
        };
        for source in sources {
            let mut walk = Walk {
                ctx,
                archive,
                base: source.parent().unwrap_or(Path::new("")),
                items: Vec::new(),
                complete: true,
            };
            let name = match &options.rename {
                Some(name) => OsStr::new(name),
                None => source.file_name().unwrap_or_default(),
            };
            walk.add(source, join(dest, &name.to_string_lossy()), name.into())?;
            plan.complete &= walk.complete;
            items.append(&mut walk.items);
        }
        let mut rule = options.file_exists;
        let mut dropped: Vec<String> = Vec::new();
        let mut add: Vec<Option<NewItem>> = Vec::new();
        // Sources from different directories, or names that are not
        // Unicode, can have the same path in the archive.
        let mut added: HashMap<String, usize> = HashMap::new();
        for item in items {
            if dropped
                .iter()
                .any(|d| item.path.starts_with(d.as_str()) && item.path[d.len()..].starts_with('/'))
            {
                continue;
            }
            let earlier = added.get(&item.path).copied();
            let old = match earlier {
                Some(i) => add[i].as_ref().map(|item| &item.entry),
                None => index.get(&item.path).map(|old| &old.entry),
            };
            let Some(old) = old else {
                if item.is_dir() {
                    plan.dirs.push(item.local.clone());
                }
                added.insert(item.path.clone(), add.len());
                add.push(Some(item));
                continue;
            };
            match (item.is_dir(), old.kind == EntryKind::Dir) {
                // Merge into the existing directory.
                (true, true) => plan.dirs.push(item.local.clone()),
                (false, false) => {
                    let overwrite = resolve(ctx, &mut rule, archive, &item, old)?;
                    // Either way one of two new ones is left out.
                    plan.complete &= overwrite && earlier.is_none();
                    if overwrite {
                        match earlier {
                            Some(i) => add[i] = None,
                            None => {
                                plan.replaced.insert(item.path.clone());
                            }
                        }
                        added.insert(item.path.clone(), add.len());
                        add.push(Some(item));
                    }
                }
                (is_dir, _) => {
                    tracing::debug!(path = item.path, "file and directory of the same name");
                    plan.complete = false;
                    if is_dir {
                        dropped.push(item.path);
                    }
                }
            }
        }
        plan.add = add.into_iter().flatten().collect();
        Ok(plan)
    }

    /// The counters before packing into `archive`.
    pub fn progress(&self, archive: &Path) -> Progress {
        let files = || {
            self.add
                .iter()
                .filter(|i| matches!(i.source, Source::File(_)))
        };
        Progress {
            total_files: files().count() as u64,
            total_bytes: files().map(|i| i.entry.size).sum(),
            current_to: archive.to_owned(),
            ..Progress::default()
        }
    }
}
