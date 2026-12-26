// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What the mock content plugins do, as the tests write it to `script.json`
//! in the configuration directory. It is read again at every call.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Something a plugin does when it is asked for a value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Act {
    /// Ends the process by a signal.
    Crash,
    /// The same when the call is over.
    CrashLater,
    /// Waits until it is told to stop, and returns this.
    Hang(i32),
    /// Waits forever.
    Endless,
    /// Works for some milliseconds, deaf to everything.
    Busy(u64),
    /// Puts these bytes into the buffer and returns the code.
    Raw(i32, Vec<u8>),
    /// Fills the whole buffer with a byte.
    Fill(i32, u8),
    /// A part of a full text, from the offset on, of at most so many bytes.
    Part {
        code: i32,
        text: Vec<u8>,
        size: usize,
    },
    /// The same part again and again, whatever the offset.
    Again(i32, Vec<u8>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Script {
    /// Name, units and type.
    pub fields: Vec<(Vec<u8>, Vec<u8>, i32)>,
    /// The list of fields never ends.
    pub endless: bool,
    /// Names, units and the detect string have no end.
    pub unterminated: bool,
    /// What to do by file name and field, `song.mp3 0`, or for any file,
    /// `* 0`. Otherwise the value is a string that says what was asked for:
    /// `song.mp3 0 0`.
    pub acts: BTreeMap<String, Vec<Act>>,
    /// The process ends while the plugin is loaded.
    pub crash_on_load: bool,
    pub detect: Vec<u8>,
}

impl Default for Script {
    fn default() -> Self {
        let field = |name: &str, units: &str, kind| (name.into(), units.into(), kind);
        Self {
            fields: vec![
                field("Title", "", 8),
                field("Size", "bytes|kbytes", 2),
                field("Text", "", 9),
                field("Kind", "File|Folder", 7),
            ],
            endless: false,
            unterminated: false,
            acts: BTreeMap::new(),
            crash_on_load: false,
            detect: b" EXT=\"MOCK\" ".to_vec(),
        }
    }
}
