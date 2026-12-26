// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What was done to which file, for a log (upstream `logWrite`,
//! `doublecmd/src/ulog.pas`). Operations report here through their
//! [`crate::operation::OpContext`]; the program decides what to keep of it.

use std::{
    path::PathBuf,
    sync::{Arc, RwLock},
    time::SystemTime,
};

/// What a record is about (upstream `TLogOptions`), for the user to choose
/// from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Area {
    /// Copying, moving, links (`log_cp_mv_ln`).
    Files,
    /// `log_delete`.
    Delete,
    /// Making and removing directories (`log_dir_op`).
    Folders,
    /// `log_arc_op`.
    Archives,
    /// Servers and file system plugins (`log_vfs_op`).
    Remote,
    /// Programs started (`log_commandlineexecution`).
    Programs,
    /// Start and end of this program (`log_start_shutdown`).
    Session,
}

/// What was done with a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Copy,
    Move,
    Link,
    Delete,
    Wipe,
    Trash,
    Restore,
    MakeDir,
    RemoveDir,
    Pack,
    Extract,
    Test,
}

impl Action {
    /// Where it belongs when the operation does not say.
    pub fn area(self) -> Area {
        match self {
            Self::Copy | Self::Move | Self::Link | Self::Restore => Area::Files,
            Self::Delete | Self::Wipe | Self::Trash => Area::Delete,
            Self::MakeDir | Self::RemoveDir => Area::Folders,
            Self::Pack | Self::Extract | Self::Test => Area::Archives,
        }
    }
}

/// What a record says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    /// It worked.
    Done {
        action: Action,
        path: PathBuf,
        /// Where it went.
        to: Option<PathBuf>,
    },
    /// `action` (a verb, as in the error question) did not work.
    Failed {
        action: &'static str,
        path: PathBuf,
        error: String,
    },
    /// An operation ended with an error of its own.
    Error(String),
    /// Anything else.
    Info(String),
}

/// One line of a log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub time: SystemTime,
    pub area: Area,
    pub what: What,
}

/// Takes the records. Called on the operations' threads, for every file: it
/// must not wait for anything.
pub type Journal = Arc<dyn Fn(Record) + Send + Sync>;

static JOURNAL: RwLock<Option<Journal>> = RwLock::new(None);

/// Sets who takes the records from now on; operations that run already keep
/// the one they began with.
pub fn set_journal(journal: Option<Journal>) {
    *JOURNAL.write().unwrap_or_else(|e| e.into_inner()) = journal;
}

/// Who takes the records.
pub fn journal() -> Option<Journal> {
    JOURNAL.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Reports something outside of an operation.
pub fn write(area: Area, what: What) {
    if let Some(journal) = journal() {
        journal(Record {
            time: SystemTime::now(),
            area,
            what,
        });
    }
}
