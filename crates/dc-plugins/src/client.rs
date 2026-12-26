// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The calls to a WCX plugin in its helper process ([`crate::helper`]).

use std::path::Path;

pub(crate) use crate::helper::{Caller, Waiter};
use crate::{
    abi::{E_END_ARCHIVE, E_NO_FILES},
    helper::Helper,
    plugin::{PluginError, WcxPlugin},
    wire::{FromHelper, Header, Loaded, Pack, Process, RawText, ToHelper},
};

/// What came of skipping to an entry.
pub(crate) enum Advanced {
    Entry { position: u64, name: RawText },
    SkipFailed { position: u64, code: i32 },
    End { code: i32 },
}

/// A running helper with the plugin loaded.
pub(crate) struct Session {
    helper: Helper,
    loaded: Loaded,
}

impl Session {
    /// Starts a helper and loads the plugin in it.
    pub fn start(plugin: &WcxPlugin, caller: &mut dyn Caller) -> Result<Self, PluginError> {
        let file = plugin.file();
        let mut helper = Helper::start(file, None, caller)?;
        let load = ToHelper::Load {
            plugin: RawText::from_path(&std::path::absolute(&file.path)?),
            config_dir: RawText::from_path(&std::path::absolute(&file.config_dir)?),
        };
        match helper.call(load, caller)? {
            FromHelper::Loaded(loaded) => Ok(Self { helper, loaded }),
            other => Err(helper.unexpected(&other)),
        }
    }

    /// The plugin's file name.
    pub fn plugin(&self) -> &str {
        self.helper.plugin()
    }

    pub fn loaded(&self) -> Loaded {
        self.loaded
    }

    /// An error code of the plugin as an error.
    pub fn code(&self, code: i32) -> PluginError {
        PluginError::Code {
            plugin: self.helper.plugin().to_owned(),
            code,
        }
    }

    /// The helper broke the protocol.
    pub fn unexpected(&mut self, message: &FromHelper) -> PluginError {
        self.helper.unexpected(message)
    }

    /// Makes a call ([`Helper::call`]).
    pub fn call(
        &mut self,
        message: ToHelper,
        caller: &mut dyn Caller,
    ) -> Result<FromHelper, PluginError> {
        self.helper.call(message, caller)
    }

    /// Reads the headers of `archive`.
    ///
    /// As upstream, any code after the last one ends them: plugins that work
    /// well end with a read error (the cpio plugin) or "no files" (the
    /// sample plugin). It is only an error if there was no header at all.
    pub fn list(
        &mut self,
        archive: &Path,
        caller: &mut dyn Caller,
    ) -> Result<Vec<Header>, PluginError> {
        // The system's message is better than the plugin's code.
        if std::fs::metadata(archive)?.is_file() {
            std::fs::File::open(archive)?;
        }
        let message = ToHelper::List {
            archive: RawText::from_path(&std::path::absolute(archive)?),
        };
        let mut headers = Vec::new();
        let reply = self.helper.call_with(message, caller, &mut |part| {
            if let FromHelper::Entries(batch) = part {
                headers.extend(batch);
            }
        })?;
        if caller.cancelled() {
            return Err(PluginError::Cancelled);
        }
        match reply {
            FromHelper::Listed {
                code: E_END_ARCHIVE | E_NO_FILES,
            } => Ok(headers),
            FromHelper::Listed { code } if headers.is_empty() => Err(self.code(code)),
            FromHelper::Listed { code } => {
                tracing::debug!(plugin = self.helper.plugin(), code, "end of the headers");
                Ok(headers)
            }
            other => Err(self.unexpected(&other)),
        }
    }

    /// Opens `archive` for [`Self::advance`] and [`Self::process`].
    pub fn open(&mut self, archive: &Path, caller: &mut dyn Caller) -> Result<(), PluginError> {
        let message = ToHelper::Open {
            archive: RawText::from_path(&std::path::absolute(archive)?),
        };
        match self.call(message, caller)? {
            FromHelper::Opened => Ok(()),
            other => Err(self.unexpected(&other)),
        }
    }

    /// Skips to the entry at position `to`, counted from 0.
    pub fn advance(&mut self, to: u64, caller: &mut dyn Caller) -> Result<Advanced, PluginError> {
        match self.call(ToHelper::Advance { to }, caller)? {
            FromHelper::Entry { position, name } => Ok(Advanced::Entry { position, name }),
            FromHelper::SkipFailed { position, code } => {
                Ok(Advanced::SkipFailed { position, code })
            }
            FromHelper::End { code } => Ok(Advanced::End { code }),
            other => Err(self.unexpected(&other)),
        }
    }

    /// Tests or extracts the current entry; the plugin's result code.
    pub fn process(
        &mut self,
        operation: Process,
        dest: Option<&Path>,
        caller: &mut dyn Caller,
    ) -> Result<i32, PluginError> {
        let dest = match dest {
            Some(dest) => Some(RawText::from_path(&std::path::absolute(dest)?)),
            None => None,
        };
        match self.call(ToHelper::Process { operation, dest }, caller)? {
            FromHelper::Processed { code } => Ok(code),
            other => Err(self.unexpected(&other)),
        }
    }

    /// Adds files to an archive; the plugin's result code.
    pub fn pack(&mut self, call: Pack, caller: &mut dyn Caller) -> Result<i32, PluginError> {
        match self.call(ToHelper::Pack(call), caller)? {
            FromHelper::Processed { code } => Ok(code),
            other => Err(self.unexpected(&other)),
        }
    }

    /// Deletes entries from `archive`; the plugin's result code.
    pub fn delete(
        &mut self,
        archive: &Path,
        names: Vec<RawText>,
        caller: &mut dyn Caller,
    ) -> Result<i32, PluginError> {
        let archive = RawText::from_path(archive);
        match self.call(ToHelper::Delete { archive, names }, caller)? {
            FromHelper::Processed { code } => Ok(code),
            other => Err(self.unexpected(&other)),
        }
    }

    /// Closes the archive opened with [`Self::open`].
    pub fn close(&mut self, caller: &mut dyn Caller) -> Result<(), PluginError> {
        self.call(ToHelper::Close, caller).map(|_| ())
    }
}
