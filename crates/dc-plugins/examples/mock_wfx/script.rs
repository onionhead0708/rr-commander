// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What the mock file system plugins do, as the tests write it to
//! `script.json` in the configuration directory. It is read again at every
//! call.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Something a plugin does in a function.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Act {
    /// Ends the process by a signal.
    Crash,
    /// The same when the call is over.
    CrashLater,
    /// Waits until a progress callback says stop.
    Hang,
    /// Waits forever.
    Endless,
    /// Waits until `FsContentStopGetValue`.
    UntilStop,
    /// Works for some milliseconds, deaf to everything.
    Busy(u64),
    /// Starts a program that runs on.
    Spawn,
    /// Returns this at once.
    Code(i32),
    /// Says it worked, but does nothing.
    Nothing,
    /// Transfers only half of the file.
    Short,
    /// Logs a message.
    Log(i32, String),
    /// Asks; the answer goes into the list of calls.
    Request {
        kind: i32,
        text: String,
        value: String,
        max: i32,
    },
    /// Wants a password; the same.
    Crypt {
        mode: i32,
        name: String,
        password: String,
        max: i32,
    },
    /// All callbacks from another thread, during the call or (`after`) when
    /// it is over.
    Foreign { after: bool },
}

/// What `FsExtractCustomIcon` gives.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IconReply {
    /// `FS_ICON_*`, but `FS_ICON_FORMAT_*` for `format`.
    pub code: i32,
    pub format: usize,
    /// Another name, or the local file.
    pub name: Option<String>,
    /// Without it the pointer is null.
    pub data: Option<Vec<u8>>,
    /// The size if it is not that of the data, which is made as large.
    pub size: Option<usize>,
    /// No function to free it.
    pub no_free: bool,
}

/// What is left out has its default, so a script can be written by hand.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Script {
    /// What to do before the usual, by function and path: `get /a/b`.
    pub acts: BTreeMap<String, Vec<Act>>,
    /// More names in every listing.
    pub names: Vec<String>,
    /// More files in every listing: `0`, `1`, …
    pub many: u32,
    /// Sizes to list instead of the real ones.
    pub sizes: BTreeMap<String, i64>,
    /// No Unix modes.
    pub plain: bool,
    /// Find data as Free Pascal has it, filled to the end.
    pub pascal: bool,
    /// `FsPutFile` says that everything exists already.
    pub taken: bool,
    pub links_to_local: bool,
    /// `FsGetLocalName` knows the files.
    pub local_names: bool,
    /// Where `FsExecuteFile` leads to.
    pub go_to: String,
    /// Names, units and types (`FT_*`) of the content fields instead of the
    /// usual three: Kind, Size and Changed.
    pub fields: Option<Vec<(String, String, i32)>>,
    /// The list of fields does not end.
    pub endless: bool,
    /// `FsContentGetDetectString`
    pub detect: String,
    /// Results and bytes of values instead of the usual ones, by path, field
    /// and unit: `/a 0 0`.
    pub values: BTreeMap<String, (i32, Vec<u8>)>,
    /// Contents, headers, widths and options instead of the usual view.
    pub view: Option<[String; 4]>,
    /// The view fills its buffers without an end.
    pub unterminated: bool,
    /// `FsContentGetDefaultView` says there is none.
    pub no_view: bool,
    /// Icons instead of the usual ones, by path; those of folders end with
    /// `/`. Usually all in the root have one.
    pub icons: BTreeMap<String, IconReply>,
}
