// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Copying files into a plugin, and copying and moving within one. What is
//! written there is in the plugin's hands; we decide what may be replaced,
//! and check the result before a source is deleted.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use dc_core::{entry::EntryKind, operation::OpError};
use dc_vfs_archive::replace::Stamp;

use crate::{
    meter::op_error,
    wfx::{
        abi::{FS_COPYFLAGS_OVERWRITE, FS_FILE_EXISTS, FS_FILE_EXISTSRESUMEALLOWED, FS_FILE_OK},
        engine::{Engine, Way},
        entry::{Remote, windows_time, wire_path},
        transfer::{Item, Job, Sent},
        wire::{WfxCall, WfxReply},
    },
    wire::RawText,
};

/// How many names a plugin may say are taken, in a row.
const MAX_TRIES: usize = 100;

/// A file copied in that a move shall delete.
struct Upload {
    source: PathBuf,
    rel: PathBuf,
    /// As it was before the plugin read it.
    stamp: Stamp,
    size: u64,
}

/// Those files by the folder and name they went to.
#[derive(Default)]
pub struct Uploads(BTreeMap<PathBuf, BTreeMap<PathBuf, Upload>>);

impl Uploads {
    /// The one it replaces.
    fn insert(&mut self, target: PathBuf, upload: Upload) -> Option<Upload> {
        let parent = target.parent().unwrap_or(&target).to_owned();
        self.0.entry(parent).or_default().insert(target, upload)
    }
}

impl Engine<'_> {
    pub fn upload(
        &mut self,
        job: &Job,
        item: &Item,
        source: &Path,
        target: PathBuf,
        uploads: &mut Uploads,
    ) -> Result<Sent, OpError> {
        let before = self.attempt(source, "read", |_| {
            let metadata = fs::metadata(source)?;
            Ok((Stamp::from_metadata(&metadata), metadata.len()))
        })?;
        let Some((stamp, size)) = before else {
            return Ok(Sent::Skipped);
        };
        let local = std::path::absolute(source).map_err(|err| op_error(source, err.into()))?;
        let local = RawText::from_path(&local);
        let put = |target: &Path, overwrite: bool| WfxCall::Put {
            local: local.clone(),
            remote: wire_path(target),
            flags: if overwrite { FS_COPYFLAGS_OVERWRITE } else { 0 },
        };
        let Some((target, replaced)) = self.send(source, item, target, "copy files in", &put)?
        else {
            return Ok(Sent::Skipped);
        };
        // Before the time is set, which would look like a change.
        let written = match replaced {
            Some(old) if job.move_ => self.is_rewritten(&target, &old, size)?,
            _ => true,
        };
        if self.options.attributes.times
            && self.info.set_time
            && let Some(modified) = item.remote.entry.modified.and_then(windows_time)
        {
            let call = WfxCall::SetTime {
                path: wire_path(&target),
                modified,
            };
            if let Err(err) = self.call_done(call, "set the time") {
                self.caller.ctx.check()?;
                tracing::debug!(path = %target.display(), "time not set: {err}");
            }
        }
        if !job.move_ {
            return Ok(Sent::Copied);
        }
        if !written || self.info.links_to_local_files || self.is_same_file(&target, source)? {
            return Ok(Sent::Copied);
        }
        let upload = Upload {
            source: source.to_owned(),
            rel: item.rel.clone(),
            stamp,
            size,
        };
        if let Some(replaced) = uploads.insert(target, upload) {
            self.complete = false;
            self.keep(&replaced.rel);
        }
        // To be deleted at the end.
        Ok(Sent::Safe)
    }

    /// Whether the plugin really replaced `old` by a file of `size` bytes: if
    /// the old one was as large, only another time shows it.
    fn is_rewritten(&mut self, target: &Path, old: &Remote, size: u64) -> Result<bool, OpError> {
        if old.size.is_some_and(|old| old != size) {
            return Ok(true);
        }
        let show = self.show(target);
        let now = self.attempt(&show, "read", |e| e.look_again(target))?;
        let modified = now.flatten().and_then(|now| now.entry.modified);
        let written = modified.is_some() && modified != old.entry.modified;
        if !written {
            tracing::info!(path = %show.display(), "not known to be replaced: source kept");
        }
        Ok(written)
    }

    /// Deletes the local files of a move that are in the plugin now, by a
    /// new listing, and did not change since.
    pub fn finish_uploads(&mut self, uploads: Uploads) -> Result<(), OpError> {
        for (dir, files) in uploads.0 {
            let show = self.show(&dir);
            let listed = self.attempt(&show, "read", |e| {
                let mut sizes = BTreeMap::new();
                for remote in e.list(&dir)?.entries {
                    if remote.entry.kind == EntryKind::File {
                        sizes.insert(remote.entry.name, remote.size);
                    }
                }
                Ok(sizes)
            })?;
            let listed = listed.unwrap_or_default();
            for (target, upload) in files {
                self.caller.ctx.check()?;
                let size = target.file_name().and_then(|name| listed.get(name));
                let source = &upload.source;
                let arrived = size == Some(&Some(upload.size));
                let unchanged =
                    || matches!(Stamp::of(source), Ok(Some(now)) if now == upload.stamp);
                let deleted = if arrived && unchanged() {
                    self.attempt(source, "delete", |_| Ok(fs::remove_file(source)?))?
                } else {
                    tracing::info!(path = %source.display(), "not seen at its target: kept");
                    None
                };
                if deleted.is_some() {
                    let delete = dc_core::journal::Action::Delete;
                    self.caller.ctx.done(delete, source, None);
                } else {
                    self.complete = false;
                    self.keep(&upload.rel);
                }
            }
        }
        Ok(())
    }

    /// Copies or moves one entry within the plugin: a file, a link, or a
    /// folder as a whole.
    pub fn copy_move(
        &mut self,
        job: &Job,
        item: &Item,
        source: &Path,
        mut target: PathBuf,
    ) -> Result<Sent, OpError> {
        let show = self.show(source);
        let is_dir = item.remote.is_dir();
        if source == target && !self.beside(job, &show, is_dir, &mut target)? {
            return Ok(Sent::Skipped);
        }
        let move_ = job.move_;
        let ren_mov = |target: &Path, overwrite: bool| WfxCall::RenMov {
            from: wire_path(source),
            to: wire_path(target),
            move_,
            overwrite,
            info: item.remote.info,
        };
        let what = if move_ { "move files" } else { "copy files" };
        if self.send(&show, item, target, what, &ren_mov)?.is_none() {
            return Ok(Sent::Skipped);
        }
        if move_ {
            self.put(source, None);
        }
        Ok(Sent::Safe)
    }

    /// Makes `call` for a free target, or one that may be replaced; where it
    /// went, and what was replaced there. What the plugin says is taken counts as much as the listing.
    fn send(
        &mut self,
        show: &Path,
        item: &Item,
        mut target: PathBuf,
        what: &'static str,
        call: &dyn Fn(&Path, bool) -> WfxCall,
    ) -> Result<Option<(PathBuf, Option<Remote>)>, OpError> {
        let entry = &item.remote.entry;
        let mut tries = 0;
        loop {
            let overwrite = match self.clear_the_way(show, entry, &mut target, false, false)? {
                Way::Free => false,
                Way::Replace => true,
                Way::Merge | Way::Skip => return Ok(None),
            };
            let replaced = if overwrite {
                match self.attempt(show, "read", |e| e.look(&target))? {
                    Some(replaced) => replaced,
                    None => return Ok(None),
                }
            } else {
                None
            };
            self.caller.meter.progress.current_to = self.show(&target);
            let name = target.file_name().unwrap_or_default().to_owned();
            let sent = self.attempt(show, "copy", |e| {
                let (reply, error) = match e.call(call(&target, overwrite)) {
                    Ok(reply) => reply,
                    Err(err) => {
                        e.forget(&target);
                        return Err(err);
                    }
                };
                match reply {
                    WfxReply::Code(FS_FILE_OK) => Ok(true),
                    WfxReply::Code(FS_FILE_EXISTS | FS_FILE_EXISTSRESUMEALLOWED)
                        if !overwrite && tries < MAX_TRIES =>
                    {
                        tries += 1;
                        Ok(false)
                    }
                    WfxReply::Code(code) => {
                        // It may have left something.
                        e.forget(&target);
                        Err(e.code_error(code, error))
                    }
                    WfxReply::Missing => Err(e.session.missing(what)),
                    _ => Err(e.session.unexpected()),
                }
            })?;
            match sent {
                None => return Ok(None),
                Some(true) => {
                    let remote = Remote {
                        entry: dc_core::entry::FileEntry {
                            name,
                            ..entry.clone()
                        },
                        ..item.remote.clone()
                    };
                    self.put(&target, Some(remote));
                    self.written.insert(target.clone());
                    return Ok(Some((target, replaced)));
                }
                // The listing did not show it. Ask as if it had.
                Some(false) => match self.attempt(show, "read", |e| e.look_again(&target))? {
                    None => return Ok(None),
                    Some(Some(_)) => {}
                    Some(None) => {
                        let remote = Remote::made(&name, EntryKind::File, None);
                        self.put(&target, Some(remote));
                    }
                },
            }
        }
    }
}
