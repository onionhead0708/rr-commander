// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Search (DSX) plugins (ADR-000072): find files with something faster than
//! a walk, such as the database of `locate`. A plugin only names files;
//! [`dc_vfs_local::search::Searcher::run_index`] checks them.
//!
//! [`DsxPlugin`] is a plugin file. Every search has a helper process of its
//! own, so nothing that a plugin reports late gets into the next one.

pub mod abi;
pub(crate) mod module;
mod plugin;
pub(crate) mod wire;

pub use plugin::DsxPlugin;
