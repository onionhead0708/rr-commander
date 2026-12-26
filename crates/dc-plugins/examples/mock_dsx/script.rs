// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What the mock search plugin does, as the tests write it to `script.json`
//! in the configuration directory.

use serde::{Deserialize, Serialize};

/// Something the plugin does in a search.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Act {
    /// Reports these bytes as a file; none end the search.
    File(Vec<u8>),
    /// The end as a null pointer.
    Null,
    /// So many files called `/many/N`.
    Many(u32),
    /// Says where it is.
    Status(String),
    /// Ends the process by a signal.
    Crash,
    /// Waits forever without a callback.
    Endless,
    /// Reports where it is until it is told to stop.
    UntilStopped,
    /// Files in the start folder whose name ends as the mask does.
    Folder,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Script {
    /// Searches on a thread of its own: `StartSearch` returns at once.
    pub thread: bool,
    /// Crashes when it is told to stop, as a plugin may that frees what it
    /// still uses.
    pub crash_on_stop: bool,
    pub acts: Vec<Act>,
}
