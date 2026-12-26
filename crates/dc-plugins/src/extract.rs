// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Copying entries out of an archive with a plugin (upstream
//! `TWcxArchiveCopyOutOperation`,
//! `doublecmd/src/filesources/wcxarchive/uwcxarchivecopyoutoperation.pas`).
//! The counterpart of [`dc_vfs_archive::ExtractOperation`].
//!
//! The app makes the directories and clears the way; the plugin writes one
//! file at a time to its final path. Some plugins (Double Commander's own
//! for 7-Zip) only note what is wanted and write everything when the archive
//! is closed, so a missing file counts as an error only after that; upstream
//! looks at the files then as well.

use dc_core::journal::{Action, Area};
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use dc_core::{
    entry::{EntryKind, FileEntry},
    operation::{OpContext, OpError, OpOutcome, Operation},
};
use dc_vfs_archive::{
    ExtractOptions, Item,
    index::relative,
    place::{Destination, entry_target, set_dir_times, set_properties},
};

use crate::{
    abi::{E_EABORTED, E_END_ARCHIVE, E_SUCCESS},
    client::{Advanced, Caller, Session, Waiter},
    contents::{Contents, Slot},
    meter::{Meter, OpCaller, Volumes, op_error},
    plugin::{PluginError, WcxPlugin},
    prompts::{NoPrompts, PluginPrompts},
    wire::{Process, RawText},
};

/// An entry the plugin has not written yet, although it reported success.
struct Late {
    path: String,
    entry: FileEntry,
    source: PathBuf,
    target: PathBuf,
    weight: u64,
}

/// Extracts entries to a local directory.
pub struct WcxExtractOperation {
    plugin: WcxPlugin,
    archive: PathBuf,
    base: String,
    items: Vec<String>,
    dest: PathBuf,
    options: ExtractOptions,
    prompts: Arc<dyn PluginPrompts>,
    selected_files: HashSet<String>,
    extracted: HashMap<String, PathBuf>,
}

/// Goes through the open archive to the entries in `wanted`, which are in
/// archive order.
///
/// Positions are those of the listing. Should the plugin give the entries in
/// another order this time, their names decide from there on.
pub(crate) struct Walk<'w> {
    wanted: &'w [(&'w Item, &'w Slot)],
    done: Vec<bool>,
    /// How many are not done.
    pub(crate) missing: usize,
    /// The next one by position; `None` once positions are off.
    next: Option<usize>,
    /// How many headers were read.
    read: u64,
}

pub(crate) enum Found {
    /// This one of `wanted` is the current entry.
    Entry(usize),
    /// An entry on the way could not be skipped; go on if that is fine.
    SkipFailed(i32),
    /// No more entries, with the plugin's code; `missing` ones were not
    /// found.
    End(i32),
}

impl<'w> Walk<'w> {
    pub(crate) fn new(wanted: &'w [(&'w Item, &'w Slot)]) -> Self {
        Self {
            wanted,
            done: vec![false; wanted.len()],
            missing: wanted.len(),
            next: Some(0),
            read: 0,
        }
    }

    fn by_name(&self, name: &RawText) -> Option<usize> {
        (0..self.wanted.len()).find(|&i| !self.done[i] && self.wanted[i].1.raw == *name)
    }

    pub(crate) fn next(
        &mut self,
        session: &mut Session,
        caller: &mut dyn Caller,
    ) -> Result<Found, PluginError> {
        while self.missing > 0 {
            let to = match self.next {
                // Skipping over an error may have passed it.
                Some(i) if i < self.wanted.len() => self.wanted[i].1.position.max(self.read),
                Some(_) => break,
                None => self.read,
            };
            match session.advance(to, caller)? {
                Advanced::Entry { position, name } => {
                    self.read = position + 1;
                    let found = match self.next {
                        Some(i) if self.wanted[i].1.raw == name => {
                            self.next = Some(i + 1);
                            Some(i)
                        }
                        Some(_) => {
                            tracing::warn!(name = name.display(), "entries in another order");
                            self.next = None;
                            self.by_name(&name)
                        }
                        None => self.by_name(&name),
                    };
                    if let Some(i) = found {
                        self.done[i] = true;
                        self.missing -= 1;
                        return Ok(Found::Entry(i));
                    }
                }
                Advanced::SkipFailed { position, code } => {
                    self.read = position + 1;
                    return Ok(Found::SkipFailed(code));
                }
                Advanced::End { code } => return Ok(Found::End(code)),
            }
        }
        Ok(Found::End(E_END_ARCHIVE))
    }
}

/// The entries of `contents` that `choose` accepts and the plugin has to
/// write, in archive order.
fn wanted(contents: &Contents, choose: impl Fn(&Item) -> bool) -> Vec<(&Item, &Slot)> {
    let mut wanted: Vec<_> = contents
        .index
        .items()
        .iter()
        .filter(|item| item.entry.kind != EntryKind::Dir && choose(item))
        .filter_map(|item| Some((item, contents.slots.get(&item.path)?)))
        .collect();
    wanted.sort_by_key(|(_, slot)| slot.position);
    wanted
}

/// Removes what a plugin left of a file it did not finish.
fn remove_partial(target: &Path) {
    if let Ok(metadata) = fs::symlink_metadata(target)
        && !metadata.is_dir()
        && let Err(err) = fs::remove_file(target)
    {
        tracing::warn!(path = %target.display(), "remove partial file: {err}");
    }
}

/// After the plugin wrote `target`: sets what the archive says about it.
/// `false` if there is no file or link.
fn finish(entry: &FileEntry, target: &Path) -> bool {
    match fs::symlink_metadata(target) {
        // A link the plugin made must not be followed.
        Ok(metadata) if metadata.is_file() => {
            set_properties(entry, target);
            true
        }
        Ok(metadata) => metadata.file_type().is_symlink(),
        Err(_) => false,
    }
}

impl WcxExtractOperation {
    /// Extracts `items` of `archive` into `dest`, relative to `base`, as
    /// [`dc_vfs_archive::ExtractOperation::new`].
    pub fn new(
        plugin: WcxPlugin,
        archive: PathBuf,
        base: &str,
        items: Vec<String>,
        dest: PathBuf,
        options: ExtractOptions,
    ) -> Self {
        Self {
            plugin,
            archive,
            base: base.to_owned(),
            items,
            dest,
            options,
            prompts: Arc::new(NoPrompts),
            selected_files: HashSet::new(),
            extracted: HashMap::new(),
        }
    }

    /// Who answers the plugin's questions; default: nobody.
    pub fn with_prompts(mut self, prompts: Arc<dyn PluginPrompts>) -> Self {
        self.prompts = prompts;
        self
    }

    /// After a run: the selected entries that are not directories, by
    /// archive path.
    pub fn selected_files(&self) -> &HashSet<String> {
        &self.selected_files
    }

    /// After a run, also a failed one: the entries written to disk, by
    /// archive path, with where they went.
    pub fn extracted(&self) -> &HashMap<String, PathBuf> {
        &self.extracted
    }

    /// Has the plugin extract the current entry; one that is not there after
    /// that is given back.
    fn extract(
        &mut self,
        session: &mut Session,
        caller: &mut OpCaller<'_>,
        dest: &mut Destination,
        (item, slot): (&Item, &Slot),
    ) -> Result<Option<Late>, OpError> {
        if item.entry.kind == EntryKind::Special {
            tracing::debug!(path = item.path, "special file not extracted");
            dest.complete = false;
            return Ok(None);
        }
        let source = self.archive.join(&item.path);
        let rel = relative(&self.base, &item.path);
        let Some(target) = dest.make_room(caller.ctx, &source, &item.entry, rel)? else {
            return Ok(None);
        };
        caller.meter.progress.current_to = target.clone();
        caller.report();
        let code = match session.process(Process::Extract, Some(&target), caller) {
            Ok(code) => code,
            Err(err @ PluginError::Path { .. }) => {
                dest.ask(caller.ctx, &target, "extract", &err.into())?;
                return Ok(None);
            }
            Err(err) => {
                // The helper is gone, so nothing writes to it any more.
                remove_partial(&target);
                return Err(op_error(&self.archive, err));
            }
        };
        match code {
            E_SUCCESS if finish(&item.entry, &target) => {
                caller.ctx.done(Action::Extract, &source, Some(&target));
                self.extracted.insert(item.path.clone(), target);
                Ok(None)
            }
            E_SUCCESS => Ok(Some(Late {
                path: item.path.clone(),
                entry: item.entry.clone(),
                source,
                target,
                weight: slot.weight,
            })),
            E_EABORTED => {
                remove_partial(&target);
                Err(OpError::Aborted)
            }
            code => {
                remove_partial(&target);
                caller.ctx.check()?;
                failed(session, caller, dest, &target, code)?;
                Ok(None)
            }
        }
    }

    /// Closes the archive, and looks at what the plugin wrote only then.
    fn close(
        &mut self,
        session: &mut Session,
        caller: &mut OpCaller<'_>,
        dest: &mut Destination,
        late: Vec<Late>,
    ) -> Result<(), OpError> {
        if late.is_empty() {
            // Everything is written; upstream ignores this result, too.
            if let Err(err) = session.close(caller) {
                tracing::warn!("close archive: {err}");
            }
            return Ok(());
        }
        let weight = late.iter().map(|file| file.weight).sum();
        caller.meter.progress.current_from = self.archive.clone();
        caller.meter.begin_batch(weight);
        caller.report();
        let closed = session.close(caller);
        if closed.is_err() || caller.ctx.check().is_err() {
            // Which of them are whole nobody knows.
            for file in &late {
                remove_partial(&file.target);
            }
            caller.ctx.check()?;
            closed.map_err(|err| op_error(&self.archive, err))?;
        }
        caller.meter.end_batch();
        for file in late {
            caller.meter.progress.done_files += 1;
            if finish(&file.entry, &file.target) {
                caller
                    .ctx
                    .done(Action::Extract, &file.source, Some(&file.target));
                self.extracted.insert(file.path, file.target);
            } else {
                let err = io::Error::other(format!("{} wrote no file", self.plugin.name()));
                dest.ask(caller.ctx, &file.target, "extract", &err)?;
            }
        }
        caller.report();
        Ok(())
    }
}

/// Asks about an error code, unless the plugin told the user already: those
/// codes are negative (`ShowError`).
fn failed(
    session: &Session,
    caller: &mut OpCaller<'_>,
    dest: &mut Destination,
    path: &Path,
    code: i32,
) -> Result<(), OpError> {
    if code < 0 {
        dest.complete = false;
        return Ok(());
    }
    dest.ask(caller.ctx, path, "extract", &session.code(code).into())
}

impl Operation for WcxExtractOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.set_area(Area::Archives);
        self.selected_files.clear();
        self.extracted.clear();
        ctx.check()?;
        let prompts = self.prompts.clone();
        let archive = self.archive.clone();
        let error = |err| op_error(&archive, err);
        let mut caller = OpCaller {
            ctx,
            prompts: &*prompts,
            plugin: self.plugin.name(),
            meter: Meter::default(),
            volumes: Volumes::Ask,
        };
        caller.meter.progress.current_from = archive.clone();
        let mut session = Session::start(&self.plugin, &mut caller).map_err(error)?;
        let headers = session.list(&archive, &mut caller).map_err(error)?;
        let contents = Contents::new(&headers);
        drop(headers);
        let items = if self.items.is_empty() {
            vec![self.base.clone()]
        } else {
            self.items.clone()
        };
        let mut selected = contents.index.expand(&items);
        selected.remove(""); // the root itself is not an entry
        let wanted = wanted(&contents, |item| selected.contains(&item.path));
        for (item, slot) in &wanted {
            self.selected_files.insert(item.path.clone());
            caller.meter.add(slot.weight);
        }
        let mut dest = Destination::new(&self.dest, self.options.clone());
        // Directories first, so that empty ones are extracted too; their
        // times are set at the end.
        let mut dirs: Vec<(PathBuf, Option<SystemTime>)> = Vec::new();
        for item in contents.index.items() {
            if item.entry.kind == EntryKind::Dir && selected.contains(&item.path) {
                let rel = relative(&self.base, &item.path);
                if let Some(target) = dest.make_dir(caller.ctx, rel)? {
                    dirs.push((target, item.entry.modified));
                }
            }
        }
        if !wanted.is_empty() {
            session.open(&archive, &mut caller).map_err(error)?;
            let mut walk = Walk::new(&wanted);
            let mut late = Vec::new();
            loop {
                caller.ctx.check()?;
                match walk.next(&mut session, &mut caller).map_err(error)? {
                    Found::Entry(i) => {
                        let (item, slot) = wanted[i];
                        caller.meter.begin(slot.weight);
                        caller.meter.progress.current_from = archive.join(&item.path);
                        match self.extract(&mut session, &mut caller, &mut dest, wanted[i])? {
                            Some(file) => late.push(file),
                            None => caller.meter.end(),
                        }
                        caller.report();
                    }
                    Found::SkipFailed(code) => {
                        caller.ctx.check()?;
                        failed(&session, &mut caller, &mut dest, &archive, code)?;
                    }
                    Found::End(code) => {
                        caller.ctx.check()?;
                        if walk.missing > 0 {
                            let err = match code {
                                E_END_ARCHIVE => io::Error::other("not all entries were found"),
                                code => session.code(code).into(),
                            };
                            dest.ask(caller.ctx, &archive, "read", &err)?;
                        }
                        break;
                    }
                }
            }
            self.close(&mut session, &mut caller, &mut dest, late)?;
        }
        drop(session);
        set_dir_times(dirs);
        caller.ctx.progress_now(&caller.meter.progress);
        Ok(OpOutcome {
            complete: dest.complete,
        })
    }
}

/// Writes the entry `path` of `archive` (a file, link or directory with its
/// contents) at exactly `dest`, which must not exist yet: the counterpart of
/// [`dc_vfs_archive::extract_entry`] for file promises. No questions, also
/// none of the plugin's; the first error ends it. A cancelled run ends with
/// an `Interrupted` error; a cancelled or failed run leaves the partial
/// result for the caller to remove.
pub fn extract_entry(
    plugin: &WcxPlugin,
    archive: &Path,
    path: &str,
    dest: &Path,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<()> {
    let caller = &mut Waiter(cancelled);
    let mut session = Session::start(plugin, caller)?;
    let headers = session.list(archive, caller)?;
    let contents = Contents::new(&headers);
    let Some(root) = contents.index.get(path) else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{path}: not in the archive"),
        ));
    };
    let prefix = format!("{path}/");
    let inside = |item: &Item| item.path == path || item.path.starts_with(&prefix);
    let mut dirs = Vec::new();
    if root.entry.kind == EntryKind::Dir {
        fs::create_dir_all(dest)?;
        for item in contents.index.items() {
            if item.entry.kind == EntryKind::Dir && inside(item) {
                let target = entry_target(dest, path, &item.path)?;
                fs::create_dir_all(&target)?;
                dirs.push((target, item.entry.modified));
            }
        }
    }
    let wanted = wanted(&contents, inside);
    if !wanted.is_empty() {
        session.open(archive, caller)?;
        let mut walk = Walk::new(&wanted);
        let mut late: Vec<(&Item, PathBuf)> = Vec::new();
        loop {
            if cancelled() {
                return Err(PluginError::Cancelled.into());
            }
            match walk.next(&mut session, caller)? {
                Found::Entry(i) => {
                    let item = wanted[i].0;
                    if item.entry.kind == EntryKind::Special {
                        continue;
                    }
                    let target = entry_target(dest, path, &item.path)?;
                    if fs::symlink_metadata(&target).is_ok() {
                        return Err(io::ErrorKind::AlreadyExists.into());
                    }
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    match session.process(Process::Extract, Some(&target), caller)? {
                        E_SUCCESS if finish(&item.entry, &target) => {}
                        E_SUCCESS => late.push((item, target)),
                        E_EABORTED => return Err(PluginError::Cancelled.into()),
                        code => return Err(session.code(code).into()),
                    }
                }
                Found::SkipFailed(code) => return Err(session.code(code).into()),
                Found::End(_) if cancelled() => return Err(PluginError::Cancelled.into()),
                Found::End(code) if walk.missing > 0 => {
                    return Err(session.code(code).into());
                }
                Found::End(_) => break,
            }
        }
        match session.close(caller) {
            Err(err) if !late.is_empty() => return Err(err.into()),
            Err(err) => tracing::warn!("close archive: {err}"),
            Ok(()) => {}
        }
        if !late.is_empty() && cancelled() {
            return Err(PluginError::Cancelled.into());
        }
        for (item, target) in late {
            if !finish(&item.entry, &target) {
                return Err(io::Error::other(format!(
                    "{} wrote no file for {}",
                    plugin.name(),
                    item.path
                )));
            }
        }
    }
    drop(session);
    set_dir_times(dirs);
    Ok(())
}
