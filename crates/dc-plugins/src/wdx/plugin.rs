// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A WDX plugin as the app sees it: where it is and how to start its helper.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{
    helper::{Caller, Helper},
    plugin::{PluginError, PluginFile},
    wdx::wire::{WdxCall, WdxInfo, WdxReply},
    wfx::abi::MSGTYPE_IMPORTANTERROR,
    wire::{FromHelper, RawText, ToHelper},
};

/// The longest message of a helper, in bytes. The values of a thousand
/// fields stay below it, and so does the longest list of fields.
const MAX_MESSAGE: u64 = 64 * 1024 * 1024;

/// A WDX plugin file. Cheap to clone; nothing is loaded until it is used,
/// and then only in a helper process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WdxPlugin {
    file: PluginFile,
}

impl WdxPlugin {
    /// The plugin `path` (`*.wdx`, or a `*.lua` script), which keeps its settings in
    /// `config_dir` (`wdx.ini`, or files of its own). The directory should
    /// exist.
    pub fn new(path: PathBuf, config_dir: PathBuf) -> Self {
        let mut file = PluginFile::new(path, config_dir);
        file.max_message = MAX_MESSAGE;
        Self { file }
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

    pub(crate) fn grace(&self) -> Duration {
        self.file.grace
    }

    /// A helper with the plugin loaded.
    pub(crate) fn load(&self, caller: &mut dyn Caller) -> Result<(Helper, WdxInfo), PluginError> {
        let load = ToHelper::Wdx(WdxCall::Load {
            plugin: RawText::from_path(&std::path::absolute(&self.file.path)?),
            config_dir: RawText::from_path(&std::path::absolute(&self.file.config_dir)?),
        });
        // Only scripts have something to say: their errors, and `DC.LogWrite`.
        let plugin = self.name();
        let log = Box::new(move |kind, text: String| {
            if kind == MSGTYPE_IMPORTANTERROR {
                tracing::warn!(plugin, "{text}");
            } else {
                tracing::info!(plugin, "{text}");
            }
        });
        let mut helper = Helper::start(&self.file, Some(log), caller)?;
        match helper.call(load, caller)? {
            FromHelper::Wdx(WdxReply::Loaded(info)) => Ok((helper, info)),
            other => Err(helper.unexpected(&other)),
        }
    }
}
