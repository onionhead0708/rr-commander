// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Total Commander plugin ABI host (WCX, WFX, WDX, DSX)
//!
//! See the upstream SDK in doublecmd/sdk/.
//!
//! So far there are archive plugins (WCX, ADR-000068, ADR-000069), file
//! system plugins (WFX, ADR-000070; in [`wfx`]) and content plugins (WDX,
//! ADR-000071; in [`wdx`]) and search plugins (DSX, ADR-000072; in [`dsx`]).
//! Lua scripts run as commands are in [`script`] (ADR-000112).
//! Plugins are only loaded in a helper process,
//! which is this program started again: call
//! [`host::run_if_requested`] first in `main`.
//!
//! - [`WcxPlugin`] is a plugin file: what it can do, whether it recognises a
//!   file.
//! - [`WcxFileSource`], [`WcxExtractOperation`], [`WcxTestOperation`] and
//!   [`extract_entry`] are the counterparts of those in `dc-vfs-archive`.
//! - [`WcxBackend`] lets the operations of `dc-vfs-archive` that change
//!   archives work with a plugin.
//! - [`WcxArchiveSearch`] lets Find Files look into archives of plugins.
//! - [`PluginPrompts`] answers what plugins ask the user.
//!
//! Must not depend on GPUI or any UI crate.

pub mod abi;
mod callbacks;
mod client;
mod contents;
pub mod dsx;
mod extract;
mod header;
mod helper;
pub mod host;
mod meter;
mod module;
mod names;
mod plugin;
pub mod prompts;
pub mod script;
mod search;
mod secret;
mod snapshot;
mod source;
mod staging;
mod turns;
mod verify;
pub mod wdx;
pub mod wfx;
mod wire;
mod write;

pub use extract::{WcxExtractOperation, extract_entry};
pub use plugin::{Ending, PackerCaps, PluginError, PluginInfo, WcxPlugin};
pub use prompts::{NoPrompts, PluginPrompts};
pub use search::{WcxArchiveSearch, WcxResolver};
pub use secret::Secret;
pub use source::WcxFileSource;
pub use verify::WcxTestOperation;
pub use write::WcxBackend;
