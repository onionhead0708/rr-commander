// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A WCX plugin as the app sees it: where it is and how to start its helper.

use std::{
    fmt, io,
    path::{Path, PathBuf},
    time::Duration,
};

use dc_core::{Control, source::SourceError};

use crate::{
    abi::error_text,
    client::{Session, Waiter},
    wire::{FromHelper, RawText, ToHelper},
};

bitflags::bitflags! {
    /// What a plugin can do (`PK_CAPS_*`, `GetPackerCaps`).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct PackerCaps: i32 {
        /// Create new archives.
        const NEW = 1;
        /// Modify existing archives.
        const MODIFY = 2;
        /// Archives can contain several files.
        const MULTIPLE = 4;
        /// Delete files from archives.
        const DELETE = 8;
        /// Has an options dialog.
        const OPTIONS = 16;
        /// Packs in memory.
        const MEMPACK = 32;
        /// Tells archives by their contents ([`WcxPlugin::can_handle`]).
        const BY_CONTENT = 64;
        /// Searching for text in its archives makes sense.
        const SEARCHTEXT = 128;
        /// Show its archives as plain files: not opened with Enter.
        const HIDE = 256;
        /// Can encrypt.
        const ENCRYPT = 512;
        // Others are kept as they are.
        const _ = !0;
    }
}

/// What a plugin says about itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PluginInfo {
    /// `GetPackerCaps`; the number goes into the configuration.
    pub caps: PackerCaps,
    /// `GetBackgroundFlags`.
    pub background_flags: i32,
    /// Whether it has `PackFiles`.
    pub can_pack: bool,
    /// Whether it has `DeleteFiles`.
    pub can_delete: bool,
    /// Whether it has `ConfigurePacker`.
    pub can_configure: bool,
}

/// How a helper process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ending {
    /// The signal that ended it, if one did.
    pub signal: Option<i32>,
    /// Its exit status, if it exited.
    pub code: Option<i32>,
}

impl fmt::Display for Ending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.signal, self.code) {
            (Some(signal), _) => {
                write!(f, "signal {signal}")?;
                #[cfg(unix)]
                if let Some(name) = signal_name(signal) {
                    write!(f, ", {name}")?;
                }
                Ok(())
            }
            #[cfg(windows)]
            (None, Some(code)) if code as u32 >= 0xC000_0000 => {
                write!(f, "error {code:#010X}")?;
                if let Some(name) = exception_name(code as u32) {
                    write!(f, ", {name}")?;
                }
                Ok(())
            }
            (None, Some(code)) => write!(f, "exit status {code}"),
            (None, None) => f.write_str("unknown reason"),
        }
    }
}

/// What Windows calls the ends of a program that crashed.
#[cfg(windows)]
fn exception_name(code: u32) -> Option<&'static str> {
    Some(match code {
        0xC000_0005 => "access violation",
        0xC000_001D => "illegal instruction",
        0xC000_0094 => "division by zero",
        0xC000_00FD => "stack overflow",
        0xC000_0374 => "heap corruption",
        0xC000_0409 => "fast fail",
        _ => return None,
    })
}

#[cfg(unix)]
fn signal_name(signal: i32) -> Option<&'static str> {
    Some(match signal {
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGILL => "SIGILL",
        libc::SIGKILL => "SIGKILL",
        libc::SIGTERM => "SIGTERM",
        _ => return None,
    })
}

/// What went wrong with a plugin. Every message names it.
#[derive(Debug, thiserror::Error)]
pub enum PluginError {
    /// The helper process could not be started.
    #[error("{plugin}: the plugin helper cannot be started: {reason}")]
    Start {
        /// The plugin's file name.
        plugin: String,
        /// Why.
        reason: String,
    },
    /// The library cannot be loaded or is not a plugin of this kind.
    #[error("{plugin}: the plugin cannot be loaded: {reason}")]
    Load {
        /// The plugin's file name.
        plugin: String,
        /// Why.
        reason: String,
    },
    /// The helper ended during a call: the plugin crashed or exited.
    #[error("the plugin {plugin} crashed ({ending})")]
    Crashed {
        /// The plugin's file name.
        plugin: String,
        /// How.
        ending: Ending,
    },
    /// The plugin did not stop after a cancel, and its helper was killed.
    #[error("the plugin {plugin} did not respond and was ended")]
    Hung {
        /// The plugin's file name.
        plugin: String,
    },
    /// A content plugin failed several times in a row, and its session does
    /// not start it again.
    #[error(
        "the plugin {plugin} is switched off after several failures in a row; the last was: {failure}"
    )]
    SwitchedOff {
        /// The plugin's file name.
        plugin: String,
        /// The last failure.
        failure: String,
    },
    /// A script ended with an error: its message.
    #[error("{0}")]
    Script(String),
    /// Cancelled.
    #[error("cancelled")]
    Cancelled,
    /// The plugin returned an error.
    #[error("{} ({plugin})", error_text(*code))]
    Code {
        /// The plugin's file name.
        plugin: String,
        /// `E_*`.
        code: i32,
    },
    /// A file system plugin could not do what was asked.
    #[error("{message} ({plugin})")]
    Failed {
        /// The plugin's file name.
        plugin: String,
        /// Why: the last error it logged, or what its result code means.
        message: String,
        /// The kind of the error.
        kind: io::ErrorKind,
    },
    /// A plugin with only Unicode functions cannot take a path that is not
    /// valid text.
    #[error("{plugin}: the plugin cannot use the path {path}")]
    Path {
        /// The plugin's file name.
        plugin: String,
        /// The path, readable.
        path: String,
    },
    /// The plugin reported success, but the archive is not as it should be.
    /// It was left as it was before.
    #[error("the plugin {plugin} {reason}; the archive was not changed")]
    Wrong {
        /// The plugin's file name.
        plugin: String,
        /// What it did.
        reason: String,
    },
    /// An I/O error outside the plugin.
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl PluginError {
    /// Whether the call ended because it was cancelled.
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled | Self::Hung { .. })
    }
}

/// Cancelled calls have the kind `Interrupted`, as with the network sources.
impl From<PluginError> for io::Error {
    fn from(err: PluginError) -> Self {
        let kind = match &err {
            PluginError::Io(_) => {
                let PluginError::Io(err) = err else {
                    unreachable!()
                };
                return err;
            }
            PluginError::Cancelled | PluginError::Hung { .. } => io::ErrorKind::Interrupted,
            PluginError::Path { .. } => io::ErrorKind::InvalidInput,
            PluginError::Failed { kind, .. } => *kind,
            _ => io::ErrorKind::Other,
        };
        Self::new(kind, err)
    }
}

pub(crate) fn source_error(path: &Path, err: PluginError) -> SourceError {
    SourceError::Io {
        path: path.to_owned(),
        source: err.into(),
    }
}

/// A plugin file and how to start its helper, whatever kind it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PluginFile {
    pub path: PathBuf,
    pub config_dir: PathBuf,
    /// The program to use as helper instead of this one.
    pub helper: Option<PathBuf>,
    pub grace: Duration,
    /// The longest message its helper may send, in bytes.
    pub max_message: u64,
}

impl PluginFile {
    pub fn new(path: PathBuf, config_dir: PathBuf) -> Self {
        Self {
            path,
            config_dir,
            helper: None,
            grace: Duration::from_secs(2),
            max_message: u64::MAX,
        }
    }

    /// Its file name, for messages.
    pub fn name(&self) -> String {
        self.path.file_name().map_or_else(
            || self.path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        )
    }
}

/// A WCX plugin file. Cheap to clone; nothing is loaded until it is used,
/// and then only in a helper process that ends with the task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WcxPlugin {
    file: PluginFile,
}

impl WcxPlugin {
    /// The plugin `path` (`*.wcx`), which keeps its settings in
    /// `config_dir`. The directory should exist.
    pub fn new(path: PathBuf, config_dir: PathBuf) -> Self {
        Self {
            file: PluginFile::new(path, config_dir),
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

    pub(crate) fn file(&self) -> &PluginFile {
        &self.file
    }

    /// Loads the plugin and asks what it can do (`GetPackerCaps`). An error
    /// if it is not a usable WCX plugin. Blocking.
    pub fn info(&self, control: &Control) -> Result<PluginInfo, PluginError> {
        let session = Session::start(self, &mut Waiter(&|| control.is_cancelled()))?;
        let loaded = session.loaded();
        Ok(PluginInfo {
            caps: PackerCaps::from_bits_retain(loaded.caps),
            background_flags: loaded.background,
            can_pack: loaded.pack,
            can_delete: loaded.delete,
            can_configure: loaded.configure,
        })
    }

    /// Whether the plugin recognises the contents of `file`
    /// (`CanYouHandleThisFile`); a plugin that cannot tell says yes, as
    /// upstream. Blocking.
    pub fn can_handle(&self, file: &Path, control: &Control) -> Result<bool, PluginError> {
        let caller = &mut Waiter(&|| control.is_cancelled());
        let mut session = Session::start(self, caller)?;
        let file = RawText::from_path(&std::path::absolute(file)?);
        match session.call(ToHelper::CanHandle { file }, caller)? {
            FromHelper::CanHandle(yes) => Ok(yes),
            other => Err(session.unexpected(&other)),
        }
    }
}
