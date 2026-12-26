// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A server as a [`FileSource`], and single downloads (drag and drop, open
//! and view).

use std::{
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use dc_core::{Capabilities, Control, EntryKind, FileEntry, FileSource, Listing, SourceError};

use crate::{
    network::Network,
    operations::Place,
    server::{Protocol, Server},
    session::{Dir, Lease, Reader, is_connection_error},
};

/// The files of one account.
#[derive(Clone)]
pub struct RemoteFileSource {
    network: Network,
    server: Server,
}

impl RemoteFileSource {
    /// Does not connect yet; the first listing does.
    pub fn new(network: Network, server: Server) -> Self {
        Self { network, server }
    }

    /// What is at `path`, or `None` if nothing is there.
    pub fn stat(&self, path: &Path, control: &Control) -> Result<Option<FileEntry>, SourceError> {
        let result = with_retry(&self.network, &self.server, control, |lease| {
            lease.stat(path)
        });
        match result {
            Ok((_, entry)) => Ok(Some(entry)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(self.error(path, err)),
        }
    }

    /// Whether `path` is a folder, or a link to one.
    pub fn is_dir(&self, path: &Path, control: &Control) -> Result<bool, SourceError> {
        with_retry(&self.network, &self.server, control, |lease| {
            lease.is_dir(path)
        })
        .map(|(_, is_dir)| is_dir)
        .map_err(|err| self.error(path, err))
    }

    fn error(&self, path: &Path, source: io::Error) -> SourceError {
        SourceError::Io {
            path: PathBuf::from(format!("{}{}", self.server, dc_core::slashes(path))),
            source,
        }
    }
}

/// Runs `first` on a connection; if that one turns out dead, once more on a
/// new one. Only for steps that change nothing.
fn with_retry<T>(
    network: &Network,
    server: &Server,
    control: &Control,
    first: impl Fn(&mut Lease) -> io::Result<T>,
) -> io::Result<(Lease, T)> {
    let mut again = true;
    loop {
        let mut lease = network.lease(server, control)?;
        match first(&mut lease) {
            Ok(value) => return Ok((lease, value)),
            Err(err)
                if again
                    && is_connection_error(&err)
                    // It had its full time; do not double the wait.
                    && err.kind() != io::ErrorKind::TimedOut =>
            {
                tracing::debug!(%server, "connecting again: {err}");
                again = false;
            }
            Err(err) => return Err(err),
        }
    }
}

impl FileSource for RemoteFileSource {
    fn capabilities(&self) -> Capabilities {
        Capabilities::LIST
            | Capabilities::COPY
            | Capabilities::MOVE
            | Capabilities::DELETE
            | Capabilities::CREATE_DIRECTORY
            | Capabilities::COPY_IN
            | Capabilities::COPY_OUT
    }

    fn list(&self, dir: &Path, batch_size: usize) -> Result<Listing, SourceError> {
        self.list_with(dir, batch_size, &Control::new())
    }

    fn list_with(&self, dir: &Path, _: usize, control: &Control) -> Result<Listing, SourceError> {
        let (lease, open) = with_retry(&self.network, &self.server, control, |lease| {
            lease.open_dir(dir)
        })
        .map_err(|err| self.error(dir, err))?;
        Ok(Box::new(Batches {
            source: self.clone(),
            path: dir.to_owned(),
            lease,
            dir: Some(open),
            links: Vec::new(),
        }))
    }

    fn exact_time(
        &self,
        path: &Path,
        control: &Control,
    ) -> Result<Option<SystemTime>, SourceError> {
        if self.server.protocol == Protocol::Sftp {
            return Ok(None);
        }
        with_retry(&self.network, &self.server, control, |lease| {
            lease.exact_time(path)
        })
        .map(|(_, time)| time)
        .map_err(|err| self.error(path, err))
    }

    fn real_path(&self, _: &Path) -> Option<PathBuf> {
        None
    }
}

/// A listing on its way; as large as the server sends them.
struct Batches {
    source: RemoteFileSource,
    path: PathBuf,
    lease: Lease,
    dir: Option<Dir>,
    /// FTP links that may lead to folders: looked at after the rest, when
    /// the connection is free.
    links: Vec<FileEntry>,
}

impl Batches {
    fn step(&mut self) -> io::Result<Option<Vec<FileEntry>>> {
        let Some(dir) = &mut self.dir else {
            return Ok(None);
        };
        if let Some(mut batch) = self.lease.read_dir(dir)? {
            if matches!(dir, Dir::Ftp(_)) {
                let unknown = |entry: &mut FileEntry| {
                    matches!(
                        entry.kind,
                        EntryKind::Symlink {
                            target_is_dir: None,
                            ..
                        }
                    )
                };
                self.links.extend(batch.extract_if(.., unknown));
            }
            return Ok(Some(batch));
        }
        if let Some(dir) = self.dir.take() {
            self.lease.close_dir(dir)?;
        }
        let mut links = std::mem::take(&mut self.links);
        if links.is_empty() {
            return Ok(None);
        }
        self.lease.look_up_links(&self.path, &mut links)?;
        Ok(Some(links))
    }
}

impl Iterator for Batches {
    type Item = Result<Vec<FileEntry>, SourceError>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.step() {
            Ok(batch) => batch.map(Ok),
            Err(err) => {
                if let Some(dir) = self.dir.take() {
                    self.lease.abandon_dir(dir);
                }
                Some(Err(self.source.error(&self.path, err)))
            }
        }
    }
}

impl Drop for Batches {
    fn drop(&mut self) {
        if let Some(dir) = self.dir.take() {
            self.lease.abandon_dir(dir);
        }
    }
}

/// A file on a server, read as it comes. It has a connection of its own.
pub struct RemoteFile {
    lease: Lease,
    reader: Option<Reader>,
    block: Vec<u8>,
    used: usize,
}

impl RemoteFile {
    /// Opens `path` of `server`; `control` can end every wait.
    pub fn open(
        network: &Network,
        server: &Server,
        path: &Path,
        control: &Control,
    ) -> io::Result<Self> {
        let (lease, reader) = with_retry(network, server, control, |lease| lease.open_read(path))?;
        Ok(Self {
            lease,
            reader: Some(reader),
            block: Vec::new(),
            used: 0,
        })
    }
}

impl io::Read for RemoteFile {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.used == self.block.len() {
            let Some(reader) = &mut self.reader else {
                return Ok(0);
            };
            self.used = 0;
            self.block.clear();
            self.block = self.lease.read(reader)?;
            if self.block.is_empty() {
                // An FTP server only now says whether that was all.
                if let Some(reader) = self.reader.take() {
                    self.lease.close_read(reader)?;
                }
                return Ok(0);
            }
        }
        let n = buffer.len().min(self.block.len() - self.used);
        buffer[..n].copy_from_slice(&self.block[self.used..self.used + n]);
        self.used += n;
        Ok(n)
    }
}

impl Drop for RemoteFile {
    fn drop(&mut self) {
        if let Some(reader) = self.reader.take() {
            self.lease.abandon_read(reader);
        }
    }
}

/// Writes `path` of `server` (a folder with its contents) to the local path
/// `dest`, which does not exist yet. Links are followed, no questions are
/// asked; for file promises and viewing.
pub fn download(
    network: &Network,
    server: &Server,
    path: &Path,
    dest: &Path,
    control: &Control,
) -> io::Result<()> {
    crate::operations::fetch(
        network,
        &Place::Remote(server.clone(), path.to_owned()),
        dest,
        control,
    )
}
