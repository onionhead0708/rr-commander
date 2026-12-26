// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The `FileSource` trait (upstream `IFileSource`,
//! `doublecmd/src/filesources/ufilesource.pas`).

use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

use crate::{
    control::Control,
    entry::FileEntry,
    watch::{Watch, WatchFilter, WatchSink},
};

/// Errors of a file source outside an operation.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    /// An I/O error on `path`.
    #[error("{path}: {source}")]
    Io {
        /// The path the error is about.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// The source does not support this.
    #[error("not supported by this file source")]
    Unsupported,
}

bitflags::bitflags! {
    /// What a file source can do (upstream `TFileSourceOperationTypes`,
    /// `ufilesourceoperationtypes.pas`).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct Capabilities: u32 {
        /// List directories.
        const LIST = 1 << 0;
        /// Copy within the same source.
        const COPY = 1 << 1;
        /// Move or rename within the same source.
        const MOVE = 1 << 2;
        /// Delete.
        const DELETE = 1 << 3;
        /// Create directories.
        const CREATE_DIRECTORY = 1 << 4;
        /// Files have real local paths ([`FileSource::real_path`]).
        const REAL_PATHS = 1 << 5;
        /// Directories can be watched for changes ([`FileSource::watch`]).
        const WATCH = 1 << 6;
        /// Local files can be copied in (upstream `fsoCopyIn`: pack into an
        /// archive, upload).
        const COPY_IN = 1 << 7;
        /// Entries can be copied out to local files (upstream `fsoCopyOut`:
        /// extract, download).
        const COPY_OUT = 1 << 8;
    }
}

/// A directory listing, in batches, so the first rows can be shown before the
/// directory has been read to the end. Blocking: iterate on a worker thread.
pub type Listing = Box<dyn Iterator<Item = Result<Vec<FileEntry>, SourceError>> + Send>;

/// A tree of files: the local file system, an archive, a remote host.
///
/// Every method may block; call them from worker threads, never from the UI
/// thread.
pub trait FileSource: Send + Sync {
    /// What this source supports.
    fn capabilities(&self) -> Capabilities;

    /// Lists `dir`, without `.` and `..`, in batches of about `batch_size`
    /// entries. An error opening `dir` is returned at once; errors on single
    /// entries come as `Err` items and the listing goes on.
    fn list(&self, dir: &Path, batch_size: usize) -> Result<Listing, SourceError>;

    /// [`FileSource::list`] that stops waiting once `control` is cancelled,
    /// for sources where a single step can take long (a remote host). The
    /// default only looks between batches.
    fn list_with(
        &self,
        dir: &Path,
        batch_size: usize,
        control: &Control,
    ) -> Result<Listing, SourceError> {
        let control = control.clone();
        let listing = self.list(dir, batch_size)?;
        Ok(Box::new(
            listing.take_while(move |_| !control.is_cancelled()),
        ))
    }

    /// The modification time of `path` when listings have it only roughly
    /// (an FTP server without `MLSD` lists minutes or days, in its own time
    /// zone); `None` if the listed time is as good as it gets. Ask before
    /// comparing times with another source.
    fn exact_time(
        &self,
        path: &Path,
        control: &Control,
    ) -> Result<Option<SystemTime>, SourceError> {
        let _ = (path, control);
        Ok(None)
    }

    /// The local path of `path`, if the file is a real local file (so it can
    /// be dragged or opened as a path).
    fn real_path(&self, path: &Path) -> Option<PathBuf>;

    /// Watches `dir` (not its subdirectories) for the changes in `filter`;
    /// batches of changes go to `sink` on a background thread until the
    /// returned [`Watch`] is dropped. Sources without
    /// [`Capabilities::WATCH`] return [`SourceError::Unsupported`]; the
    /// panel then refreshes only after its own operations.
    fn watch(
        &self,
        dir: &Path,
        filter: WatchFilter,
        sink: WatchSink,
    ) -> Result<Box<dyn Watch>, SourceError> {
        let _ = (dir, filter, sink);
        Err(SourceError::Unsupported)
    }
}
