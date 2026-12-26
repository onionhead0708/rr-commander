// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Testing archives with a plugin (upstream
//! `TWcxArchiveTestArchiveOperation`,
//! `doublecmd/src/filesources/wcxarchive/uwcxarchivetestarchiveoperation.pas`).
//! The counterpart of [`dc_vfs_archive::TestArchiveOperation`].

use dc_core::journal::{Action, Area};
use std::{io, path::PathBuf, sync::Arc};

use dc_core::{
    entry::EntryKind,
    operation::{OpContext, OpError, OpOutcome, Operation},
};

use crate::{
    abi::{E_EABORTED, E_SUCCESS},
    client::{Advanced, Session},
    contents::{self, Slot},
    meter::{Meter, OpCaller, Volumes, op_error},
    plugin::WcxPlugin,
    prompts::{NoPrompts, PluginPrompts},
    wire::Process,
};

/// Tests archives one after the other; the first damaged one ends the
/// operation with an error naming the entry.
pub struct WcxTestOperation {
    plugin: WcxPlugin,
    archives: Vec<PathBuf>,
    prompts: Arc<dyn PluginPrompts>,
}

impl WcxTestOperation {
    /// Tests `archives` (local paths), all with `plugin`.
    pub fn new(plugin: WcxPlugin, archives: Vec<PathBuf>) -> Self {
        Self {
            plugin,
            archives,
            prompts: Arc::new(NoPrompts),
        }
    }

    /// Who answers the plugin's questions; default: nobody.
    pub fn with_prompts(mut self, prompts: Arc<dyn PluginPrompts>) -> Self {
        self.prompts = prompts;
        self
    }
}

impl Operation for WcxTestOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.set_area(Area::Archives);
        ctx.check()?;
        let mut caller = OpCaller {
            ctx,
            prompts: &*self.prompts,
            plugin: self.plugin.name(),
            meter: Meter::default(),
            volumes: Volumes::Ask,
        };
        let Some(first) = self.archives.first() else {
            return Ok(OpOutcome { complete: true });
        };
        let mut session =
            Session::start(&self.plugin, &mut caller).map_err(|err| op_error(first, err))?;
        let mut lists = Vec::new();
        for archive in &self.archives {
            let headers = session
                .list(archive, &mut caller)
                .map_err(|err| op_error(archive, err))?;
            // All entries, also those with names that are never extracted.
            let files: Vec<Slot> = headers
                .iter()
                .enumerate()
                .filter(|(_, header)| contents::kind(header) != EntryKind::Dir)
                .map(|(position, header)| Slot::new(position, header))
                .collect();
            for file in &files {
                caller.meter.add(file.weight);
            }
            lists.push(files);
        }
        for (archive, files) in self.archives.iter().zip(lists) {
            let error = |err| op_error(archive, err);
            let failed = |entry: &str, err: io::Error| OpError::Io {
                path: archive.clone(),
                source: io::Error::new(err.kind(), format!("{entry}: {err}")),
            };
            caller.meter.progress.current_from = archive.clone();
            session.open(archive, &mut caller).map_err(error)?;
            for file in files {
                caller.ctx.check()?;
                let name = file.raw.display();
                let advanced = session.advance(file.position, &mut caller).map_err(error)?;
                caller.ctx.check()?;
                match advanced {
                    Advanced::Entry { .. } => {}
                    Advanced::SkipFailed { code, .. } | Advanced::End { code } => {
                        return Err(failed(&name, session.code(code).into()));
                    }
                }
                caller.meter.begin(file.weight);
                caller.report();
                let code = session
                    .process(Process::Test, None, &mut caller)
                    .map_err(error)?;
                caller.ctx.check()?;
                match code {
                    E_SUCCESS => {}
                    E_EABORTED => return Err(OpError::Aborted),
                    code => return Err(failed(&name, session.code(code).into())),
                }
                caller.meter.end();
                caller.report();
            }
            session.close(&mut caller).map_err(error)?;
            caller.ctx.done(Action::Test, archive, None);
        }
        caller.ctx.progress_now(&caller.meter.progress);
        Ok(OpOutcome { complete: true })
    }
}
