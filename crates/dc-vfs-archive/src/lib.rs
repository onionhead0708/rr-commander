// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Archives as file sources (upstream `TArchiveFileSource` with the WCX zip
//! and 7z plugins, `doublecmd/src/filesources/uarchivefilesource.pas`,
//! `wcxarchive/`): zip, tar (plain, gzip, bzip2, xz, zstd) and 7z
//! (read-only). Other formats are read by WCX plugins
//! (`dc-plugins`); external archivers described in `multiarc.ini` by
//! [`multiarc`].
//!
//! - [`ArchiveFileSource`] lists an archive like a directory tree.
//! - [`ExtractOperation`] copies entries out, with the same file-exists
//!   rules as a local copy.
//! - [`PackOperation`] copies local files in (creating the archive if
//!   needed); [`DeleteInArchiveOperation`] removes entries. Both rewrite
//!   the archive into a temporary file next to it and replace it at the end,
//!   so a cancelled or failed operation leaves the archive as it was.
//! - [`MoveOutOperation`], [`MoveInOperation`] and
//!   [`ArchiveToArchiveOperation`] move and copy across archives, deleting
//!   only what was copied.
//! - [`ArchiveBackend`] is what these work with: a [`Format`] or a WCX
//!   plugin, for reading and for writing separately ([`ArchiveAccess`]).
//!
//! Must not depend on GPUI or any UI crate.

pub mod backend;
pub mod extract;
pub mod format;
pub mod index;
pub mod multiarc;
pub mod office;
pub mod pack;
pub mod place;
pub mod read;
pub mod replace;
pub mod search;
pub mod source;
mod time;
pub mod transfer;
pub mod verify;
mod write;

pub use backend::{ArchiveAccess, ArchiveBackend};
pub use extract::{ExtractOperation, ExtractOptions, Rename, extract_entry};
pub use format::{Compression, Format};
pub use index::{Index, Item};
pub use search::{ArchiveSearch, OfficeSearch};
pub use source::ArchiveFileSource;
pub use transfer::{
    ArchiveToArchiveOperation, MakeArchiveDirOperation, MoveInOperation, MoveOutOperation,
};
pub use verify::TestArchiveOperation;
pub use write::{DeleteInArchiveOperation, PackOperation, PackOptions};

#[cfg(test)]
mod tests;
