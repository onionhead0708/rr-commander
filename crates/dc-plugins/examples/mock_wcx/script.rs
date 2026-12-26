// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The "archives" of the mock plugins: JSON files that say what the plugin
//! does. Shared by the plugins and the tests.

use serde::{Deserialize, Serialize};

/// What happens when an entry is extracted or tested.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Act {
    /// Writes the data, a few bytes at a time, with progress.
    #[default]
    Write,
    /// The same without any progress call.
    Quiet,
    /// Reports these sizes, whatever they are, then writes.
    Report(Vec<i32>),
    /// Writes half, then returns this code.
    Fail(i32),
    /// Writes half, then dies of SIGSEGV.
    Crash,
    /// Writes half, then exits with this status.
    Exit(i32),
    /// Writes half, then never returns and never calls back.
    Hang,
    /// Calls progress until it is told to stop.
    Endless,
    /// Returns success without writing.
    Nothing,
    /// Makes a symbolic link to this path.
    Link(String),
    /// Prints to stdout first.
    Print,
    /// Asks, and writes what it was told.
    Input {
        masked: bool,
    },
    Message(i32),
    Choice,
    Volume,
    /// Calls everything in the extension API that cannot be shown, and
    /// writes what came back.
    Dialogs,
    /// Writes the directories and the version it was given.
    Info,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Bytes: need not be UTF-8.
    pub name: Vec<u8>,
    pub attr: i32,
    pub time: i32,
    /// `MfileTime`, for the Unicode plugin.
    pub fine_time: u64,
    /// Whether that plugin uses the Pascal layout.
    pub pascal: bool,
    /// Reported size; default: that of the data.
    pub size: Option<i64>,
    pub data: Vec<u8>,
    pub act: Act,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Script {
    /// Not 0: opening fails.
    pub open: i32,
    /// What `ReadHeader` returns after the last entry, if not the usual.
    pub end: Option<i32>,
    /// Listing dies or hangs at the second header.
    pub crash_in_list: bool,
    pub hang_in_list: bool,
    /// Asks for a password (`secret`) when opened.
    pub locked: bool,
    /// Asks for another volume when opened.
    pub split: bool,
    /// Writes the files only when the archive is closed.
    pub late: bool,
    /// When open to extract, the entries come in reverse order.
    pub reverse: bool,
    pub entries: Vec<Entry>,
}

/// What happens in `PackFiles` and `DeleteFiles`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Change {
    /// Changes the archive, with progress.
    #[default]
    Work,
    /// Reports these sizes first.
    Report(Vec<i32>),
    /// Breaks the archive, then returns this code.
    Fail(i32),
    /// Breaks the archive, tells the user, returns `E_HANDLED`.
    Told,
    /// Breaks the archive, then dies of SIGSEGV.
    Crash,
    /// Starts a program that keeps writing next to the archive, then dies.
    CrashWithChild,
    /// Breaks the archive, then never returns.
    Hang,
    /// Breaks the archive, then calls progress until it is told to stop.
    Endless,
    /// Works, but loses the first other entry.
    Lose,
    /// Works, but cuts off the last other entry.
    Cut,
    /// Works, but adds only half of each file.
    Half,
    /// Returns success without doing anything.
    Nothing,
    /// Works, and writes to the file of the same name one directory up: the
    /// archive itself, behind the app's back.
    Meddle,
    /// Asks for a password, and works if it is `secret`.
    Password,
    /// Asks for another volume; goes on whatever the answer is.
    Volume,
    /// Works, but leaves another volume that the archive needs.
    Split,
    /// Removes the archive.
    Remove,
}

/// How the plugin changes archives: `change.json` in the directory for its
/// settings.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Changes {
    /// `GetPackerCaps`
    pub caps: Option<i32>,
    pub act: Change,
    /// New entries have no size.
    pub no_sizes: bool,
    /// Directories are not stored.
    pub no_dirs: bool,
    /// New entries are all called `data`.
    pub no_names: bool,
    /// Deleting takes away one of several entries of a name.
    pub one_by_one: bool,
    /// An archive without entries is removed.
    pub remove_empty: bool,
    /// Names to delete may contain `*`.
    pub wildcards: bool,
}
