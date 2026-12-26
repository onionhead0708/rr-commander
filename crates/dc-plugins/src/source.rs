// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! An archive read through a WCX plugin, browsed like a directory (upstream
//! `TWcxArchiveFileSource`,
//! `doublecmd/src/filesources/wcxarchive/uwcxarchivefilesource.pas`). The
//! counterpart of [`dc_vfs_archive::ArchiveFileSource`].

use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, TryLockError},
    time::{Duration, SystemTime},
};

use dc_core::{
    Control,
    source::{Capabilities, FileSource, Listing, SourceError},
};
use dc_vfs_archive::{Index, source::inner_path};

use crate::{
    client::{Caller, Session},
    contents::Contents,
    plugin::{PluginError, WcxPlugin, source_error},
    prompts::{self, NoPrompts, PluginPrompts},
    wire::{Answer, Ask},
};

/// The size and time of the archive file when it was read.
type Stamp = (u64, Option<SystemTime>);

/// The last index read.
type Cache = Option<(Stamp, Arc<Index>)>;

/// An archive file as a file source, read by a plugin. Paths are inside the
/// archive, as for [`dc_vfs_archive::ArchiveFileSource`].
pub struct WcxFileSource {
    plugin: WcxPlugin,
    archive: PathBuf,
    prompts: Arc<dyn PluginPrompts>,
    cache: Mutex<Cache>,
}

impl fmt::Debug for WcxFileSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WcxFileSource")
            .field("plugin", &self.plugin)
            .field("archive", &self.archive)
            .finish_non_exhaustive()
    }
}

/// Lists for a file source: cancelled through a control, with prompts.
pub(crate) struct Lister<'a> {
    pub plugin: String,
    pub prompts: &'a dyn PluginPrompts,
    pub control: &'a Control,
}

impl Caller for Lister<'_> {
    fn cancelled(&self) -> bool {
        self.control.is_cancelled()
    }

    fn ask(&mut self, ask: Ask) -> Answer {
        prompts::answer(self.prompts, &self.plugin, ask, self.control)
    }

    fn control(&self) -> Control {
        self.control.clone()
    }
}

impl WcxFileSource {
    /// `archive`, to be read by `plugin`. Only checks that the file is
    /// there; whether the plugin can read it shows in the first listing.
    pub fn open(plugin: WcxPlugin, archive: &Path) -> Result<Self, SourceError> {
        fs::metadata(archive).map_err(|e| source_error(archive, e.into()))?;
        Ok(Self {
            plugin,
            archive: archive.to_owned(),
            prompts: Arc::new(NoPrompts),
            cache: Mutex::new(None),
        })
    }

    /// Who answers the plugin's questions (a password to list the archive);
    /// default: nobody.
    pub fn with_prompts(mut self, prompts: Arc<dyn PluginPrompts>) -> Self {
        self.prompts = prompts;
        self
    }

    /// The archive file.
    pub fn archive(&self) -> &Path {
        &self.archive
    }

    /// The plugin that reads it.
    pub fn plugin(&self) -> &WcxPlugin {
        &self.plugin
    }

    /// The entries, read again if the archive changed since the last call.
    /// Blocking.
    pub fn index(&self) -> Result<Arc<Index>, SourceError> {
        self.index_with(&Control::new())
    }

    /// [`Self::index`] that ends with an `Interrupted` error when `control`
    /// is cancelled, also if the plugin hangs.
    pub fn index_with(&self, control: &Control) -> Result<Arc<Index>, SourceError> {
        self.read(control)
            .map_err(|err| source_error(&self.archive, err))
    }

    fn read(&self, control: &Control) -> Result<Arc<Index>, PluginError> {
        let mut cache = self.lock(control)?;
        let metadata = fs::metadata(&self.archive)?;
        let stamp = (metadata.len(), metadata.modified().ok());
        if let Some((cached, index)) = &*cache
            && *cached == stamp
        {
            return Ok(index.clone());
        }
        let lister = &mut Lister {
            plugin: self.plugin.name(),
            prompts: &*self.prompts,
            control,
        };
        let mut session = Session::start(&self.plugin, lister)?;
        let headers = session.list(&self.archive, lister)?;
        let index = Contents::new(&headers).index;
        *cache = Some((stamp, index.clone()));
        Ok(index)
    }

    /// The cache, also while another thread reads the archive.
    fn lock(&self, control: &Control) -> Result<MutexGuard<'_, Cache>, PluginError> {
        loop {
            match self.cache.try_lock() {
                Ok(guard) => return Ok(guard),
                Err(TryLockError::Poisoned(err)) => return Ok(err.into_inner()),
                Err(TryLockError::WouldBlock) if control.is_cancelled() => {
                    return Err(PluginError::Cancelled);
                }
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }
}

impl FileSource for WcxFileSource {
    fn capabilities(&self) -> Capabilities {
        Capabilities::LIST | Capabilities::COPY_OUT
    }

    fn list(&self, dir: &Path, batch_size: usize) -> Result<Listing, SourceError> {
        self.list_with(dir, batch_size, &Control::new())
    }

    fn list_with(
        &self,
        dir: &Path,
        batch_size: usize,
        control: &Control,
    ) -> Result<Listing, SourceError> {
        let index = self.index_with(control)?;
        let inner = inner_path(dir);
        if !index.is_dir(&inner) {
            return Err(SourceError::Io {
                path: dir.to_owned(),
                source: io::ErrorKind::NotFound.into(),
            });
        }
        let batches: Vec<_> = index
            .children(&inner)
            .chunks(batch_size.max(1))
            .map(|chunk| Ok(chunk.to_vec()))
            .collect();
        let control = control.clone();
        Ok(Box::new(
            batches
                .into_iter()
                .take_while(move |_| !control.is_cancelled()),
        ))
    }

    fn real_path(&self, _: &Path) -> Option<PathBuf> {
        None
    }
}
