// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What a protocol has to do to be used through a
//! [`Lease`](crate::session::Lease): the SSH shell and SMB.

use std::{io, path::Path, time::SystemTime};

use dc_core::FileEntry;
use futures::future::LocalBoxFuture;

/// One step, run to its end by the calling thread.
pub(crate) type Step<'a, T> = LocalBoxFuture<'a, io::Result<T>>;

/// A connection, used by one lease at a time. Nothing may be replaced by
/// `mkdir`, `rename` and `symlink`.
pub(crate) trait Remote: Send {
    fn home(&self) -> &Path;
    fn is_closed(&self) -> bool;
    /// Asks the server something harmless.
    fn probe(&mut self) -> Step<'_, ()>;
    /// Everything in `path`, links looked up.
    fn list<'a>(&'a mut self, path: &'a Path) -> Step<'a, Vec<FileEntry>>;
    /// Whether `path` is a folder, or a link to one, we may open.
    fn is_dir<'a>(&'a mut self, path: &'a Path) -> Step<'a, ()> {
        Box::pin(async move { self.list(path).await.map(|_| ()) })
    }
    fn stat<'a>(&'a mut self, path: &'a Path) -> Step<'a, FileEntry>;
    fn mkdir<'a>(&'a mut self, path: &'a Path) -> Step<'a, ()>;
    fn rmdir<'a>(&'a mut self, path: &'a Path) -> Step<'a, ()>;
    /// A file, or a link itself.
    fn remove<'a>(&'a mut self, path: &'a Path) -> Step<'a, ()>;
    fn rename<'a>(&'a mut self, from: &'a Path, to: &'a Path) -> Step<'a, ()>;
    fn symlink<'a>(&'a mut self, link: &'a Path, target: &'a Path) -> Step<'a, ()>;
    fn set_attributes<'a>(
        &'a mut self,
        path: &'a Path,
        modified: Option<SystemTime>,
        mode: Option<u32>,
    ) -> Step<'a, ()>;
    /// A better time than the listing had, if there is one.
    fn exact_time<'a>(&'a mut self, _: &'a Path) -> Step<'a, Option<SystemTime>> {
        Box::pin(async { Ok(None) })
    }
    fn open_read<'a>(&'a mut self, path: &'a Path, at: u64) -> Step<'a, Box<dyn RemoteReader>>;
    /// A new or emptied file; with `at` the existing one from there on
    /// (which is its end).
    fn open_write<'a>(
        &'a mut self,
        path: &'a Path,
        at: Option<u64>,
    ) -> Step<'a, Box<dyn RemoteWriter>>;
}

/// A file being downloaded. Dropping it in the middle is fine.
pub(crate) trait RemoteReader: Send {
    /// The next block; empty at the end.
    fn read(&mut self) -> Step<'_, Vec<u8>>;
    /// After the end: whether that was everything.
    fn finish(self: Box<Self>) -> Step<'static, ()>;
}

/// A file being uploaded. Dropping it leaves what was written.
pub(crate) trait RemoteWriter: Send {
    fn write<'a>(&'a mut self, data: &'a [u8]) -> Step<'a, ()>;
    /// Only then does the server have the file.
    fn finish(self: Box<Self>) -> Step<'static, ()>;
}
