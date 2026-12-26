// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! An archive browsed like a directory (upstream `TArchiveFileSource`).

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

use dc_core::source::{Capabilities, FileSource, Listing, SourceError};

use crate::{
    format::Format,
    index::{Index, normalize},
    read::read_index,
};

/// The size and time of the archive file when it was read; a different
/// pair means it changed and is read again (upstream `Changed`).
type Stamp = (u64, Option<SystemTime>);

/// An archive file as a file source. Paths given to [`FileSource::list`]
/// are inside the archive: `/` (or empty) is its root, `/dir/sub` a
/// directory in it.
#[derive(Debug)]
pub struct ArchiveFileSource {
    archive: PathBuf,
    format: Format,
    cache: Mutex<Option<(Stamp, Arc<Index>)>>,
}

fn io_err(path: &Path, source: std::io::Error) -> SourceError {
    SourceError::Io {
        path: path.to_owned(),
        source,
    }
}

/// A path inside an archive as the index spells it (`""` for the root).
pub fn inner_path(path: &Path) -> String {
    normalize(&path.to_string_lossy()).unwrap_or_default()
}

impl ArchiveFileSource {
    /// Opens `archive`, telling its format from its contents and name.
    /// `Unsupported` if it is not an archive this crate reads.
    pub fn open(archive: &Path) -> Result<Self, SourceError> {
        let format = Format::detect(archive)
            .map_err(|e| io_err(archive, e))?
            .ok_or(SourceError::Unsupported)?;
        Ok(Self {
            archive: archive.to_owned(),
            format,
            cache: Mutex::new(None),
        })
    }

    /// The archive file.
    pub fn archive(&self) -> &Path {
        &self.archive
    }

    /// Its format.
    pub fn format(&self) -> Format {
        self.format
    }

    /// The entries, read again if the archive changed since the last call.
    /// Blocking.
    pub fn index(&self) -> Result<Arc<Index>, SourceError> {
        let metadata = fs::metadata(&self.archive).map_err(|e| io_err(&self.archive, e))?;
        let stamp = (metadata.len(), metadata.modified().ok());
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((cached, index)) = &*cache
            && *cached == stamp
        {
            return Ok(index.clone());
        }
        let index =
            Arc::new(read_index(&self.archive, self.format).map_err(|e| io_err(&self.archive, e))?);
        *cache = Some((stamp, index.clone()));
        Ok(index)
    }
}

impl FileSource for ArchiveFileSource {
    fn capabilities(&self) -> Capabilities {
        let mut caps = Capabilities::LIST | Capabilities::COPY_OUT;
        if self.format.is_writable() {
            caps |= Capabilities::COPY_IN | Capabilities::DELETE;
        }
        caps
    }

    fn list(&self, dir: &Path, batch_size: usize) -> Result<Listing, SourceError> {
        let index = self.index()?;
        let inner = inner_path(dir);
        if !index.is_dir(&inner) {
            return Err(io_err(dir, std::io::ErrorKind::NotFound.into()));
        }
        let entries = index.children(&inner);
        let batches: Vec<_> = entries
            .chunks(batch_size.max(1))
            .map(|chunk| Ok(chunk.to_vec()))
            .collect();
        Ok(Box::new(batches.into_iter()))
    }

    fn real_path(&self, _: &Path) -> Option<PathBuf> {
        None
    }
}
