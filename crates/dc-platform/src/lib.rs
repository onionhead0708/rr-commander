// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Icons, open-with, mounts, user names and the file clipboard
//!
//! Platform-specific code lives in cfg(target_os) modules here.

pub mod appearance;
pub mod apps;
pub mod clipboard;
pub mod icons;
#[cfg(target_os = "macos")]
pub mod icons_mac;
#[cfg(target_os = "windows")]
pub mod icons_windows;
/// The icons of the system, where it is asked for each.
#[cfg(target_os = "macos")]
pub use icons_mac as system_icons;
#[cfg(target_os = "windows")]
pub use icons_windows as system_icons;
pub mod launch;
mod magic;
pub mod mounts;
#[cfg(target_os = "windows")]
#[path = "mounts_windows.rs"]
mod mounts_windows;
pub mod preview;
#[cfg(target_os = "linux")]
mod preview_linux;
#[cfg(target_os = "macos")]
mod preview_mac;
pub mod preview_view;
pub mod shell_menu;
#[cfg(target_os = "windows")]
mod shell_windows;
pub mod system;
pub mod thumbnails;
#[cfg(target_os = "macos")]
mod thumbnails_mac;
pub mod users;
