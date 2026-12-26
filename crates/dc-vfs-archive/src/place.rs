// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Where extracted entries go: the checks and questions before something is
//! written, shared by [`crate::ExtractOperation`] and the plugin host.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use dc_core::{
    ask::{Choice, Question},
    entry::FileEntry,
    operation::{OpContext, OpError},
};
use dc_vfs_local::conflict::{FileConflicts, Resolution};

use crate::{
    extract::{ExtractOptions, Rename},
    index::relative,
};

/// The destination directory of an extraction, with the answers given so
/// far.
pub struct Destination {
    dir: PathBuf,
    conflicts: FileConflicts,
    rename: Option<Rename>,
    skip_errors: bool,
    /// Whether nothing was skipped and nothing failed yet.
    pub complete: bool,
}

/// A directory on the way from `dir` to `dir/rel` that is a link: an archive
/// must not write through a link it created itself.
pub fn link_on_the_way(dir: &Path, rel: &str) -> Option<PathBuf> {
    let mut path = dir.to_path_buf();
    let (parents, _) = rel.rsplit_once('/')?;
    for part in parents.split('/') {
        path.push(part);
        if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
            return Some(path);
        }
    }
    None
}

/// Where the entry `path` goes when its ancestor `root` (or itself) is
/// written at `dest`, for file promises. An error if that is behind a link
/// the archive made.
pub fn entry_target(dest: &Path, root: &str, path: &str) -> io::Result<PathBuf> {
    if path == root {
        return Ok(dest.to_owned());
    }
    let rel = relative(root, path);
    let is_link = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
    if is_link(dest) || link_on_the_way(dest, rel).is_some() {
        return Err(io::Error::other(format!(
            "{path}: the path goes through a symbolic link"
        )));
    }
    Ok(dest.join(rel))
}

impl Destination {
    /// Extracting into `dir`.
    pub fn new(dir: &Path, options: ExtractOptions) -> Self {
        Self {
            dir: dir.to_owned(),
            conflicts: FileConflicts {
                file_exists: options.file_exists,
                duplicate_rename: options.duplicate_rename,
                append: false,
            },
            rename: options.rename,
            skip_errors: false,
            complete: true,
        }
    }

    /// Asks about an error that cannot be retried (the archive stream moved
    /// on): `Ok` skips, `Err` aborts.
    pub fn ask(
        &mut self,
        ctx: &mut OpContext,
        path: &Path,
        action: &'static str,
        err: &io::Error,
    ) -> Result<(), OpError> {
        tracing::debug!(path = %path.display(), action, "{err}");
        ctx.failed(action, path, err);
        self.complete = false;
        if self.skip_errors {
            return Ok(());
        }
        let question = Question {
            choices: vec![Choice::Skip, Choice::SkipAll, Choice::Abort],
            default: Choice::Skip,
            on_close: Choice::Abort,
            ..Question::error(path.to_owned(), action, err)
        };
        let answer = ctx.ask(question);
        ctx.check()?;
        match answer.choice {
            Choice::Skip => Ok(()),
            Choice::SkipAll => {
                self.skip_errors = true;
                Ok(())
            }
            _ => Err(OpError::Aborted),
        }
    }

    /// The path of `rel`, unless it is behind a link
    /// ([`link_on_the_way`]); `None` skips it.
    fn target(&mut self, ctx: &mut OpContext, rel: &str) -> Result<Option<PathBuf>, OpError> {
        let renamed = self.rename.as_ref().and_then(|rename| rename.apply(rel));
        let rel = renamed.as_deref().unwrap_or(rel);
        if let Some(link) = link_on_the_way(&self.dir, rel) {
            let err = io::Error::other("the path goes through a symbolic link");
            self.ask(ctx, &link, "extract", &err)?;
            return Ok(None);
        }
        Ok(Some(self.dir.join(rel)))
    }

    /// Creates the directory `rel` and its parents; an existing directory is
    /// merged into, as upstream.
    pub fn make_dir(&mut self, ctx: &mut OpContext, rel: &str) -> Result<Option<PathBuf>, OpError> {
        let Some(target) = self.target(ctx, rel)? else {
            return Ok(None);
        };
        if let Err(err) = fs::create_dir_all(&target) {
            self.ask(ctx, &target, "create directory", &err)?;
            return Ok(None);
        }
        Ok(Some(target))
    }

    /// Makes room for `entry` (at `source`, for questions) at `rel`: creates
    /// the parents and applies the file-exists rules, as a local copy. There
    /// is nothing at the returned path; `None` skips the entry.
    pub fn make_room(
        &mut self,
        ctx: &mut OpContext,
        source: &Path,
        entry: &FileEntry,
        rel: &str,
    ) -> Result<Option<PathBuf>, OpError> {
        let Some(mut target) = self.target(ctx, rel)? else {
            return Ok(None);
        };
        if let Some(parent) = target.parent()
            && let Err(err) = fs::create_dir_all(parent)
        {
            self.ask(ctx, parent, "create directory", &err)?;
            return Ok(None);
        }
        while let Ok(metadata) = fs::symlink_metadata(&target) {
            if metadata.is_dir() {
                let err = io::Error::other("a directory with this name is in the way");
                self.ask(ctx, &target, "extract", &err)?;
                return Ok(None);
            }
            match self
                .conflicts
                .resolve(ctx, source, entry, &mut target, &metadata)?
            {
                Resolution::Skip | Resolution::Add { .. } => {
                    self.complete = false;
                    return Ok(None);
                }
                Resolution::Renamed => continue,
                Resolution::Overwrite => {
                    // Remove, never write through: the target may be a link.
                    if let Err(err) = fs::remove_file(&target) {
                        self.ask(ctx, &target, "delete", &err)?;
                        return Ok(None);
                    }
                    break;
                }
            }
        }
        Ok(Some(target))
    }
}

/// Times and permission bits from the archive; failures only logged, as
/// archives often carry modes that make no sense here. `target` must be a
/// file, not a link.
pub fn set_properties(entry: &FileEntry, target: &Path) {
    // The time first: a read-only mode would stop the file being opened.
    if let Some(modified) = entry.modified
        && let Err(err) = dc_vfs_local::set_modified(target, modified)
    {
        tracing::debug!(path = %target.display(), "set time: {err}");
    }
    #[cfg(unix)]
    if let Some(mode) = entry.mode {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = mode & 0o7777;
        if mode != 0
            && let Err(err) = fs::set_permissions(target, fs::Permissions::from_mode(mode))
        {
            tracing::debug!(path = %target.display(), "set mode: {err}");
        }
    }
}

/// Removes a temporary directory that another program worked in. That may
/// take a moment to end, and write until then or (on Windows) keep the
/// directory from being removed.
pub fn remove_work_dir(path: &Path) {
    for _ in 0..50 {
        match fs::remove_dir_all(path) {
            Ok(()) => return,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return,
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    }
    tracing::warn!(path = %path.display(), "temporary directory not removed");
}

/// Sets the times of extracted directories, deepest first; to be done last,
/// as writing into them changes them.
pub fn set_dir_times(mut dirs: Vec<(PathBuf, Option<SystemTime>)>) {
    dirs.sort_by_key(|(path, _)| std::cmp::Reverse(path.components().count()));
    for (path, modified) in dirs {
        if let Some(modified) = modified {
            let _ = dc_vfs_local::set_modified(&path, modified);
        }
    }
}
