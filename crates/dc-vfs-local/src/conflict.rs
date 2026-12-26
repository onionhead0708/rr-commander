// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What to do when a file is in the way (upstream `FileExists` and
//! `RenameTarget` of `TFileSystemOperationHelper`,
//! `doublecmd/src/filesources/filesystem/ufilesystemutil.pas`). Shared by
//! local copy/move and by extracting from archives.

use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use dc_core::{
    ask::{Choice, FileFacts, Question},
    entry::FileEntry,
    names::next_copy_name,
    operation::{OpContext, OpError},
    options::{DuplicateRename, FileExists},
};

/// What to do with an existing target file or link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// Leave it; skip the source.
    Skip,
    /// Replace it.
    Overwrite,
    /// The target path was changed (or the existing target moved away):
    /// check again.
    Renamed,
    /// Add the source to the target, or with `resume` only what the target
    /// lacks. Only with [`FileConflicts::append`].
    Add { resume: bool },
}

/// The tree the targets are in, so the rules also serve remote targets.
pub trait TargetTree {
    /// Whether anything (even a dangling link) is at `path`.
    fn exists(&self, path: &Path) -> bool;
    /// Renames `from`, which exists, to the free name `to`.
    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()>;
    /// `path` as questions show it.
    fn show(&self, path: &Path) -> PathBuf {
        path.to_owned()
    }
}

/// The local file system.
pub struct LocalTree;

impl TargetTree for LocalTree {
    fn exists(&self, path: &Path) -> bool {
        exists(path)
    }

    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }
}

/// The file-exists rule of one operation; answers like "Overwrite all"
/// change it for the rest of the operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileConflicts {
    /// The current rule.
    pub file_exists: FileExists,
    /// How "copy" names are made for the auto-rename choices.
    pub duplicate_rename: DuplicateRename,
    /// Whether the user may add the next source to its target. The caller
    /// has made sure that both are files.
    pub append: bool,
}

impl FileConflicts {
    /// `FileExists`: `target` (described by `metadata`) is in the way of
    /// `source` (at `source_path`, for the question): apply the option, or
    /// ask. On [`Resolution::Renamed`] `target` holds the new name, or the
    /// old target was moved away; check again.
    pub fn resolve(
        &mut self,
        ctx: &mut OpContext,
        source_path: &Path,
        source: &FileEntry,
        target: &mut PathBuf,
        metadata: &fs::Metadata,
    ) -> Result<Resolution, OpError> {
        let facts = (metadata.len(), metadata.modified().ok());
        self.resolve_in(&mut LocalTree, ctx, source_path, source, target, facts)
    }

    /// [`Self::resolve`] for a target in `tree`, whose size and
    /// modification time are `target_facts`.
    pub fn resolve_in(
        &mut self,
        tree: &mut dyn TargetTree,
        ctx: &mut OpContext,
        source_path: &Path,
        source: &FileEntry,
        target: &mut PathBuf,
        target_facts: (u64, Option<SystemTime>),
    ) -> Result<Resolution, OpError> {
        let (target_size, target_modified) = target_facts;
        let older = || match (source.modified, target_modified) {
            (Some(s), Some(t)) if s > t => Resolution::Overwrite,
            _ => Resolution::Skip,
        };
        let smaller = || {
            if source.size > target_size {
                Resolution::Overwrite
            } else {
                Resolution::Skip
            }
        };
        let larger = || {
            if source.size < target_size {
                Resolution::Overwrite
            } else {
                Resolution::Skip
            }
        };
        let duplicate_rename = self.duplicate_rename;
        let auto_rename_source = |tree: &dyn TargetTree, target: &mut PathBuf| {
            *target = next_copy_name(target, source.is_dir_like(), duplicate_rename, |path| {
                tree.exists(path)
            });
            Resolution::Renamed
        };
        match self.file_exists {
            FileExists::Skip => return Ok(Resolution::Skip),
            FileExists::Overwrite => return Ok(Resolution::Overwrite),
            FileExists::OverwriteOlder => return Ok(older()),
            FileExists::OverwriteSmaller => return Ok(smaller()),
            FileExists::OverwriteLarger => return Ok(larger()),
            FileExists::AutoRenameSource => {
                return Ok(auto_rename_source(tree, target));
            }
            FileExists::AutoRenameTarget => {
                return self.rename_target(tree, ctx, source.is_dir_like(), target);
            }
            FileExists::Ask => {}
        }
        loop {
            let mut question = Question::file_exists(
                facts(source_path, source.size, source.modified),
                facts(&tree.show(target), target_size, target_modified),
            );
            if self.append {
                question = question.with_append(target_size < source.size);
            }
            let answer = ctx.ask(question);
            ctx.check()?;
            return Ok(match answer.choice {
                Choice::Overwrite => Resolution::Overwrite,
                Choice::OverwriteAll => {
                    self.file_exists = FileExists::Overwrite;
                    Resolution::Overwrite
                }
                Choice::SkipAll => {
                    self.file_exists = FileExists::Skip;
                    Resolution::Skip
                }
                Choice::OverwriteOlder => {
                    self.file_exists = FileExists::OverwriteOlder;
                    older()
                }
                Choice::OverwriteSmaller => {
                    self.file_exists = FileExists::OverwriteSmaller;
                    smaller()
                }
                Choice::OverwriteLarger => {
                    self.file_exists = FileExists::OverwriteLarger;
                    larger()
                }
                Choice::AutoRenameSource => {
                    self.file_exists = FileExists::AutoRenameSource;
                    auto_rename_source(tree, target)
                }
                Choice::AutoRenameTarget => {
                    self.file_exists = FileExists::AutoRenameTarget;
                    return self.rename_target(tree, ctx, source.is_dir_like(), target);
                }
                Choice::RenameSource => {
                    // A plain name in the same directory; anything else asks again.
                    match answer.new_name.as_deref() {
                        Some(name)
                            if !name.is_empty()
                                && Path::new(name).file_name() == Some(OsStr::new(name)) =>
                        {
                            target.set_file_name(name);
                            Resolution::Renamed
                        }
                        _ => continue,
                    }
                }
                Choice::Append if self.append => Resolution::Add { resume: false },
                Choice::Resume if self.append && target_size < source.size => {
                    Resolution::Add { resume: true }
                }
                Choice::Cancel => return Err(OpError::Aborted),
                _ => Resolution::Skip,
            });
        }
    }

    /// `RenameTarget`: move the existing target to a "copy" name.
    fn rename_target(
        &mut self,
        tree: &mut dyn TargetTree,
        ctx: &mut OpContext,
        is_dir_like: bool,
        target: &Path,
    ) -> Result<Resolution, OpError> {
        loop {
            let new_name = next_copy_name(target, is_dir_like, self.duplicate_rename, |path| {
                tree.exists(path)
            });
            match tree.rename(target, &new_name) {
                Ok(()) => return Ok(Resolution::Renamed),
                Err(err) => {
                    let mut skip_all = false;
                    let retry = ask_error(ctx, &mut skip_all, target, "rename", &err)?;
                    if skip_all {
                        self.file_exists = FileExists::Skip;
                    }
                    if !retry {
                        return Ok(Resolution::Skip);
                    }
                }
            }
        }
    }
}

/// Asks about an I/O error: `Ok(true)` retry, `Ok(false)` skip, `Err` abort.
/// After "Skip all" (`skip_all` set) it skips without asking.
pub fn ask_error(
    ctx: &mut OpContext,
    skip_all: &mut bool,
    path: &Path,
    action: &'static str,
    error: &io::Error,
) -> Result<bool, OpError> {
    tracing::debug!(path = %path.display(), action, "{error}");
    ctx.failed(action, path, error);
    if *skip_all {
        return Ok(false);
    }
    let answer = ctx.ask(Question::error(path.to_owned(), action, error));
    ctx.check()?;
    match answer.choice {
        Choice::Retry => Ok(true),
        Choice::SkipAll => {
            *skip_all = true;
            Ok(false)
        }
        Choice::Abort => Err(OpError::Aborted),
        _ => Ok(false),
    }
}

/// Whether anything (even a dangling link) is at `path`.
pub fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn facts(path: &Path, size: u64, modified: Option<std::time::SystemTime>) -> FileFacts {
    FileFacts {
        path: path.to_owned(),
        size,
        modified,
    }
}
