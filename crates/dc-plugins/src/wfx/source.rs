// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A file system plugin as a file source (upstream `TWfxPluginFileSource`,
//! `doublecmd/src/filesources/wfxplugin/uwfxpluginfilesource.pas`).

use std::{
    io,
    path::{Path, PathBuf},
};

use dc_core::{
    Control,
    entry::FileEntry,
    source::{Capabilities, FileSource, Listing, SourceError},
};

use crate::{
    plugin::{PluginError, source_error},
    wfx::{
        entry::{Remote, normalize},
        session::WfxSession,
    },
};

/// The files of a plugin. Paths start at its root, `/`.
#[derive(Clone, Debug)]
pub struct WfxFileSource {
    session: WfxSession,
}

impl WfxFileSource {
    /// The files behind `session`.
    pub fn new(session: WfxSession) -> Self {
        Self { session }
    }

    /// The session.
    pub fn session(&self) -> &WfxSession {
        &self.session
    }

    fn entries(&self, dir: &Path, control: &Control) -> Result<Vec<Remote>, PluginError> {
        let dir = normalize(dir);
        let listed = self.session.list_for_user(&dir, control)?;
        // For a folder that is not there many plugins say the same as for an
        // empty one.
        if !listed.found && dir.parent().is_some() && self.find(&dir, control)?.is_none() {
            return Err(io::Error::from(io::ErrorKind::NotFound).into());
        }
        Ok(listed.entries)
    }

    /// What the parent's listing has at `path`.
    fn find(&self, path: &Path, control: &Control) -> Result<Option<FileEntry>, PluginError> {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Ok(None);
        };
        let entries = self.session.list_for_user(parent, control)?.entries;
        let lower = name.to_string_lossy().to_lowercase();
        let mut similar = None;
        for Remote { entry, .. } in entries {
            if entry.name == name {
                return Ok(Some(entry));
            }
            if entry.name.to_string_lossy().to_lowercase() == lower {
                similar = Some(entry);
            }
        }
        // Many plugins do not care about the case.
        Ok(similar)
    }

    /// The entry at `path`, by a listing of its folder; `None` if there is
    /// none, and for the root. Blocking.
    pub fn stat(&self, path: &Path, control: &Control) -> Result<Option<FileEntry>, SourceError> {
        self.find(&normalize(path), control)
            .map_err(|err| source_error(path, err))
    }

    /// Whether `path` is a folder or a link to one. Blocking.
    pub fn is_dir(&self, path: &Path, control: &Control) -> Result<bool, SourceError> {
        if normalize(path).parent().is_none() {
            return Ok(true);
        }
        let entry = self.stat(path, control)?;
        Ok(entry.is_some_and(|entry| entry.is_dir_like()))
    }

    /// The local file behind `path`, if there is one (`FsGetLocalName`).
    /// Blocking, unlike [`FileSource::real_path`], which is always `None`.
    pub fn local_name(
        &self,
        path: &Path,
        control: &Control,
    ) -> Result<Option<PathBuf>, SourceError> {
        self.session
            .local_name(path, control)
            .map_err(|err| source_error(path, err))
    }
}

impl FileSource for WfxFileSource {
    /// Only listing until the plugin was used for the first time: before
    /// that nobody knows.
    fn capabilities(&self) -> Capabilities {
        let mut caps = Capabilities::LIST;
        let Some(info) = self.session.known_info() else {
            return caps;
        };
        caps.set(Capabilities::COPY_OUT, info.get);
        caps.set(Capabilities::COPY_IN, info.put);
        caps.set(Capabilities::COPY | Capabilities::MOVE, info.rename_move);
        caps.set(Capabilities::DELETE, info.delete);
        caps.set(Capabilities::CREATE_DIRECTORY, info.make_dir);
        caps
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
        let entries = self
            .entries(dir, control)
            .map_err(|err| source_error(dir, err))?;
        let mut names = std::collections::HashSet::new();
        let mut entries = entries
            .into_iter()
            .map(|remote| remote.entry)
            .filter(move |entry| names.insert(entry.name.clone()));
        let control = control.clone();
        let batch_size = batch_size.max(1);
        Ok(Box::new(std::iter::from_fn(move || {
            let batch: Vec<_> = entries.by_ref().take(batch_size).collect();
            (!batch.is_empty() && !control.is_cancelled()).then_some(Ok(batch))
        })))
    }

    fn real_path(&self, _: &Path) -> Option<PathBuf> {
        None
    }
}
