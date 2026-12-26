// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Git repositories, read with the user's own `git` program (ADR-000160).
//! No UI. Everything here blocks: call it from a worker.

mod blob;
pub mod repo;
pub mod run;
pub mod status;

pub use blob::Version;
pub use repo::{Activity, Place, Repo, find, is_repository};
pub use run::{Git, GitError};
pub use status::{Head, Mark, State, Status};
