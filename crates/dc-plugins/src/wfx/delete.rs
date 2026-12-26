// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Deleting in a plugin and making folders (upstream
//! `uwfxplugindeleteoperation.pas`, `uwfxplugincreatedirectoryoperation.pas`
//! in `doublecmd/src/filesources/wfxplugin/`).

use dc_core::journal::Action;
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

use dc_core::operation::{OpContext, OpError, OpOutcome, Operation};
use dc_vfs_local::CopyOptions;

use crate::{
    meter::op_error,
    wfx::{
        abi::{FS_STATUS_OP_DELETE, FS_STATUS_OP_MKDIR},
        engine,
        entry::normalize,
        session::WfxSession,
        transfer::{Links, check_names},
    },
};

/// Deletes entries of a plugin; there is no trash.
pub struct WfxDeleteOperation {
    session: WfxSession,
    dir: PathBuf,
    names: Vec<OsString>,
}

impl WfxDeleteOperation {
    /// Deletes `names` of `dir` (relative paths in a flat view), folders with
    /// their contents. Links are deleted, not what they point to.
    pub fn new(session: WfxSession, dir: &Path, names: Vec<OsString>) -> Self {
        Self {
            session,
            dir: normalize(dir),
            names,
        }
    }
}

impl Operation for WfxDeleteOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        check_names(&self.names)?;
        let options = CopyOptions::default();
        let (session, dir) = (&self.session, &self.dir);
        engine::run(session, ctx, dir, FS_STATUS_OP_DELETE, &options, |e| {
            let items = e.collect(dir, &self.names, false, Links::Keep)?;
            for _ in &items {
                e.caller.meter.add(0);
            }
            for item in items.iter().rev() {
                let path = dir.join(&item.rel);
                let show = e.show(&path);
                e.caller.meter.begin(0);
                e.caller.meter.progress.current_from = show.clone();
                e.caller.report();
                let deleted = if !item.remote.is_dir() {
                    e.attempt(&show, "delete", |e| e.delete_file(&path))?
                } else if e.kept.contains(&item.rel) {
                    // Something in it was skipped.
                    None
                } else {
                    e.attempt(&show, "delete", |e| e.remove_dir(&path))?
                };
                if deleted.is_none() {
                    e.keep(&item.rel);
                } else {
                    let action = match item.remote.is_dir() {
                        true => Action::RemoveDir,
                        false => Action::Delete,
                    };
                    e.caller.ctx.done(action, &show, None);
                }
                e.caller.meter.end();
            }
            Ok(())
        })
    }
}

/// Creates a folder in a plugin, with the missing ones above it.
pub struct WfxMakeDirOperation {
    session: WfxSession,
    path: PathBuf,
}

impl WfxMakeDirOperation {
    /// Creates `path`.
    pub fn new(session: WfxSession, path: &Path) -> Self {
        Self {
            session,
            path: normalize(path),
        }
    }
}

impl Operation for WfxMakeDirOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        let (session, path) = (&self.session, &*self.path);
        let options = CopyOptions::default();
        let parent = path.parent().unwrap_or(path);
        engine::run(session, ctx, parent, FS_STATUS_OP_MKDIR, &options, |e| {
            let failed = |path: &Path, err| op_error(&session.plugin().show(path), err);
            let mut missing = Vec::new();
            for dir in path.ancestors() {
                e.caller.ctx.check()?;
                if dir.parent().is_none() {
                    break;
                }
                match e.look(dir).map_err(|err| failed(dir, err))? {
                    None => missing.push(dir),
                    Some(existing) if dir == path || !existing.entry.is_dir_like() => {
                        let err = io::Error::from(io::ErrorKind::AlreadyExists);
                        return Err(failed(dir, err.into()));
                    }
                    Some(_) => break,
                }
            }
            for dir in missing.into_iter().rev() {
                e.caller.ctx.check()?;
                e.make_dir(dir).map_err(|err| failed(dir, err))?;
                e.caller.ctx.done(Action::MakeDir, &e.show(dir), None);
            }
            Ok(())
        })
    }
}
