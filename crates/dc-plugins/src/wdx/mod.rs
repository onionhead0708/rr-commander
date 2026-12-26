// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Content (WDX) plugins (ADR-000071): more about files than the file system
//! knows, for columns, searches and renaming.
//!
//! - [`WdxPlugin`] is a plugin file.
//! - [`WdxSession`] is a plugin in use, with one lasting helper process. It
//!   says which fields there are ([`WdxInfo`]) and gives their [`Value`]s.
//! - [`DetectString`] tells for which files a plugin should be asked.
//!
//! A plugin is a library, or a script in Lua (ADR-000074).
//!
//! Not supported: changing values.

pub mod abi;
mod buffer;
pub(crate) mod decode;
mod detect;
pub(crate) mod lua;
pub(crate) mod module;
mod plugin;
pub(crate) mod serve;
mod session;
mod value;
pub(crate) mod wire;

pub use detect::{DetectError, DetectString, FileFacts};
pub use plugin::WdxPlugin;
pub use session::WdxSession;
pub use value::{Date, Time, Value};
pub use wire::{FieldKind, WdxField, WdxInfo};
