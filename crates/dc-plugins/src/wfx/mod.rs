// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! File system (WFX) plugins (ADR-000070): servers, lists or anything else
//! shown as folders.
//!
//! - [`WfxPlugin`] is a plugin file: what it offers.
//! - [`WfxSession`] is a plugin in use, with one lasting helper process that
//!   panels and operations share. They take turns, one call each.
//! - [`WfxFileSource`] lists; the `Wfx…Operation`s and [`download_file`]
//!   transfer, delete and make folders.
//! - A plugin may have content fields ([`WfxInfo::content`]), propose columns
//!   ([`ViewColumn`]) and give pictures ([`Icon`]), ADR-000075.
//! - [`PluginPasswords`] keeps the plugin's passwords, a [`LogSink`] gets its
//!   messages, and [`crate::PluginPrompts`] answers its questions.

pub mod abi;
mod callbacks;
mod delete;
mod download;
mod engine;
mod entry;
mod find;
pub(crate) mod module;
mod operations;
pub(crate) mod passwords;
mod plugin;
pub(crate) mod serve;
mod session;
mod source;
mod transfer;
mod upload;
mod view;
pub(crate) mod wire;

pub use delete::{WfxDeleteOperation, WfxMakeDirOperation};
pub use operations::{
    WfxCopyMoveOperation, WfxDownloadOperation, WfxUploadOperation, download_file,
};
pub use passwords::{PasswordError, PluginPasswords};
pub use plugin::WfxPlugin;
pub use session::{Executed, Icon, LogKind, LogSink, WfxSession};
pub use source::WfxFileSource;
pub use view::ViewColumn;
pub use wire::WfxInfo;
