// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Changing archives with a plugin (upstream `TWcxArchiveCopyInOperation`
//! and `TWcxArchiveDeleteOperation`,
//! `doublecmd/src/filesources/wcxarchive/`).
//!
//! The plugin works on a copy, which replaces the archive only after its
//! listing showed that nothing else was changed (ADR-000069).

use std::{
    collections::HashSet,
    io,
    path::{MAIN_SEPARATOR_STR, Path, PathBuf},
    sync::Arc,
};

use dc_core::operation::{OpContext, OpError, Operation as _};
use dc_vfs_archive::{
    ArchiveBackend,
    backend::{Change, Extracted, Extraction, Packed, Packing, Removal},
    index::{Index, normalize},
    pack::{NewItem, PackPlan, Source, stage},
    replace::{Stamp, ensure_unchanged, resolve_link},
};

use crate::{
    abi::{E_EABORTED, E_SUCCESS, PK_PACK_ENCRYPT, PK_PACK_SAVE_PATHS},
    client::Session,
    contents::{Contents, Slot, kind},
    extract::WcxExtractOperation,
    meter::{Meter, OpCaller, Volumes, op_error},
    names,
    plugin::{PackerCaps, PluginError, WcxPlugin},
    prompts::{NoPrompts, PluginPrompts},
    snapshot::{Found, Key, Snapshot},
    staging::Staging,
    wire::{Header, Loaded, Pack, RawText},
};

/// A plugin as what reads or changes an archive, for the operations of
/// `dc-vfs-archive`: [`dc_vfs_archive::PackOperation::with_backend`],
/// [`dc_vfs_archive::DeleteInArchiveOperation::with_backend`] and those that
/// take an [`dc_vfs_archive::ArchiveAccess`].
#[derive(Clone)]
pub struct WcxBackend {
    plugin: WcxPlugin,
    prompts: Arc<dyn PluginPrompts>,
    encrypt: bool,
    single_file: bool,
}

impl WcxBackend {
    /// Works with `plugin`.
    pub fn new(plugin: WcxPlugin) -> Self {
        Self {
            plugin,
            prompts: Arc::new(NoPrompts),
            encrypt: false,
            single_file: false,
        }
    }

    /// Who answers the plugin's questions; default: nobody.
    pub fn with_prompts(mut self, prompts: Arc<dyn PluginPrompts>) -> Self {
        self.prompts = prompts;
        self
    }

    /// Whether to encrypt what is packed (`PK_PACK_ENCRYPT`); the plugin asks
    /// for the password. Default: no.
    pub fn with_encrypt(mut self, encrypt: bool) -> Self {
        self.encrypt = encrypt;
        self
    }

    /// Whether its archives hold one file only, whatever the plugin says:
    /// `zip.wcx` also writes gz and the like, but has one answer for all
    /// (`PK_CAPS_MULTIPLE` is configured per extension). Default: no.
    pub fn with_single_file(mut self, single_file: bool) -> Self {
        self.single_file = single_file;
        self
    }

    /// Starts the plugin to do `change` to `archive`, if it can.
    fn start<'a>(
        &'a self,
        ctx: &'a mut OpContext,
        archive: &'a Path,
        change: Change,
    ) -> Result<Run<'a>, OpError> {
        ctx.check()?;
        let io_error = |source| OpError::Io {
            path: archive.to_owned(),
            source,
        };
        let target = resolve_link(archive).map_err(io_error)?;
        let stamp = Stamp::of(&target).map_err(io_error)?;
        if stamp.is_none() && change == Change::Delete {
            return Err(io_error(io::ErrorKind::NotFound.into()));
        }
        if stamp.is_some() && !target.is_file() {
            return Err(io_error(io::Error::other("not a file")));
        }
        let mut caller = OpCaller {
            ctx,
            prompts: &*self.prompts,
            plugin: self.plugin.name(),
            meter: Meter::default(),
            volumes: Volumes::Refuse,
        };
        caller.meter.progress.current_from = archive.to_owned();
        let session =
            Session::start(&self.plugin, &mut caller).map_err(|err| op_error(archive, err))?;
        let run = Run {
            session,
            staging: None,
            caller,
            archive,
            target,
            stamp,
        };
        run.require(change)?;
        Ok(run)
    }
}

/// Files with the same source directory, for one `PackFiles`.
struct Group<'p> {
    base: &'p Path,
    items: Vec<&'p NewItem>,
}

fn groups(items: &[NewItem]) -> Vec<Group<'_>> {
    let mut groups: Vec<Group<'_>> = Vec::new();
    for item in items {
        match groups.iter_mut().find(|group| group.base == item.base) {
            Some(group) => group.items.push(item),
            None => groups.push(Group {
                base: &item.base,
                items: vec![item],
            }),
        }
    }
    groups
}

/// A plugin at work on an archive. The helper ends before the directory it
/// works in is removed: fields are dropped in this order.
struct Run<'a> {
    session: Session,
    staging: Option<Staging>,
    caller: OpCaller<'a>,
    /// As given by the user, for messages and as the name of the copy.
    archive: &'a Path,
    /// The file it is.
    target: PathBuf,
    stamp: Option<Stamp>,
}

impl Run<'_> {
    fn loaded(&self) -> (Loaded, PackerCaps) {
        let loaded = self.session.loaded();
        (loaded, PackerCaps::from_bits_retain(loaded.caps))
    }

    fn cannot(&self, what: &str) -> OpError {
        OpError::Invalid(format!("the plugin {} cannot {what}", self.caller.plugin))
    }

    /// An error unless the plugin says it can do this.
    fn require(&self, change: Change) -> Result<(), OpError> {
        let (loaded, caps) = self.loaded();
        match change {
            Change::Delete if !loaded.delete || !caps.contains(PackerCaps::DELETE) => {
                Err(self.cannot("delete from archives"))
            }
            Change::Pack if !loaded.pack => Err(self.cannot("pack files")),
            Change::Pack if self.stamp.is_some() && !caps.contains(PackerCaps::MODIFY) => {
                Err(self.cannot("change existing archives"))
            }
            Change::Pack if self.stamp.is_none() && !caps.contains(PackerCaps::NEW) => {
                Err(self.cannot("create archives"))
            }
            _ => Ok(()),
        }
    }

    /// What went wrong, with the archive's name instead of that of the copy.
    fn error(&self, err: PluginError) -> OpError {
        let copy = self.staging.as_ref().map(|s| s.copy.to_string_lossy());
        op_error(
            self.archive,
            match err {
                PluginError::Path { plugin, path } if Some(&*path) == copy.as_deref() => {
                    PluginError::Path {
                        plugin,
                        path: self.archive.display().to_string(),
                    }
                }
                err => err,
            },
        )
    }

    fn wrong(&self, reason: String) -> OpError {
        self.error(PluginError::Wrong {
            plugin: self.caller.plugin.clone(),
            reason,
        })
    }

    /// After a call: an error if it was cancelled, or if the plugin asked for
    /// another volume.
    fn check(&mut self) -> Result<(), OpError> {
        self.caller.ctx.check()?;
        if self.caller.volumes == Volumes::Refused {
            return Err(self.cannot("change archives of several volumes here"));
        }
        Ok(())
    }

    fn list(&mut self, archive: &Path) -> Result<Vec<Header>, OpError> {
        let headers = self.session.list(archive, &mut self.caller);
        self.check()?;
        headers.map_err(|err| self.error(err))
    }

    /// What the archive contains; nothing if there is none yet.
    fn list_archive(&mut self) -> Result<Vec<Header>, OpError> {
        match self.stamp {
            Some(_) => self.list(self.archive),
            None => Ok(Vec::new()),
        }
    }

    /// What the copy contains, without anything else the plugin left.
    fn list_copy(&mut self) -> Result<Vec<Header>, OpError> {
        let copy = match &self.staging {
            Some(staging) if staging.has_archive() => {
                staging.remove_others();
                staging.copy.clone()
            }
            _ => return Err(self.wrong("left no archive".into())),
        };
        self.list(&copy)
    }

    /// Makes the copy; where it is.
    fn stage(&mut self) -> Result<PathBuf, OpError> {
        let name = self.archive.file_name().unwrap_or_default();
        self.caller.report();
        let staging = Staging::new(self.caller.ctx, &self.target, name, self.stamp.clone())?;
        Ok(self.staging.insert(staging).copy.clone())
    }

    /// The result of a call that changes the copy. `false` if it failed and
    /// the plugin told the user already: those codes are negative
    /// (`ShowError`).
    fn result(&mut self, code: Result<i32, PluginError>) -> Result<bool, OpError> {
        let code = code.map_err(|err| self.error(err))?;
        self.check()?;
        match code {
            E_SUCCESS => Ok(true),
            E_EABORTED => Err(OpError::Aborted),
            code if code < 0 => Ok(false),
            code => Err(self.error(self.session.code(code))),
        }
    }

    /// Ends the plugin and lets `finish` put the result in place.
    fn commit(self, finish: impl FnOnce(Staging) -> io::Result<()>) -> Result<(), OpError> {
        let Self {
            session,
            staging,
            caller,
            archive,
            ..
        } = self;
        let error = |source| OpError::Io {
            path: archive.to_owned(),
            source,
        };
        caller.ctx.check()?;
        if let Some(staging) = staging {
            let checked = Stamp::of(&staging.copy).map_err(error)?;
            drop(session);
            // Nothing may change after it was checked.
            ensure_unchanged(&staging.copy, &checked).map_err(error)?;
            finish(staging).map_err(error)?;
        }
        let mut meter = caller.meter;
        meter.finish();
        caller.ctx.progress_now(&meter.progress);
        Ok(())
    }
}

/// `dir` (an index path) as the plugin takes it: as it writes it itself if
/// the name is not Unicode.
fn sub_path(dir: &str, contents: &Contents) -> Option<RawText> {
    if dir.is_empty() {
        return None;
    }
    let below = format!("{dir}/");
    let count = dir.split('/').count();
    let odd = contents
        .slots
        .iter()
        .filter(|(path, slot)| {
            !matches!(slot.raw, RawText::Text(_)) && (*path == dir || path.starts_with(&below))
        })
        .map(|(_, slot)| names::prefix(&slot.raw, count))
        .find(|raw| !matches!(raw, RawText::Text(_)));
    Some(odd.unwrap_or_else(|| RawText::Text(dir.replace('/', MAIN_SEPARATOR_STR))))
}

/// What to give `DeleteFiles` for the entries `gone` of an archive: names as
/// the plugin listed them, and for directories `dir/*.*`, which means
/// everything in them (`GetFileList`).
fn delete_names(
    gone: &HashSet<String>,
    index: &Index,
    entries: &[(&str, &Header)],
) -> Vec<RawText> {
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    for (path, header) in entries {
        // The topmost directory that goes, if it is in one.
        let top = path
            .match_indices('/')
            .map(|(at, _)| &path[..at])
            .chain([*path])
            .find(|dir| gone.contains(*dir) && index.is_dir(dir));
        let name = match top {
            Some(dir) => directory(&names::prefix(&header.name, dir.split('/').count()), header),
            None => names::trim(&header.name),
        };
        if seen.insert(name.clone()) {
            names.push(name);
        }
    }
    names
}

/// `dir/*.*`, with the separator that `header` uses.
fn directory(dir: &RawText, header: &Header) -> RawText {
    names::append(dir, &format!("{}*.*", names::separator(&header.name)))
}

impl ArchiveBackend for WcxBackend {
    fn check(&self, ctx: &mut OpContext, archive: &Path, change: Change) -> Result<(), OpError> {
        self.start(ctx, archive, change).map(drop)
    }

    fn extract(&self, ctx: &mut OpContext, what: Extraction<'_>) -> Result<Extracted, OpError> {
        let mut operation = WcxExtractOperation::new(
            self.plugin.clone(),
            what.archive.to_owned(),
            what.base,
            what.items.to_vec(),
            what.dest.to_owned(),
            what.options,
        )
        .with_prompts(self.prompts.clone());
        let complete = operation.run(ctx)?.complete;
        Ok(Extracted {
            complete,
            selected: operation.selected_files().clone(),
            written: operation.extracted().clone(),
        })
    }

    fn pack(&self, ctx: &mut OpContext, what: Packing<'_>) -> Result<Packed, OpError> {
        let mut run = self.start(ctx, what.archive, Change::Pack)?;
        let headers = run.list_archive()?;
        let contents = Contents::new(&headers);
        let plan = PackPlan::new(
            run.caller.ctx,
            what.archive,
            &contents.index,
            what.dest,
            what.sources,
            what.options.clone(),
        )?;
        let groups = groups(&plan.add);
        let caps = run.loaded().1;
        if self.single_file || !caps.contains(PackerCaps::MULTIPLE) {
            let others = contents.index.items().iter();
            let alone = plan.add.len() <= 1
                && plan.add.iter().all(|item| !item.is_dir())
                && others.into_iter().all(|i| plan.replaced.contains(&i.path));
            if !alone {
                return Err(run.cannot("put more than a single file into an archive"));
            }
        }
        if groups.len() > 1 && !caps.contains(PackerCaps::MODIFY) {
            return Err(run.cannot("pack files from several directories into a new archive"));
        }
        if plan.add.is_empty() {
            return Ok(Packed {
                complete: plan.complete,
                files: Vec::new(),
                unsure: false,
                dirs: plan.dirs,
            });
        }
        // Names relative to their group's directory, and in the archive.
        let sub_path = sub_path(what.dest, &contents);
        let mut stored: Vec<(&NewItem, RawText)> = Vec::new();
        let mut calls = Vec::new();
        for group in &groups {
            let mut names = Vec::new();
            for &item in &group.items {
                let rel = RawText::from_path(&item.below);
                let name = match &sub_path {
                    Some(dir) => names::join(dir, &rel),
                    None => Some(rel.clone()),
                };
                let Some(name) = name else {
                    return Err(run.error(PluginError::Path {
                        plugin: self.plugin.name(),
                        path: item.local.display().to_string(),
                    }));
                };
                stored.push((item, name));
                names.push(if item.is_dir() {
                    names::append(&rel, MAIN_SEPARATOR_STR)
                } else {
                    rel
                });
            }
            let weight = |item: &&NewItem| match item.source {
                Source::File(_) => item.entry.size,
                _ => 0,
            };
            calls.push((group, names, group.items.iter().map(weight).sum()));
        }
        for item in &plan.add {
            if matches!(item.source, Source::File(_)) {
                run.caller.meter.add(item.entry.size);
            }
        }
        run.caller.meter.progress.current_to = what.archive.to_owned();
        // Plugins read the names from the disk.
        let renamed = match (&what.options.rename, groups.first()) {
            (Some(_), Some(group)) => {
                let near = |dir: &Path| stage(&plan.add, dir);
                let made = near(group.base)
                    .or_else(|_| near(what.archive.parent().unwrap_or(Path::new("."))));
                Some(made.map_err(|source| OpError::Io {
                    path: group.base.to_owned(),
                    source,
                })?)
            }
            _ => None,
        };
        let copy = run.stage()?;
        for (group, names, weight) in calls {
            let base = renamed.as_ref().map_or(group.base, |tree| tree.path());
            let source = std::path::absolute(base).map_err(|source| OpError::Io {
                path: base.to_owned(),
                source,
            })?;
            let call = Pack {
                archive: RawText::from_path(&copy),
                sub_path: sub_path.clone(),
                source: RawText::from_path(&source.join("")),
                names,
                flags: PK_PACK_SAVE_PATHS | if self.encrypt { PK_PACK_ENCRYPT } else { 0 },
            };
            run.caller.meter.progress.current_from = source;
            run.caller.meter.begin_batch(weight);
            run.caller.report();
            let code = run.session.pack(call, &mut run.caller);
            if !run.result(code)? {
                return Ok(Packed::default());
            }
            run.caller.meter.end_batch();
        }
        let new_headers = run.list_copy()?;
        let (before, after) = (Snapshot::new(&headers), Snapshot::new(&new_headers));
        let replaced = keys(&headers, &contents, &plan.replaced);
        if let Some(reason) = before.lost(&after, &replaced) {
            return Err(run.wrong(reason));
        }
        let mut packed = Packed {
            complete: plan.complete,
            files: Vec::new(),
            unsure: false,
            dirs: plan.dirs.clone(),
        };
        let mut no_dirs = HashSet::new();
        for (item, name) in &stored {
            let found = after
                .find(item, name, stored.len() == 1, &before)
                .map_err(|reason| run.wrong(reason))?;
            if found == Found::NotDone {
                tracing::warn!(
                    plugin = self.plugin.name(),
                    name = name.display(),
                    "not stored by the plugin"
                );
                packed.complete = false;
            }
            match (found, item.is_dir()) {
                (Found::Safe, false) => packed.files.push(item.local.clone()),
                (_, false) => packed.unsure = true,
                (Found::Safe, true) => {}
                (_, true) => {
                    no_dirs.insert(&item.local);
                }
            }
        }
        packed.dirs.retain(|dir| !no_dirs.contains(dir));
        drop((before, after));
        run.commit(Staging::commit)?;
        Ok(packed)
    }

    fn delete(
        &self,
        ctx: &mut OpContext,
        archive: &Path,
        removal: Removal<'_>,
    ) -> Result<bool, OpError> {
        let mut run = self.start(ctx, archive, Change::Delete)?;
        let headers = run.list_archive()?;
        let contents = Contents::new(&headers);
        let (gone, complete) = match removal {
            Removal::Tree(_) => removal.resolve(&contents.index),
            Removal::Copied(paths) => {
                // Only the last of several entries of one name was copied,
                // and nothing says which one the plugin would delete.
                let mut seen = HashSet::new();
                let twice: HashSet<&String> = contents
                    .paths
                    .iter()
                    .flatten()
                    .filter(|path| !seen.insert(*path) && !contents.index.is_dir(path))
                    .collect();
                let once: Vec<String> = paths
                    .iter()
                    .filter(|path| !normalize(path).is_some_and(|path| twice.contains(&path)))
                    .cloned()
                    .collect();
                let (gone, all) = Removal::Copied(&once).resolve(&contents.index);
                (gone, all && once.len() == paths.len())
            }
        };
        let mut entries: Vec<(&str, &Header)> = Vec::new();
        for (path, header) in contents.paths.iter().zip(&headers) {
            if let Some(path) = path
                && gone.contains(path)
            {
                entries.push((path, header));
            }
        }
        if entries.is_empty() {
            return Ok(complete);
        }
        let mut weight = 0;
        for (_, header) in entries.iter().filter(|(_, h)| !is_dir(h)) {
            let size = Slot::new(0, header).weight;
            run.caller.meter.add(size);
            weight += size;
        }
        let mut names = delete_names(&gone, &contents.index, &entries);
        let keys = keys(&headers, &contents, &gone);
        let before = Snapshot::new(&headers);
        let mut left = entries.len();
        let copy = run.stage()?;
        loop {
            run.caller.meter.begin_batch(weight);
            run.caller.report();
            let code = run.session.delete(&copy, names, &mut run.caller);
            if !run.result(code)? {
                return Ok(false);
            }
            run.caller.meter.end_batch();
            if copy.symlink_metadata().is_err() {
                if entries.len() < headers.len() {
                    return Err(run.wrong("removed the whole archive".into()));
                }
                run.commit(Staging::commit_removal)?;
                return Ok(complete);
            }
            let headers = run.list_copy()?;
            let after = Snapshot::new(&headers);
            if let Some(reason) = before.lost(&after, &keys) {
                return Err(run.wrong(reason));
            }
            let still = after.those(&keys);
            let Some(first) = still.first() else { break };
            // Some plugins delete only one of several entries of a name, or
            // know a directory only by what is in it: what is left is named
            // one by one, as long as that helps.
            if still.len() >= left {
                let name = first.name.display();
                return Err(run.wrong(format!("did not delete {name}")));
            }
            left = still.len();
            weight = 0;
            names = still
                .iter()
                .map(|header| match is_dir(header) {
                    true => directory(&names::trim(&header.name), header),
                    false => names::trim(&header.name),
                })
                .collect();
        }
        run.commit(Staging::commit)?;
        Ok(complete)
    }
}

fn is_dir(header: &Header) -> bool {
    kind(header) == dc_core::entry::EntryKind::Dir
}

/// The keys of the entries with the index paths `paths`.
fn keys(headers: &[Header], contents: &Contents, paths: &HashSet<String>) -> HashSet<Key> {
    let named = contents.paths.iter().zip(headers);
    named
        .filter(|(path, _)| path.as_ref().is_some_and(|path| paths.contains(path)))
        .map(|(_, header)| Key::new(&header.name))
        .collect()
}
