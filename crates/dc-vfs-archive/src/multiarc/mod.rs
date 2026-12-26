// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! External archivers described in `multiarc.ini` (upstream MultiArc:
//! `doublecmd/src/umultiarc.pas`, `doublecmd/src/filesources/multiarchive/`;
//! ADR-000109).
//!
//! An addon ([`MultiArcAddon`]) names a program and the command lines that
//! list, extract, test, pack and delete, and describes the listing's layout
//! so it can be read ([`parse`]). Archives are found by extension or by a
//! signature in their contents ([`MultiArcList::find_by_signature`]).
//!
//! - [`MultiArcFileSource`]: an archive listed by its program, browsed like
//!   a directory.
//! - [`MultiArcExtractOperation`]: copies entries out, with the file-exists
//!   rules of a local copy; [`extract_entry`] for file promises.
//! - [`MultiArcBackend`]: an [`crate::ArchiveBackend`], to pack, delete and
//!   move with the operations of this crate.
//! - [`MultiArcTestOperation`]: tests archives.
//!
//! Programs run with their output read while they run, and are killed on
//! cancel. Changes are made to a copy of the archive, which replaces it
//! only once its listing shows that everything is in it.

pub mod backend;
pub mod command;
pub mod detect;
pub mod extract;
pub mod ini;
pub mod parse;
pub mod password;
pub mod process;
pub mod source;
mod tool;

// The tree they pack has symbolic links.
#[cfg(test)]
mod tests;

use std::{io, path::Path};

use dc_core::{operation::OpError, source::SourceError};

pub use backend::{MultiArcBackend, MultiArcTestOperation};
pub use extract::{MultiArcExtractOperation, WorkDir, extract_entry};
pub use ini::{DEFAULT_INI, MultiArcAddon, MultiArcFlags, MultiArcList};
pub use password::PasswordPrompt;
pub use source::MultiArcFileSource;

/// What can go wrong with an external archiver.
#[derive(Debug, thiserror::Error)]
pub enum MultiArcError {
    /// Neither `Archiver` nor a fallback was found.
    #[error("{addon}: the archiver is not installed (looked for {programs})")]
    ProgramNotFound {
        /// The addon.
        addon: String,
        /// What was looked for.
        programs: String,
    },
    /// The addon has no command for this.
    #[error("{addon}: no command to {what}")]
    NoCommand {
        /// The addon.
        addon: String,
        /// What it cannot do.
        what: String,
    },
    /// The program did not start.
    #[error("{}: {source}", program.display())]
    Spawn {
        /// The program.
        program: std::path::PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// It ended with an exit code above the addon's `%E` level, or by a
    /// signal.
    #[error("{addon}: the archiver failed (exit code {}){}", code.map_or("none".into(), |c| c.to_string()), if message.is_empty() { String::new() } else { format!(": {message}") })]
    Failed {
        /// The addon.
        addon: String,
        /// Its exit code; `None` for a signal.
        code: Option<i32>,
        /// What it wrote to standard error.
        message: String,
    },
    /// It asks for a password, and nobody can be asked here (ADR-000110).
    #[error("{addon}: the archive needs a password; open it in a panel first to give it")]
    PasswordNeeded {
        /// The addon.
        addon: String,
    },
    /// The archiver did something else than asked.
    #[error("{addon}: {reason}")]
    Wrong {
        /// The addon.
        addon: String,
        /// What.
        reason: String,
    },
    /// Cancelled.
    #[error("cancelled")]
    Cancelled,
    /// An I/O error of our own (temporary files, list files).
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<MultiArcError> for io::Error {
    fn from(err: MultiArcError) -> Self {
        match err {
            MultiArcError::Io(err) => err,
            MultiArcError::Cancelled => io::Error::new(io::ErrorKind::Interrupted, "cancelled"),
            MultiArcError::ProgramNotFound { .. } => {
                io::Error::new(io::ErrorKind::NotFound, err.to_string())
            }
            err => io::Error::other(err.to_string()),
        }
    }
}

impl MultiArcError {
    /// As an operation's error about `archive`.
    pub fn into_op_error(self, archive: &Path) -> OpError {
        match self {
            Self::Cancelled => OpError::Aborted,
            err => OpError::Io {
                path: archive.to_owned(),
                source: err.into(),
            },
        }
    }

    /// As a file source's error about `archive`.
    pub fn into_source_error(self, archive: &Path) -> SourceError {
        SourceError::Io {
            path: archive.to_owned(),
            source: self.into(),
        }
    }
}
