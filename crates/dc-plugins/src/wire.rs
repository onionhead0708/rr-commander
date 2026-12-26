// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The messages between the app and the helper process: one JSON value per
//! line. The app sends [`ToHelper`], one call at a time; while a call runs
//! the helper may send callbacks ([`FromHelper::Progress`],
//! [`FromHelper::Ask`]), each answered with [`ToHelper::Answer`].
//!
//! Every message carries the number of its call and every answer that of its
//! question, so one that comes late does nothing.

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    dsx::wire::{DsxCall, DsxFound, DsxReply},
    script::wire::{Request as WindowRequest, Response, ScriptCall, ScriptReply},
    secret::Secret,
    wdx::wire::{WdxCall, WdxReply},
    wfx::{
        passwords::{Outcome, Request},
        wire::{WfxCall, WfxReply},
    },
};

/// Both sides are the same program; this catches a wrong helper in tests.
/// The fake helper in `tests/wdx.rs` says the same number.
pub const VERSION: u32 = 7;

/// A message with the number of the call it belongs to: they count up from
/// 1; 0 is none.
#[derive(Debug, Serialize, Deserialize)]
pub struct Message<T> {
    pub call: u64,
    pub body: T,
}

/// Text that need not be valid Unicode: a path, or a name as the plugin
/// gave it. Valid text is always `Text`, so equal names compare equal.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RawText {
    Text(String),
    Bytes(Vec<u8>),
    Wide(Vec<u16>),
}

impl RawText {
    pub fn from_bytes(bytes: &[u8]) -> Self {
        match std::str::from_utf8(bytes) {
            Ok(text) => Self::Text(text.to_owned()),
            Err(_) => Self::Bytes(bytes.to_owned()),
        }
    }

    pub fn from_wide(wide: &[u16]) -> Self {
        match String::from_utf16(wide) {
            Ok(text) => Self::Text(text),
            Err(_) => Self::Wide(wide.to_owned()),
        }
    }

    pub fn from_path(path: &Path) -> Self {
        let text: &OsStr = path.as_os_str();
        if let Some(text) = text.to_str() {
            return Self::Text(text.to_owned());
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt as _;
            Self::Wide(text.encode_wide().collect())
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;
            Self::Bytes(text.as_bytes().to_owned())
        }
    }

    pub fn into_path(self) -> PathBuf {
        let text: OsString = match self {
            Self::Text(text) => text.into(),
            #[cfg(unix)]
            Self::Bytes(bytes) => std::os::unix::ffi::OsStringExt::from_vec(bytes),
            #[cfg(windows)]
            Self::Wide(wide) => std::os::windows::ffi::OsStringExt::from_wide(&wide),
            other => other.display().into(),
        };
        text.into()
    }

    /// Readable, with replacement characters where it is not Unicode.
    pub fn display(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            // From an archive, or from a plugin that uses the old code page.
            #[cfg(windows)]
            Self::Bytes(bytes) => dc_core::windows::CodePage::Ansi.text(bytes),
            #[cfg(not(windows))]
            Self::Bytes(bytes) => String::from_utf8_lossy(bytes).into_owned(),
            Self::Wide(wide) => String::from_utf16_lossy(wide),
        }
    }
}

/// What to do with the current entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Process {
    Test,
    Extract,
}

/// App to helper.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToHelper {
    /// Load the plugin; the first call. → `Loaded`
    Load {
        plugin: RawText,
        config_dir: RawText,
    },
    /// `CanYouHandleThisFile`. → `CanHandle`
    CanHandle { file: RawText },
    /// Read all headers. → `Entries`…, `Listed`
    List { archive: RawText },
    /// Open for extracting or testing. → `Opened`
    Open { archive: RawText },
    /// Skip entries until the one at position `to` (from 0) is the current
    /// one. → `Entry`, `SkipFailed` or `End`
    Advance { to: u64 },
    /// Process the current entry. → `Processed`
    Process {
        operation: Process,
        dest: Option<RawText>,
    },
    /// Close the open archive. → `Closed`
    Close,
    /// `PackFiles`. → `Processed`
    Pack(Pack),
    /// `DeleteFiles`. → `Processed`
    Delete {
        archive: RawText,
        names: Vec<RawText>,
    },
    /// A call of a file system plugin. → `Wfx`
    Wfx(WfxCall),
    /// A call of a content plugin. → `Wdx`
    Wdx(WdxCall),
    /// A call of a search plugin. → `Dsx`
    Dsx(DsxCall),
    /// Run a script as a command. → `Script`
    Script(ScriptCall),
    /// The answer to a callback.
    Answer { question: u64, answer: Answer },
    /// Stop the call: its callbacks answer "abort" from now on.
    Cancel,
    /// Finalize the plugin and exit.
    Quit,
}

/// Files to add to an archive.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Pack {
    pub archive: RawText,
    /// The directory in it, without separators at its ends.
    pub sub_path: Option<RawText>,
    /// Where the files are, with a separator at the end.
    pub source: RawText,
    /// Relative to `source`; directories end with a separator.
    pub names: Vec<RawText>,
    /// `PK_PACK_*`
    pub flags: i32,
}

/// The reply to a callback.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Answer {
    /// Progress seen: go on, or abort.
    Go(bool),
    /// The text typed; `None` if cancelled.
    Text(Option<Secret>),
    /// A button: `ID_*` of a message box, the index of a choice box.
    Button(i32),
    /// What came of a [`Ask::Password`].
    Password(Outcome),
    /// Where the next volume is; `None` aborts.
    Volume(Option<RawText>),
    /// What the main window says to a script.
    Window(Response),
}

/// Helper to app.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FromHelper {
    /// The helper runs; sent unasked.
    Hello {
        version: u32,
    },
    Loaded(Loaded),
    CanHandle(bool),
    Entries(Vec<Header>),
    /// All headers were read; `code` is what ended them.
    Listed {
        code: i32,
    },
    Opened,
    Entry {
        position: u64,
        name: RawText,
    },
    /// Skipping the entry at `position` failed; it is behind us now.
    SkipFailed {
        position: u64,
        code: i32,
    },
    /// There is no entry at the position asked for.
    End {
        code: i32,
    },
    Processed {
        code: i32,
    },
    Closed,
    /// Some entries of a file system plugin, before the reply.
    Found(Vec<crate::wfx::wire::Found>),
    /// The reply to [`ToHelper::Wfx`], with the last error message the plugin
    /// logged meanwhile.
    Wfx {
        reply: WfxReply,
        error: Option<String>,
    },
    /// The reply to [`ToHelper::Wdx`].
    Wdx(WdxReply),
    /// What a search plugin has found so far, before the reply.
    DsxFound(DsxFound),
    /// The reply to [`ToHelper::Dsx`].
    Dsx(DsxReply),
    /// The reply to [`ToHelper::Script`].
    Script(ScriptReply),
    /// The call failed.
    Failed(Failure),
    /// Callback: data was processed.
    Progress {
        question: u64,
        step: Step,
    },
    /// Callback: the plugin asks the user.
    Ask {
        question: u64,
        ask: Ask,
    },
    /// A log message of a file system plugin (`MSGTYPE_*`); may come at any
    /// time and is not answered.
    Log {
        kind: i32,
        text: String,
    },
}

/// Why a call failed.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Failure {
    /// The library cannot be loaded, or is not a plugin of this kind.
    Load(String),
    /// The plugin returned an error code.
    Code(i32),
    /// The path cannot be given to this plugin.
    Path(RawText),
}

/// What a loaded plugin offers.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Loaded {
    pub caps: i32,
    pub background: i32,
    pub pack: bool,
    pub delete: bool,
    pub configure: bool,
}

/// One entry of the archive, independent of which header structure it came
/// in. Unknown sizes are `None`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Header {
    pub name: RawText,
    pub attr: u32,
    pub size: Option<u64>,
    pub packed: Option<u64>,
    /// Seconds and nanoseconds since 1970 (UTC).
    pub modified: Option<(i64, u32)>,
}

/// What progress calls reported since the last [`FromHelper::Progress`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Step {
    /// Bytes processed.
    pub bytes: u64,
    /// Percent of the current file.
    pub file_percent: Option<u8>,
    /// Percent of the whole archive.
    pub total_percent: Option<u8>,
}

impl Step {
    /// Adds one `ProcessDataProc` call (`ProcessDataProc` in
    /// `uwcxarchivecopyoutoperation.pas`).
    pub fn add(&mut self, size: i32) {
        match size {
            1.. => self.bytes += size as u64,
            -100..=-1 => self.total_percent = Some(-size as u8),
            -1100..=-1000 => self.file_percent = Some((-size - 1000) as u8),
            _ => {}
        }
    }
}

/// A question of the plugin.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Ask {
    Input {
        caption: String,
        prompt: String,
        masked: bool,
        value: Secret,
    },
    /// The plugin wants a password kept or given back.
    Password(Request),
    Message {
        caption: String,
        text: String,
        flags: i32,
    },
    Choice {
        caption: String,
        text: String,
        buttons: Vec<String>,
        default: i32,
        on_close: i32,
    },
    Volume {
        path: RawText,
        /// Only to be told, not asked.
        notify: bool,
    },
    /// A script wants something from the main window.
    Window(WindowRequest),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(text: RawText) {
        let json = serde_json::to_string(&text).unwrap();
        assert!(!json.contains('\n'));
        assert_eq!(serde_json::from_str::<RawText>(&json).unwrap(), text);
    }

    #[test]
    fn text_survives_the_pipe() {
        round_trip(RawText::from_bytes(b"a\nb"));
        round_trip(RawText::from_bytes(b"\xe4.txt"));
        round_trip(RawText::from_wide(&[0xd800, 65]));
        assert_eq!(
            RawText::from_wide(&[65]),
            RawText::from_bytes(b"A"),
            "valid text has one form"
        );
    }

    #[cfg(unix)]
    #[test]
    fn paths_are_not_changed() {
        use std::os::unix::ffi::OsStrExt as _;
        let path = Path::new(OsStr::from_bytes(b"/tmp/\xff\xfe/x"));
        assert_eq!(RawText::from_path(path).into_path(), path);
    }

    #[test]
    fn progress_calls_are_told_apart() {
        let mut step = Step::default();
        for size in [5, 0, 7, -40, -1025, -500, -2000, i32::MIN] {
            step.add(size);
        }
        assert_eq!(
            step,
            Step {
                bytes: 12,
                file_percent: Some(25),
                total_percent: Some(40)
            }
        );
    }
}
