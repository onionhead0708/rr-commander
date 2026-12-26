// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The copy of an archive that a plugin may change (ADR-000069): in a
//! private directory next to the archive, so that it can replace the
//! archive by renaming.

use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read as _},
    path::{Path, PathBuf},
};

use dc_core::operation::{OpContext, OpError};
use dc_vfs_archive::{
    place::remove_work_dir,
    replace::{Stamp, ensure_unchanged, replace, sync_parent},
};

/// Copied between two looks at whether the operation was cancelled.
const CHUNK: u64 = 16 << 20;

/// A directory only we can use. It is removed when this is dropped; the
/// plugin must not write into it any more by then.
pub struct PrivateDir {
    pub path: PathBuf,
}

impl PrivateDir {
    /// Makes one in `parent`.
    pub fn new(parent: &Path) -> io::Result<Self> {
        let mut dir = tempfile::Builder::new();
        dir.prefix(".dblcmdr-");
        // Otherwise it gets the permissions of any directory.
        #[cfg(unix)]
        dir.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
        let path = dir.tempdir_in(parent)?.keep();
        Ok(Self { path })
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        remove_work_dir(&self.path);
    }
}

/// A private directory for the changed archive. The helper must have ended
/// when this is dropped.
pub struct Staging {
    dir: PrivateDir,
    /// The archive, not a link.
    target: PathBuf,
    /// As it was when its contents were listed; `None` for a new one.
    stamp: Option<Stamp>,
    /// Where the plugin works.
    pub copy: PathBuf,
}

fn at(path: &Path) -> impl Fn(io::Error) -> OpError + '_ {
    |source| OpError::Io {
        path: path.to_owned(),
        source,
    }
}

impl Staging {
    /// Makes the directory for `target`, with a copy if there is an archive.
    /// The plugin sees it as `name`.
    pub fn new(
        ctx: &OpContext,
        target: &Path,
        name: &OsStr,
        stamp: Option<Stamp>,
    ) -> Result<Self, OpError> {
        let target = std::path::absolute(target).map_err(at(target))?;
        let parent = target.parent().unwrap_or(&target);
        let dir = PrivateDir::new(parent).map_err(at(parent))?;
        let staging = Self {
            copy: dir.path.join(name),
            dir,
            target,
            stamp,
        };
        if staging.stamp.is_some() {
            staging.copy_archive(ctx)?;
        }
        Ok(staging)
    }

    /// Where the file system can, the copy shares the archive's blocks:
    /// `io::copy` between files uses `copy_file_range`.
    fn copy_archive(&self, ctx: &OpContext) -> Result<(), OpError> {
        let from = File::open(&self.target).map_err(at(&self.target))?;
        let mut to = File::create_new(&self.copy).map_err(at(&self.copy))?;
        loop {
            ctx.check()?;
            let n = io::copy(&mut (&from).take(CHUNK), &mut to).map_err(at(&self.target))?;
            if n == 0 {
                break;
            }
        }
        // Not half an old and half a new archive.
        ensure_unchanged(&self.target, &self.stamp).map_err(at(&self.target))
    }

    /// Whether there is an archive in the directory now.
    pub fn has_archive(&self) -> bool {
        fs::symlink_metadata(&self.copy).is_ok_and(|m| m.is_file())
    }

    /// Removes whatever else the plugin left, so that checking the archive
    /// shows whether it is complete without it (more volumes, for one).
    pub fn remove_others(&self) {
        let Ok(entries) = fs::read_dir(&self.dir.path) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path == self.copy {
                continue;
            }
            tracing::debug!(path = %path.display(), "left by the plugin");
            let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
            let removed = if is_dir {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            if let Err(err) = removed {
                tracing::warn!(path = %path.display(), "remove: {err}");
            }
        }
    }

    /// Puts the copy in the place of the archive.
    pub fn commit(self) -> io::Result<()> {
        // Windows only writes a file to disk that is open for writing.
        File::options()
            .read(true)
            .write(cfg!(windows))
            .open(&self.copy)?
            .sync_all()?;
        replace(&self.copy, &self.target, &self.stamp)
    }

    /// Removes the archive: the plugin removed the empty copy.
    pub fn commit_removal(self) -> io::Result<()> {
        ensure_unchanged(&self.target, &self.stamp)?;
        fs::remove_file(&self.target)?;
        sync_parent(&self.target);
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn private_means_private() {
        let parent = tempfile::tempdir().unwrap();
        let dir = PrivateDir::new(parent.path()).unwrap();
        let mode = fs::metadata(&dir.path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        fs::write(dir.path.join("a"), "").unwrap();
        drop(dir);
        assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 0);
    }
}
