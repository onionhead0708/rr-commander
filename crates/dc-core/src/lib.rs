// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! File model, `FileSource` trait, operations and their events.
//!
//! Must not depend on GPUI or any UI crate (PLAN.md §6, ADR-000006). The core
//! runs on plain threads (ADR-000023): listings and operations run on worker
//! threads, and the UI talks to them through channels. "Ask the user" is a
//! request/response message ([`ask`]).

pub mod ask;
pub mod compare;
pub mod control;
pub mod entry;
pub mod host;
pub mod journal;
pub mod manager;
pub mod mask;
pub mod names;
pub mod operation;
pub mod options;
pub mod params;
pub mod rename;
pub mod slashes;
pub mod source;
pub mod stats;
pub mod sync;
pub mod watch;
#[cfg(windows)]
pub mod windows;

pub use ask::{Answer, Asker, Choice, Question};
pub use control::{Aborted, Control};
pub use entry::{EntryKind, FileEntry};
pub use manager::{ManagerEvent, OperationId, OperationManager, Place, QueueId};
pub use mask::{IgnoreList, MaskList};
pub use operation::{
    OpContext, OpError, OpOutcome, Operation, OperationEvent, OperationHandle, OperationState,
    Progress, spawn_operation,
};
pub use slashes::slashes;
pub use source::{Capabilities, FileSource, Listing, SourceError};
pub use stats::{Statistics, calc_statistics};
pub use watch::{Watch, WatchEvent, WatchFilter, WatchSink};
