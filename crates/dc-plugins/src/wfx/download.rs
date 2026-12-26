// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Copying a file out of a plugin. It goes into a private directory beside
//! its target first, and is put there only when it is complete.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use dc_core::{entry::FileEntry, operation::OpError};
use dc_vfs_archive::{place::set_properties, replace::sync_parent};

use crate::{
    plugin::PluginError,
    staging::PrivateDir,
    wfx::{
        abi::FS_FILE_OK,
        engine::{Engine, Way, local_stamp},
        entry::wire_path,
        transfer::{Item, Job, Sent},
        wire::{WfxCall, WfxReply},
    },
};

impl Engine<'_> {
    pub fn download(
        &mut self,
        job: &Job,
        item: &Item,
        source: &Path,
        mut target: PathBuf,
    ) -> Result<Sent, OpError> {
        let show = self.show(source);
        let entry = &item.remote.entry;
        if !self.is_free(&show, entry, &mut target)? {
            return Ok(Sent::Skipped);
        }
        let parent = target.parent().unwrap_or(&target).to_owned();
        let Some(dir) = self.attempt(&parent, "write", |_| Ok(PrivateDir::new(&parent)?))? else {
            return Ok(Sent::Skipped);
        };
        let part = dir.path.join(target.file_name().unwrap_or_default());
        let Some(verified) = self.attempt(&show, "read", |e| e.fetch(item, source, &part))? else {
            return Ok(Sent::Skipped);
        };
        self.set_attributes(entry, &part);
        loop {
            // Someone else may have put or changed a file there meanwhile.
            let now = self.attempt(&target, "read", |_| Ok(local_stamp(&target)?))?;
            match now {
                None => return Ok(Sent::Skipped),
                Some(now) if now == self.seen => {}
                Some(_) => {
                    if !self.is_free(&show, entry, &mut target)? {
                        return Ok(Sent::Skipped);
                    }
                    continue;
                }
            }
            break;
        }
        let away = self.away.take();
        let placed = self.attempt(&target, "write", |_| {
            Ok(place(&part, &target, away.as_deref(), job.move_)?)
        })?;
        if placed.is_none() {
            return Ok(Sent::Skipped);
        }
        self.written.insert(target.clone());
        // It may have got another name.
        self.caller.meter.progress.current_to = target.clone();
        // Before a move deletes the source.
        let safe = job.move_
            && verified
            && !self.info.links_to_local_files
            && !self.is_same_file(source, &target)?;
        if job.move_ && !safe {
            tracing::info!(path = %show.display(), "copied, but not known to be complete: kept");
        }
        Ok(if safe { Sent::Safe } else { Sent::Copied })
    }

    fn is_free(
        &mut self,
        show: &Path,
        entry: &FileEntry,
        target: &mut PathBuf,
    ) -> Result<bool, OpError> {
        let way = self.clear_the_way(show, entry, target, true, false)?;
        Ok(matches!(way, Way::Free | Way::Replace))
    }

    /// Has the plugin write the file to `part` and checks that it did.
    /// Whether it is as large as the plugin says; `false` if that is not
    /// known.
    fn fetch(&mut self, item: &Item, source: &Path, part: &Path) -> Result<bool, PluginError> {
        // From a try before.
        match fs::remove_file(part) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err.into()),
            _ => {}
        }
        let (reply, error) = self.call(WfxCall::Get {
            remote: wire_path(source),
            local: crate::wire::RawText::from_path(&std::path::absolute(part)?),
            flags: 0,
            info: item.remote.info,
        })?;
        match reply {
            WfxReply::Code(FS_FILE_OK) => {}
            WfxReply::Code(code) => return Err(self.code_error(code, error)),
            WfxReply::Missing => return Err(self.session.missing("copy files out")),
            _ => return Err(self.session.unexpected()),
        }
        let size = match fs::symlink_metadata(part) {
            Ok(metadata) if metadata.is_file() => metadata.len(),
            _ => {
                let message = "the plugin reported success, but there is no file";
                return Err(self.session.failed(None, message));
            }
        };
        match item.remote.size {
            None => Ok(false),
            Some(listed) if listed == size => Ok(true),
            // Some plugins do not know better than 0.
            Some(0) => Ok(false),
            Some(listed) => {
                // Perhaps it changed since it was listed.
                let now = self.look_again(source)?.and_then(|remote| remote.size);
                if now == Some(size) {
                    return Ok(true);
                }
                let message = format!("the file is not complete: {size} bytes instead of {listed}");
                let kind = io::ErrorKind::UnexpectedEof;
                Err(self.session.failure(None, &message, kind))
            }
        }
    }

    fn set_attributes(&self, entry: &FileEntry, part: &Path) {
        let attributes = &self.options.attributes;
        let entry = FileEntry {
            modified: entry.modified.filter(|_| attributes.times),
            // Never set-user-id and the like from a plugin.
            mode: entry
                .mode
                .map(|mode| mode & 0o777)
                .filter(|_| attributes.mode),
            ..entry.clone()
        };
        set_properties(&entry, part);
    }
}

/// Renames the finished `part` to `target`, after giving what is there the
/// name `away`. `sync`: its source will be deleted.
fn place(part: &Path, target: &Path, away: Option<&Path>, sync: bool) -> io::Result<()> {
    if sync {
        // Windows only writes a file to disk that is open for writing.
        fs::File::options()
            .read(true)
            .write(cfg!(windows))
            .open(part)?
            .sync_all()?;
    }
    if let Some(away) = away {
        if fs::symlink_metadata(away).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(target, away)?;
    }
    if let Err(err) = fs::rename(part, target) {
        if let Some(away) = away {
            fs::rename(away, target)?;
        }
        return Err(err);
    }
    if sync {
        sync_parent(target);
    }
    Ok(())
}
