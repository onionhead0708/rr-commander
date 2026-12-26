// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! An archive listed by an external archiver, browsed like a directory
//! (upstream `TMultiArchiveFileSource`,
//! `doublecmd/src/filesources/multiarchive/umultiarchivefilesource.pas`).
//! The counterpart of [`crate::ArchiveFileSource`].

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, TryLockError},
    time::{Duration, SystemTime},
};

use dc_core::{
    Control,
    source::{Capabilities, FileSource, Listing, SourceError},
};

use super::{
    MultiArcAddon, MultiArcError, PasswordPrompt,
    tool::{Tool, asker},
};
use crate::{index::Index, source::inner_path};

/// The size and time of the archive file when it was read.
type Stamp = (u64, Option<SystemTime>);

type Cache = Option<(Stamp, Arc<Index>)>;

/// An archive file as a file source, listed by its addon's `List` command.
/// Paths are inside the archive, as for [`crate::ArchiveFileSource`].
#[derive(Debug)]
pub struct MultiArcFileSource {
    addon: MultiArcAddon,
    archive: PathBuf,
    cache: Mutex<Cache>,
    prompt: Option<Arc<dyn PasswordPrompt>>,
    password: Option<String>,
}

impl MultiArcFileSource {
    /// `archive`, to be listed by `addon`. Only checks that the file is
    /// there; whether the program can list it shows in the first listing.
    pub fn open(addon: MultiArcAddon, archive: &Path) -> Result<Self, SourceError> {
        fs::metadata(archive).map_err(|source| SourceError::Io {
            path: archive.to_owned(),
            source,
        })?;
        Ok(Self {
            addon,
            archive: archive.to_owned(),
            cache: Mutex::new(None),
            prompt: None,
            password: None,
        })
    }

    /// The password for `%W` (without a prompt, nobody is asked).
    pub fn with_password(mut self, password: Option<String>) -> Self {
        self.password = password;
        self
    }

    /// Asks `prompt` when the archiver wants a password (encrypted names).
    pub fn with_password_prompt(mut self, prompt: Arc<dyn PasswordPrompt>) -> Self {
        self.prompt = Some(prompt);
        self
    }

    /// The archive file.
    pub fn archive(&self) -> &Path {
        &self.archive
    }

    /// The addon that lists it.
    pub fn addon(&self) -> &MultiArcAddon {
        &self.addon
    }

    /// The entries, read again if the archive changed since the last call.
    /// Blocking: runs the archiver.
    pub fn index(&self) -> Result<Arc<Index>, SourceError> {
        self.index_with(&Control::new())
    }

    /// [`Self::index`] that kills the archiver and ends with an
    /// `Interrupted` error once `control` is cancelled.
    pub fn index_with(&self, control: &Control) -> Result<Arc<Index>, SourceError> {
        self.read(control)
            .map_err(|err| err.into_source_error(&self.archive))
    }

    fn read(&self, control: &Control) -> Result<Arc<Index>, MultiArcError> {
        let mut cache = self.lock(control)?;
        let metadata = fs::metadata(&self.archive)?;
        let stamp = (metadata.len(), metadata.modified().ok());
        if let Some((cached, index)) = &*cache
            && *cached == stamp
        {
            return Ok(index.clone());
        }
        let tool = Tool::new(&self.addon, self.password.as_deref())?.with_asker(asker(
            &self.prompt,
            control,
            &self.archive,
        ));
        let listed = tool.list(&self.archive, &|| control.is_cancelled())?;
        let index = Arc::new(listed.index);
        *cache = Some((stamp, index.clone()));
        Ok(index)
    }

    /// The cache, also while another thread reads the archive.
    fn lock(&self, control: &Control) -> Result<MutexGuard<'_, Cache>, MultiArcError> {
        loop {
            match self.cache.try_lock() {
                Ok(guard) => return Ok(guard),
                Err(TryLockError::Poisoned(err)) => return Ok(err.into_inner()),
                Err(TryLockError::WouldBlock) if control.is_cancelled() => {
                    return Err(MultiArcError::Cancelled);
                }
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }
}

/// What an addon's commands allow (upstream `GetOperationsTypes`).
pub fn capabilities(addon: &MultiArcAddon) -> Capabilities {
    let set = |template: &str| !template.trim().is_empty();
    let mut caps = Capabilities::empty();
    if set(&addon.list) || addon.flags.file_name_list {
        caps |= Capabilities::LIST;
    }
    if set(&addon.extract) {
        caps |= Capabilities::COPY_OUT;
    }
    if set(&addon.add) {
        caps |= Capabilities::COPY_IN;
    }
    if set(&addon.delete) {
        caps |= Capabilities::DELETE;
    }
    caps
}

impl FileSource for MultiArcFileSource {
    fn capabilities(&self) -> Capabilities {
        capabilities(&self.addon)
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
