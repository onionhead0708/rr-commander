// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The helper's side of the calls to a file system plugin.

use crate::{
    host,
    wfx::{
        abi::{FS_STATUS_OP_EXEC, FS_STATUS_OP_LIST, FS_STATUS_OP_MKDIR},
        find::FindBuffer,
        module::Module,
        wire::{Found, WfxCall, WfxReply},
    },
    wire::{Failure, FromHelper, RawText},
};

/// Serves one plugin once it is loaded.
#[derive(Default)]
pub struct Server(Option<Module>);

impl Server {
    /// Before the process ends.
    pub fn finish(&self) {
        if let Some(module) = &self.0 {
            module.finalize();
        }
    }

    pub fn call(&mut self, call: WfxCall) -> Result<WfxReply, Failure> {
        if let WfxCall::Load {
            plugin,
            config_dir,
            init,
            passwords,
        } = call
        {
            host::refuse_other_threads();
            let (plugin, config_dir) = (plugin.into_path(), config_dir.into_path());
            let module = Module::load(&plugin, &config_dir, init, passwords)?;
            let info = module.info().clone();
            self.0 = Some(module);
            return Ok(WfxReply::Loaded(info));
        }
        let Some(module) = &self.0 else {
            return Err(Failure::Load("no plugin was loaded".into()));
        };
        let code = |code: Option<i32>| code.map_or(WfxReply::Missing, WfxReply::Code);
        let done = |done: Option<bool>| done.map_or(WfxReply::Missing, WfxReply::Done);
        Ok(match call {
            WfxCall::List { path, status } => {
                if let Some(dir) = &status {
                    module.status(dir, false, FS_STATUS_OP_LIST)?;
                }
                let result = list(module, &path);
                if let Some(dir) = &status {
                    module.status(dir, true, FS_STATUS_OP_LIST)?;
                }
                result?
            }
            WfxCall::Status {
                path,
                end,
                operation,
            } => {
                module.status(&path, end, operation)?;
                WfxReply::Done(true)
            }
            WfxCall::Get {
                remote,
                local,
                flags,
                info,
            } => code(module.get(&remote, &local, flags, info)?),
            WfxCall::Put {
                local,
                remote,
                flags,
            } => code(module.put(&local, &remote, flags)?),
            WfxCall::RenMov {
                from,
                to,
                move_,
                overwrite,
                info,
            } => code(module.ren_mov(&from, &to, move_, overwrite, info)?),
            WfxCall::Delete { path } => done(module.delete(&path)?),
            WfxCall::RemoveDir { path } => done(module.remove_dir(&path)?),
            WfxCall::MakeDir { path, parent } => {
                module.status(&parent, false, FS_STATUS_OP_MKDIR)?;
                let result = module.make_dir(&path);
                module.status(&parent, true, FS_STATUS_OP_MKDIR)?;
                done(result?)
            }
            WfxCall::SetTime { path, modified } => done(module.set_time(&path, modified)?),
            WfxCall::Execute { path, verb, dir } => {
                module.status(&dir, false, FS_STATUS_OP_EXEC)?;
                let result = module.execute(&path, &verb);
                module.status(&dir, true, FS_STATUS_OP_EXEC)?;
                match result? {
                    Some((code, path)) => WfxReply::Executed { code, path },
                    None => WfxReply::Missing,
                }
            }
            WfxCall::LocalName { path } => module
                .local_name(&path)?
                .map_or(WfxReply::Missing, WfxReply::LocalName),
            WfxCall::Disconnect { path } => done(module.disconnect(&path)?),
            WfxCall::Values { path, fields } => module
                .values(&path, &fields)?
                .map_or(WfxReply::Cancelled, WfxReply::Values),
            WfxCall::Icon { path, size } => module
                .icon(&path, size)?
                .map_or(WfxReply::Missing, WfxReply::Icon),
            WfxCall::Load { .. } => unreachable!("handled above"),
        })
    }
}

/// `.` and `..`, which are no entries.
fn is_dots(name: &RawText) -> bool {
    matches!(name, RawText::Text(name) if name == "." || name == "..")
}

/// All entries of `path` (`TWfxPluginListOperation.MainExecute`).
fn list(module: &Module, path: &RawText) -> Result<WfxReply, Failure> {
    let mut buffer = FindBuffer::new();
    host::take_error();
    let Some(handle) = module.find_first(path, &mut buffer)? else {
        return Ok(WfxReply::Listed {
            found: false,
            broken: host::has_error(),
        });
    };
    let mut batch: Vec<Found> = Vec::new();
    let broken = loop {
        let found = buffer.read(module.is_wide());
        if !is_dots(&found.name) {
            batch.push(found);
        }
        if batch.len() >= host::BATCH {
            host::send_part(FromHelper::Found(std::mem::take(&mut batch)));
        }
        if host::is_cancelled() {
            break false;
        }
        // What went wrong before did not end the listing.
        host::take_error();
        if !module.find_next(handle, &mut buffer) {
            break host::has_error();
        }
    };
    module.find_close(handle);
    if !batch.is_empty() {
        host::send_part(FromHelper::Found(batch));
    }
    Ok(WfxReply::Listed {
        found: true,
        broken,
    })
}
