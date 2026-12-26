// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A WFX plugin as the app sees it: where it is and how to start its helper.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use dc_core::Control;

use crate::{
    helper::{Caller, Helper, Log, Waiter},
    plugin::{PluginError, PluginFile},
    wfx::wire::{WfxCall, WfxInfo, WfxReply},
    wire::{FromHelper, RawText, ToHelper},
};

/// A WFX plugin file. Cheap to clone; nothing is loaded until it is used,
/// and then only in a helper process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WfxPlugin {
    file: PluginFile,
    root_name: String,
}

impl WfxPlugin {
    /// The plugin `path` (`*.wfx`), which keeps its settings in
    /// `config_dir` (`wfx.ini`, or files of its own). The directory should
    /// exist. Its files are shown as `wfx://root_name/…`.
    pub fn new(path: PathBuf, config_dir: PathBuf, root_name: &str) -> Self {
        Self {
            file: PluginFile::new(path, config_dir),
            root_name: root_name.to_owned(),
        }
    }

    /// Uses `program` as helper instead of this one. It must call
    /// [`crate::host::run_if_requested`] first in its `main`.
    pub fn with_helper(mut self, program: PathBuf) -> Self {
        self.file.helper = Some(program);
        self
    }

    /// How long a cancelled plugin may take to stop before it is killed
    /// (default: 2 seconds).
    pub fn with_grace(mut self, grace: Duration) -> Self {
        self.file.grace = grace;
        self
    }

    /// The plugin file.
    pub fn path(&self) -> &Path {
        &self.file.path
    }

    /// Its file name, for messages.
    pub fn name(&self) -> String {
        self.file.name()
    }

    /// Its name in locations.
    pub fn root_name(&self) -> &str {
        &self.root_name
    }

    pub(crate) fn grace(&self) -> Duration {
        self.file.grace
    }

    /// `path` in the plugin as the user sees it.
    pub(crate) fn show(&self, path: &Path) -> PathBuf {
        format!("wfx://{}{}", self.root_name, dc_core::slashes(path)).into()
    }

    /// Loads the plugin in a helper of its own to see what it offers, without
    /// starting it (`FsInit`). An error if it is not a usable WFX plugin.
    /// Blocking.
    pub fn info(&self, control: &Control) -> Result<WfxInfo, PluginError> {
        let caller = &mut Waiter(&|| control.is_cancelled());
        Ok(self.load(false, false, None, caller)?.1)
    }

    /// A helper with the plugin loaded, and with `init` ready for use.
    pub(crate) fn load(
        &self,
        init: bool,
        passwords: bool,
        log: Option<Log>,
        caller: &mut dyn Caller,
    ) -> Result<(Helper, WfxInfo), PluginError> {
        let mut helper = Helper::start(&self.file, log, caller)?;
        let load = ToHelper::Wfx(WfxCall::Load {
            plugin: RawText::from_path(&std::path::absolute(&self.file.path)?),
            config_dir: RawText::from_path(&std::path::absolute(&self.file.config_dir)?),
            init,
            passwords,
        });
        match helper.call(load, caller)? {
            FromHelper::Wfx {
                reply: WfxReply::Loaded(info),
                ..
            } => Ok((helper, info)),
            other => Err(helper.unexpected(&other)),
        }
    }
}
