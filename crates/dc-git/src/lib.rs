// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Git repositories, read with the user's own `git` program (ADR-000172).
//! No UI. Everything here blocks: call it from a worker.

mod actions;
mod blob;
mod branch;
mod commit;
mod history;
pub mod ignore;
mod merge;
mod remote;
pub mod repo;
pub mod run;
mod snapshot;
mod stash;
pub mod status;
mod talk;
mod web;

pub use actions::{Change, Discard, Kind};
pub use blob::Version;
pub use branch::Switch;
pub use commit::Last;
pub use history::Revision;
pub use merge::{Sides, has_marks};
pub use remote::{Destination, Join, Joined, Pulled, Push, Pushed, Upstream};
pub use repo::{Activity, Place, Repo, find, is_repository};
pub use run::{Git, GitError};
pub use snapshot::{Name, Named, Snapshot};
pub use stash::{Applied, Stashed};
pub use status::{Head, Mark, State, Status};
pub use talk::Talk;
pub use web::{clone_name, repository_name};
