// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The trash (upstream `uTrash`, `doublecmd/src/platform/utrash.pas`, the
//! recycle path of `TFileSystemDeleteOperation`, and the trash file sources
//! `filesources/recyclebin/` and `gio` `trash:///`), on the `trash` crate:
//! the freedesktop.org trash on Linux and BSD, the Recycle Bin on Windows,
//! the Finder's trash on macOS.
//!
//! - [`TrashOperation`] moves files to the trash, offering to delete
//!   directly when the trash refuses (all platforms).
//! - [`trashed`] lists, restores and purges trashed items (Linux, BSD,
//!   Windows; macOS offers no API for it).
//!
//! Must not depend on GPUI or any UI crate.

mod put;

#[cfg(any(
    windows,
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
pub mod trashed;

pub use put::{SystemTrash, TrashOperation, TrashOptions, Trasher};

/// A readable message for a `trash` crate error (its `Display` is the
/// `Debug` form).
pub(crate) fn message(err: &trash::Error) -> String {
    match err {
        trash::Error::Unknown { description } => description.clone(),
        trash::Error::Os { description, .. } => description.clone(),
        #[cfg(all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        ))]
        trash::Error::FileSystem { path, source } => format!("{}: {source}", path.display()),
        trash::Error::TargetedRoot => "a root folder cannot be put in the trash".into(),
        trash::Error::CouldNotAccess { target } => format!("cannot access {target}"),
        trash::Error::RestoreCollision { path, .. } => {
            format!("{} already exists", path.display())
        }
        other => format!("{other:?}"),
    }
}
