// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Putting a newly written archive in the place of the old one, shared by
//! our own formats and the plugin host (ADR-000069).

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Tells whether a file was changed by someone else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    size: u64,
    modified: Option<SystemTime>,
    /// Device and inode.
    #[cfg(unix)]
    file: (u64, u64),
}

impl Stamp {
    /// That of an open or listed file.
    pub fn from_metadata(metadata: &fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        Self {
            size: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            file: (metadata.dev(), metadata.ino()),
        }
    }

    /// That of the file at `path`; `None` if there is none.
    pub fn of(path: &Path) -> io::Result<Option<Self>> {
        match fs::metadata(path) {
            Ok(metadata) => Ok(Some(Self::from_metadata(&metadata))),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }
}

/// An error if the file at `path` is not the one `before` was taken of any
/// more.
pub fn ensure_unchanged(path: &Path, before: &Option<Stamp>) -> io::Result<()> {
    if Stamp::of(path)? == *before {
        Ok(())
    } else {
        Err(io::Error::other(
            "the archive was changed by another program in the meantime",
        ))
    }
}

/// The file `archive` stands for: the end of a chain of links, which need
/// not exist yet. Renaming over the link itself would replace the link.
pub fn resolve_link(archive: &Path) -> io::Result<PathBuf> {
    let mut path = archive.to_owned();
    // As many as Linux follows.
    for _ in 0..40 {
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let target = fs::read_link(&path)?;
                path = path.parent().unwrap_or(Path::new("")).join(target);
            }
            _ => return Ok(path),
        }
    }
    Err(io::Error::other("too many levels of symbolic links"))
}

/// Renames the finished `new` over `archive` (not a link: see
/// [`resolve_link`]), with the permissions of the old one. Does nothing but
/// return an error if the archive is not as it was at `before`.
pub fn replace(new: &Path, archive: &Path, before: &Option<Stamp>) -> io::Result<()> {
    ensure_unchanged(archive, before)?;
    if let Ok(metadata) = fs::metadata(archive)
        && let Err(err) = fs::set_permissions(new, metadata.permissions())
    {
        tracing::warn!(archive = %archive.display(), "keep permissions: {err}");
    }
    fs::rename(new, archive)?;
    sync_parent(archive);
    Ok(())
}

/// Writes the directory of `path` to disk after a rename in it. Failures do
/// not matter: the file itself is safe.
pub fn sync_parent(path: &Path) {
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        if let Err(err) = fs::File::open(dir).and_then(|dir| dir.sync_all()) {
            tracing::debug!(path = %dir.display(), "sync directory: {err}");
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}
