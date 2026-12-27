// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Find Files on servers and in file system plugins (ADR-000137): the
//! folders come from the file source; files are read from the server, or
//! copied from the plugin first.

use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use dc_core::{Control, FileEntry, FileSource, SourceError};
use dc_vfs_local::search::SearchTree;
use dc_vfs_net::{Network, RemoteFile};

use crate::location::Location;

/// The place that `location` is in.
pub(crate) struct PlaceTree {
    location: Location,
    source: Arc<dyn FileSource>,
}

impl PlaceTree {
    /// Blocking for plugins.
    pub fn open(location: Location) -> Result<Self, SourceError> {
        let source = location.open_source()?;
        Ok(Self { location, source })
    }

    /// Where the search starts: the user's own folder if none was given.
    pub fn start(&self, control: &Control) -> io::Result<PathBuf> {
        let path = self.location.source_path();
        match self.location.server() {
            Some(server) if path.as_os_str().is_empty() => Network::global().home(server, control),
            _ => Ok(path.to_owned()),
        }
    }
}

/// A plugin's file, removed when it has been read.
struct TempFile {
    file: std::fs::File,
    _dir: tempfile::TempDir,
}

impl Read for TempFile {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.file.read(buffer)
    }
}

impl SearchTree for PlaceTree {
    fn list(&self, dir: &Path, control: &Control) -> io::Result<Vec<FileEntry>> {
        let plain = |err| match err {
            SourceError::Io { source, .. } => source,
            err => io::Error::other(err.to_string()),
        };
        let mut all = Vec::new();
        for batch in self.source.list_with(dir, 1000, control).map_err(plain)? {
            all.extend(batch.map_err(plain)?);
        }
        Ok(all)
    }

    fn open(&self, path: &Path, control: &Control) -> io::Result<Box<dyn Read>> {
        match &self.location {
            Location::Remote { server, .. } => {
                let file = RemoteFile::open(Network::global(), server, path, control)?;
                Ok(Box::new(file))
            }
            Location::Plugin { name, .. } => {
                let session = crate::file_systems::session(name).map_err(io::Error::other)?;
                let dir = dc_vfs_archive::transfer::temp_dir()?;
                let copy = dir.path().join("file");
                dc_plugins::wfx::download_file(&session, path, &copy, control)?;
                let file = std::fs::File::open(&copy)?;
                Ok(Box::new(TempFile { file, _dir: dir }))
            }
            Location::Git { version, .. } => {
                let snapshot = crate::git_tree::snapshot(version).map_err(io::Error::other)?;
                Ok(Box::new(io::Cursor::new(snapshot.read(path)?)))
            }
            Location::Local(_) | Location::Archive { .. } => Err(io::ErrorKind::Unsupported.into()),
        }
    }
}
