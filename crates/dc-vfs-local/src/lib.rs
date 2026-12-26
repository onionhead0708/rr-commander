// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The local file system (upstream `TFileSystemFileSource`,
//! `doublecmd/src/filesources/filesystem/`).

pub mod checksum;
pub mod chmod;
pub mod conflict;
pub mod copy;
pub mod delete;
pub mod descript;
pub mod link;
#[cfg(unix)]
pub mod locate;
pub mod mkdir;
pub mod props;
pub mod rename;
pub mod same;
pub mod search;
pub mod split;
pub mod watch;
#[cfg(windows)]
pub(crate) mod windows;

use std::{
    fs::{self, Metadata, ReadDir},
    io,
    path::{Path, PathBuf},
};

use dc_core::{
    entry::{EntryKind, FileEntry},
    source::{Capabilities, FileSource, Listing, SourceError},
    watch::{Watch, WatchFilter, WatchSink},
};

pub use checksum::{
    Algorithm, CalculateChecksumsOperation, CreateChecksumsOperation, VerifyChecksumsOperation,
};
pub use chmod::ChangeModeOperation;
pub use copy::{CopyOperation, CopyOptions, Destination, Mode};
pub use delete::{DeleteOperation, DeleteOptions, is_read_only_or_hidden};
pub use link::{LinkKind, create_link, make_symlink};
pub use mkdir::CreateDirectoryOperation;
pub use split::{CombineOperation, SplitOperation};
pub use watch::LocalWatch;

/// The local file system.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalFileSource;

/// Builds a [`FileEntry`] for `path` from its `lstat` data; links are
/// resolved for [`EntryKind::Symlink::target_is_dir`].
pub fn entry_from_metadata(path: &Path, metadata: &Metadata) -> FileEntry {
    let file_type = metadata.file_type();
    let kind = if file_type.is_symlink() {
        EntryKind::Symlink {
            target: fs::read_link(path).unwrap_or_default(),
            target_is_dir: fs::metadata(path).ok().map(|m| m.is_dir()),
        }
    } else if file_type.is_dir() {
        EntryKind::Dir
    } else if file_type.is_file() {
        EntryKind::File
    } else {
        EntryKind::Special
    };
    FileEntry {
        name: path.file_name().map(Into::into).unwrap_or_default(),
        kind,
        size: if file_type.is_dir() {
            0
        } else {
            metadata.len()
        },
        modified: metadata.modified().ok(),
        accessed: metadata.accessed().ok(),
        created: metadata.created().ok(),
        mode: mode(metadata),
        uid: owner(metadata).map(|(uid, _)| uid),
        gid: owner(metadata).map(|(_, gid)| gid),
        attributes: attributes(metadata),
    }
}

#[cfg(unix)]
fn mode(metadata: &Metadata) -> Option<u32> {
    use std::os::unix::fs::MetadataExt as _;
    Some(metadata.mode())
}

#[cfg(not(unix))]
fn mode(_: &Metadata) -> Option<u32> {
    None
}

#[cfg(unix)]
fn owner(metadata: &Metadata) -> Option<(u32, u32)> {
    use std::os::unix::fs::MetadataExt as _;
    Some((metadata.uid(), metadata.gid()))
}

#[cfg(not(unix))]
fn owner(_: &Metadata) -> Option<(u32, u32)> {
    None
}

#[cfg(windows)]
fn attributes(metadata: &Metadata) -> Option<u32> {
    use std::os::windows::fs::MetadataExt as _;
    Some(metadata.file_attributes())
}

#[cfg(not(windows))]
fn attributes(_: &Metadata) -> Option<u32> {
    None
}

/// Deletes the file or link `path`. On Windows also a read-only one, and links
/// to folders, which count as folders there.
pub fn remove_file(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    return windows::remove(path);
    #[cfg(not(windows))]
    fs::remove_file(path)
}

/// Deletes the empty folder `path`, on Windows also a read-only one.
pub fn remove_dir(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    return windows::remove(path);
    #[cfg(not(windows))]
    fs::remove_dir(path)
}

/// Sets the times of what `path` leads to, a file or a folder, also of one
/// that is read-only. (On Windows a file opened for reading cannot do that,
/// and a folder cannot be opened the usual way.)
pub fn set_file_times(path: &Path, times: fs::FileTimes) -> io::Result<()> {
    #[cfg(windows)]
    return windows::set_times(path, times, None);
    #[cfg(not(windows))]
    fs::set_times(path, times)
}

/// [`set_file_times`] with only the time of the last change.
pub fn set_modified(path: &Path, time: std::time::SystemTime) -> io::Result<()> {
    set_file_times(path, fs::FileTimes::new().set_modified(time))
}

/// Whether `path` is on a network drive of Windows, which has no Recycle Bin.
#[cfg(windows)]
pub fn is_network(path: &Path) -> bool {
    windows::is_network(path)
}

/// `lstat` of `path` as a [`FileEntry`].
pub fn stat_entry(path: &Path) -> io::Result<FileEntry> {
    Ok(entry_from_metadata(path, &fs::symlink_metadata(path)?))
}

struct Batches {
    dir: PathBuf,
    read_dir: ReadDir,
    batch_size: usize,
}

impl Iterator for Batches {
    type Item = Result<Vec<FileEntry>, SourceError>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut batch = Vec::with_capacity(self.batch_size);
        for item in self.read_dir.by_ref() {
            let entry = item.and_then(|item| {
                let path = item.path();
                // `DirEntry::metadata` is an lstat on Unix.
                item.metadata().map(|m| entry_from_metadata(&path, &m))
            });
            match entry {
                Ok(entry) => {
                    batch.push(entry);
                    if batch.len() >= self.batch_size {
                        return Some(Ok(batch));
                    }
                }
                // Report the error now; the batch so far is not lost, it is
                // returned by the next call.
                Err(source) if batch.is_empty() => {
                    return Some(Err(SourceError::Io {
                        path: self.dir.clone(),
                        source,
                    }));
                }
                Err(err) => {
                    tracing::warn!(dir = %self.dir.display(), "listing: {err}");
                }
            }
        }
        (!batch.is_empty()).then_some(Ok(batch))
    }
}

impl FileSource for LocalFileSource {
    fn capabilities(&self) -> Capabilities {
        Capabilities::LIST
            | Capabilities::COPY
            | Capabilities::MOVE
            | Capabilities::DELETE
            | Capabilities::CREATE_DIRECTORY
            | Capabilities::REAL_PATHS
            | Capabilities::WATCH
    }

    fn list(&self, dir: &Path, batch_size: usize) -> Result<Listing, SourceError> {
        let read_dir = fs::read_dir(dir).map_err(|source| SourceError::Io {
            path: dir.to_owned(),
            source,
        })?;
        Ok(Box::new(Batches {
            dir: dir.to_owned(),
            read_dir,
            batch_size: batch_size.max(1),
        }))
    }

    fn real_path(&self, path: &Path) -> Option<PathBuf> {
        Some(path.to_owned())
    }

    fn watch(
        &self,
        dir: &Path,
        filter: WatchFilter,
        sink: WatchSink,
    ) -> Result<Box<dyn Watch>, SourceError> {
        Ok(Box::new(watch::watch(dir, filter, sink)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats_of(dir: &Path, names: &[&str]) -> dc_core::Statistics {
        let entries: Vec<_> = names
            .iter()
            .map(|name| stat_entry(&dir.join(name)).unwrap())
            .collect();
        dc_core::calc_statistics(&LocalFileSource, dir, &entries, &dc_core::Control::new()).unwrap()
    }

    #[test]
    fn statistics_count_a_tree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("a/b/c")).unwrap();
        fs::write(root.join("a/one"), "12345").unwrap();
        fs::write(root.join("a/b/two"), "123").unwrap();
        fs::write(root.join("a/b/c/three"), "1").unwrap();
        fs::write(root.join("top"), "1234567").unwrap();
        let stats = stats_of(root, &["a", "top"]);
        assert_eq!(stats.files, 4);
        assert_eq!(stats.dirs, 3);
        assert_eq!(stats.size, 16);
        assert_eq!(stats.errors, 0);
    }

    #[cfg(unix)]
    #[test]
    fn statistics_count_links_without_following_them() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("d")).unwrap();
        fs::create_dir(root.join("big")).unwrap();
        fs::write(root.join("big/data"), vec![0u8; 1000]).unwrap();
        std::os::unix::fs::symlink("../big", root.join("d/to-big")).unwrap();
        std::os::unix::fs::symlink("../big/data", root.join("d/to-data")).unwrap();
        // A loop: followed, it would never end.
        std::os::unix::fs::symlink(".", root.join("d/self")).unwrap();
        let stats = stats_of(root, &["d"]);
        assert_eq!((stats.files, stats.dirs, stats.links), (0, 1, 3));
        assert_eq!(stats.size, 0);
    }

    #[cfg(unix)]
    #[test]
    fn statistics_skip_unreadable_directories() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("d/locked")).unwrap();
        fs::write(root.join("d/locked/hidden"), "x").unwrap();
        fs::write(root.join("d/seen"), "xy").unwrap();
        fs::set_permissions(root.join("d/locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let stats = stats_of(root, &["d"]);
        fs::set_permissions(root.join("d/locked"), fs::Permissions::from_mode(0o755)).unwrap();
        if is_root() {
            return; // root reads it anyway
        }
        assert_eq!(
            (stats.files, stats.dirs, stats.size, stats.errors),
            (1, 2, 2, 1)
        );
    }

    #[cfg(unix)]
    fn is_root() -> bool {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() == 0 }
    }

    #[test]
    fn statistics_stop_when_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("d")).unwrap();
        let entries = vec![stat_entry(&dir.path().join("d")).unwrap()];
        let control = dc_core::Control::new();
        control.cancel();
        assert!(
            dc_core::calc_statistics(&LocalFileSource, dir.path(), &entries, &control).is_err()
        );
    }

    #[test]
    fn lists_in_batches_with_kinds() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..5 {
            fs::write(dir.path().join(format!("f{i}")), "x").unwrap();
        }
        fs::create_dir(dir.path().join("sub")).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("sub", dir.path().join("to-sub")).unwrap();
            std::os::unix::fs::symlink("missing", dir.path().join("dangling")).unwrap();
        }
        let batches: Vec<_> = LocalFileSource
            .list(dir.path(), 3)
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(batches.iter().all(|b| b.len() <= 3));
        let mut entries: Vec<_> = batches.into_iter().flatten().collect();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let kind = |name: &str| {
            entries
                .iter()
                .find(|e| e.name == name)
                .map(|e| e.kind.clone())
                .unwrap()
        };
        assert_eq!(kind("f0"), EntryKind::File);
        assert_eq!(kind("sub"), EntryKind::Dir);
        #[cfg(unix)]
        {
            assert_eq!(entries.len(), 8);
            assert_eq!(
                kind("to-sub"),
                EntryKind::Symlink {
                    target: "sub".into(),
                    target_is_dir: Some(true)
                }
            );
            assert_eq!(
                kind("dangling"),
                EntryKind::Symlink {
                    target: "missing".into(),
                    target_is_dir: None
                }
            );
        }
    }

    #[test]
    fn listing_a_missing_dir_fails_at_once() {
        let dir = tempfile::tempdir().unwrap();
        assert!(LocalFileSource.list(&dir.path().join("nope"), 10).is_err());
    }
}
