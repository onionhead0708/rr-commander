// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Find Files inside archives read by WCX plugins (upstream
//! `TFindThread.FindInArchive`, `doublecmd/src/ufindthread.pas`). The
//! counterpart of [`dc_vfs_archive::ArchiveSearch`] (ADR-000111).
//!
//! Names come from one listing. For a text search every file the search
//! wants to read is extracted on its own into a private temporary
//! directory, read and deleted before the next one, as upstream does: a WCX
//! plugin gives data only as files (`ProcessDataProc` reports sizes, not
//! bytes). A file is extracted only when the search starts to read it, so
//! entries whose name, size or time do not match cost nothing.

use std::{
    fmt,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use dc_core::{Control, entry::EntryKind};
use dc_vfs_archive::Item;
use dc_vfs_local::search::{ArchiveReader, EntryVisitor};

use crate::{
    abi::{E_END_ARCHIVE, E_SUCCESS},
    client::{Caller, Session},
    contents::{Contents, Slot},
    extract::{Found, Walk, extract_entry},
    plugin::{PackerCaps, PluginError, WcxPlugin},
    prompts::{NoPrompts, PluginPrompts},
    source::Lister,
    wire::Process,
};

/// The plugins that may read an archive, best first: those enabled for its
/// extension, in the order of the configuration (upstream `gWCXPlugins`),
/// each with its `PackerCaps` as configured. Empty: not an archive of a
/// plugin.
pub type WcxResolver = dyn Fn(&Path) -> Vec<(WcxPlugin, PackerCaps)> + Send + Sync;

/// Archives read by WCX plugins, for
/// [`dc_vfs_local::search::Searcher::with_archives`].
///
/// Each archive gets a helper process of its own, which ends before
/// [`ArchiveReader::for_each_with`] returns; a cancel through the search's
/// control ends a plugin that hangs after its grace period.
pub struct WcxArchiveSearch {
    resolve: Arc<WcxResolver>,
    prompts: Arc<dyn PluginPrompts>,
    temp: Option<PathBuf>,
}

impl fmt::Debug for WcxArchiveSearch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WcxArchiveSearch").finish_non_exhaustive()
    }
}

impl WcxArchiveSearch {
    /// Reads the archives `resolve` gives plugins for.
    pub fn new(resolve: Arc<WcxResolver>) -> Self {
        Self {
            resolve,
            prompts: Arc::new(NoPrompts),
            temp: None,
        }
    }

    /// Where the private directory for extracted entries is made; default:
    /// the system's temporary directory.
    pub fn with_temp_dir(mut self, dir: PathBuf) -> Self {
        self.temp = Some(dir);
        self
    }

    /// Who answers the plugins' questions (a password); default: nobody.
    pub fn with_prompts(mut self, prompts: Arc<dyn PluginPrompts>) -> Self {
        self.prompts = prompts;
        self
    }

    /// The plugin to use: the first one, or for a text search the first
    /// that says searching text makes sense (`PK_CAPS_SEARCHTEXT`); none
    /// otherwise, as upstream.
    fn choose(&self, archive: &Path, with_data: bool) -> Option<WcxPlugin> {
        (self.resolve)(archive)
            .into_iter()
            .find(|(_, caps)| !with_data || caps.contains(PackerCaps::SEARCHTEXT))
            .map(|(plugin, _)| plugin)
    }

    fn read(
        &self,
        plugin: &WcxPlugin,
        archive: &Path,
        with_data: bool,
        control: &Control,
        f: &mut EntryVisitor<'_>,
    ) -> io::Result<()> {
        let caller = &mut Lister {
            plugin: plugin.name(),
            prompts: &*self.prompts,
            control,
        };
        let mut session = Session::start(plugin, caller)?;
        let headers = session.list(archive, caller)?;
        let contents = Contents::new(&headers);
        drop(headers);
        let entries = entries(&contents);
        if !with_data {
            for (item, _) in &entries {
                if !f(&item.path, &item.entry, None)? {
                    break;
                }
            }
            return Ok(());
        }
        if entries.is_empty() {
            return Ok(());
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix("dc-wcx-search-");
        let dir = match &self.temp {
            Some(temp) => builder.tempdir_in(temp)?,
            None => builder.tempdir()?,
        };
        let target = dir.path().join("entry");
        session.open(archive, caller)?;
        let mut walk = Walk::new(&entries);
        let mut late = false;
        loop {
            if caller.cancelled() {
                return Err(PluginError::Cancelled.into());
            }
            match walk.next(&mut session, caller)? {
                Found::Entry(i) => {
                    let item = entries[i].0;
                    if item.entry.kind != EntryKind::File {
                        if !f(&item.path, &item.entry, None)? {
                            break;
                        }
                        continue;
                    }
                    let mut data = Data {
                        session: &mut session,
                        caller: &mut *caller,
                        target: &target,
                        entry: (plugin, archive, &item.path),
                        late: &mut late,
                        state: State::Waiting,
                    };
                    let go_on = f(&item.path, &item.entry, Some(&mut data));
                    let state = std::mem::replace(&mut data.state, State::Waiting);
                    drop(data);
                    remove(&target);
                    // The search counted the failed read already.
                    if let State::Broken(err) = state {
                        tracing::debug!(archive = %archive.display(), "search: {err}");
                        return Ok(());
                    }
                    if !go_on? {
                        break;
                    }
                }
                Found::SkipFailed(code) => return Err(session.code(code).into()),
                Found::End(E_END_ARCHIVE) => break,
                Found::End(code) if walk.missing > 0 => return Err(session.code(code).into()),
                Found::End(_) => break,
            }
        }
        // A plugin that writes at the end would do it all once more.
        if !late && let Err(err) = session.close(caller) {
            tracing::debug!("close archive: {err}");
        }
        Ok(())
    }
}

impl ArchiveReader for WcxArchiveSearch {
    fn is_archive(&self, path: &Path) -> bool {
        !(self.resolve)(path).is_empty()
    }

    fn for_each(
        &self,
        archive: &Path,
        with_data: bool,
        f: &mut EntryVisitor<'_>,
    ) -> io::Result<()> {
        self.for_each_with(archive, with_data, &Control::new(), f)
    }

    fn for_each_with(
        &self,
        archive: &Path,
        with_data: bool,
        control: &Control,
        f: &mut EntryVisitor<'_>,
    ) -> io::Result<()> {
        let Some(plugin) = self.choose(archive, with_data) else {
            return Ok(());
        };
        match self.read(&plugin, archive, with_data, control, f) {
            // The search ends anyway; that is no error of this archive.
            Err(_) if control.is_cancelled() => Ok(()),
            result => result,
        }
    }
}

/// The entries the plugin gave, in archive order; of several with the same
/// path the last one, as in the index. No implied directories.
fn entries(contents: &Contents) -> Vec<(&Item, &Slot)> {
    contents
        .paths
        .iter()
        .enumerate()
        .filter_map(|(position, path)| {
            let path = path.as_deref()?;
            let slot = contents.slots.get(path)?;
            (slot.position == position as u64).then_some(())?;
            Some((contents.index.get(path)?, slot))
        })
        .collect()
}

/// Removes what was extracted, whatever the plugin made of it.
fn remove(target: &Path) {
    let Ok(metadata) = fs::symlink_metadata(target) else {
        return;
    };
    let result = if metadata.is_dir() {
        fs::remove_dir_all(target)
    } else {
        fs::remove_file(target)
    };
    if let Err(err) = result {
        tracing::warn!(path = %target.display(), "remove extracted entry: {err}");
    }
}

enum State {
    /// Not extracted yet: the search did not read.
    Waiting,
    Open(File),
    /// Extracting failed; reading fails again.
    Failed(io::ErrorKind, String),
    /// The helper is gone or the search was cancelled: the archive ends.
    Broken(PluginError),
}

/// The data of the current entry, extracted when first read.
struct Data<'a> {
    session: &'a mut Session,
    caller: &'a mut dyn Caller,
    target: &'a PathBuf,
    /// Where the entry is, for [`Self::alone`].
    entry: (&'a WcxPlugin, &'a Path, &'a str),
    /// Whether the plugin writes only when the archive is closed.
    late: &'a mut bool,
    state: State,
}

impl Data<'_> {
    /// What the plugin wrote; `None` if there is nothing. Never follows a link
    /// it made.
    fn open(&self) -> Option<State> {
        let metadata = fs::symlink_metadata(self.target).ok()?;
        Some(if metadata.is_file() {
            match File::open(self.target) {
                Ok(file) => State::Open(file),
                Err(err) => State::Failed(readable(err.kind()), err.to_string()),
            }
        } else {
            self.nothing()
        })
    }

    fn nothing(&self) -> State {
        State::Failed(
            io::ErrorKind::Other,
            format!("{} wrote no file", self.session.plugin()),
        )
    }

    /// Extracts only this entry, from opening to closing the archive.
    fn alone(&mut self) -> State {
        let (plugin, archive, path) = self.entry;
        let control = self.caller.control();
        let cancelled = || control.is_cancelled();
        match extract_entry(plugin, archive, path, self.target, &cancelled) {
            Ok(()) => self.open().unwrap_or_else(|| self.nothing()),
            Err(_) if cancelled() => State::Broken(PluginError::Cancelled),
            Err(err) => State::Failed(readable(err.kind()), err.to_string()),
        }
    }

    fn extract(&mut self) -> State {
        if *self.late {
            return self.alone();
        }
        match self
            .session
            .process(Process::Extract, Some(self.target), self.caller)
        {
            Ok(E_SUCCESS) => self.open().unwrap_or_else(|| {
                *self.late = true;
                self.alone()
            }),
            Ok(code) => {
                let err = io::Error::from(self.session.code(code));
                State::Failed(readable(err.kind()), err.to_string())
            }
            Err(err) => State::Broken(err),
        }
    }
}

/// An error kind that does not make readers try again.
fn readable(kind: io::ErrorKind) -> io::ErrorKind {
    match kind {
        io::ErrorKind::Interrupted => io::ErrorKind::Other,
        kind => kind,
    }
}

impl Read for Data<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if matches!(self.state, State::Waiting) {
            self.state = self.extract();
        }
        match &mut self.state {
            State::Open(file) => file.read(buf),
            State::Failed(kind, message) => Err(io::Error::new(*kind, message.clone())),
            // Not `Interrupted`, which readers take as "try again".
            State::Broken(err) => Err(io::Error::other(err.to_string())),
            State::Waiting => unreachable!("extracted above"),
        }
    }
}
