// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! One entry of a listing (upstream `TFile`, `doublecmd/src/ufile.pas`).

use std::{ffi::OsString, path::PathBuf, time::SystemTime};

/// What an entry is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryKind {
    /// A regular file.
    File,
    /// A directory.
    Dir,
    /// A symbolic link. `target_is_dir` is `Some` when the link resolves.
    Symlink {
        /// The link text, as stored.
        target: PathBuf,
        /// Whether the final target is a directory; `None` for a dangling link.
        target_is_dir: Option<bool>,
    },
    /// Anything else: FIFO, socket, device.
    Special,
}

/// One entry of a directory listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    /// The name inside its directory.
    pub name: OsString,
    /// What it is.
    pub kind: EntryKind,
    /// Size in bytes (of the link itself for symlinks).
    pub size: u64,
    /// Last modification time, if known.
    pub modified: Option<SystemTime>,
    /// Last access time, if known.
    pub accessed: Option<SystemTime>,
    /// Creation (birth) time, if the file system reports it.
    pub created: Option<SystemTime>,
    /// Unix mode bits (type and permissions), if the source has them.
    pub mode: Option<u32>,
    /// Owner user id, if the source has one.
    pub uid: Option<u32>,
    /// Owner group id, if the source has one.
    pub gid: Option<u32>,
    /// Windows attributes (`FILE_ATTRIBUTE_*`), if the source has them.
    pub attributes: Option<u32>,
}

impl FileEntry {
    /// A directory, or a link that resolves to one.
    pub fn is_dir_like(&self) -> bool {
        matches!(
            self.kind,
            EntryKind::Dir
                | EntryKind::Symlink {
                    target_is_dir: Some(true),
                    ..
                }
        )
    }

    /// Hidden or a system file on Windows, else a name that starts with a dot.
    pub fn is_hidden(&self) -> bool {
        match self.attributes {
            Some(attributes) => attributes & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0,
            None => self.name.as_encoded_bytes().starts_with(b"."),
        }
    }

    /// The column "Attr": as `drwxr-xr-x` or `-ra-----`; empty where nothing
    /// is known.
    pub fn attributes_text(&self) -> String {
        match (self.mode, self.attributes) {
            (Some(mode), _) => mode_text(mode),
            (None, Some(attributes)) => windows_attributes_text(attributes),
            (None, None) => String::new(),
        }
    }

    /// A symbolic link.
    pub fn is_symlink(&self) -> bool {
        matches!(self.kind, EntryKind::Symlink { .. })
    }
}

/// Values of [`FileEntry::attributes`].
pub const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
/// See [`FILE_ATTRIBUTE_READONLY`].
pub const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
/// See [`FILE_ATTRIBUTE_READONLY`].
pub const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
/// See [`FILE_ATTRIBUTE_READONLY`].
pub const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x20;

/// The attributes with the letters upstream shows and searches them by, and
/// the place of each (`WinAttrStrToFileAttr`, `dcfileattributes.pas`).
pub const WINDOWS_ATTRIBUTES: [(char, usize, u32); 10] = [
    ('d', 0, 0x10),
    // Instead of the `d` of a link to a folder.
    ('l', 0, 0x400),
    ('r', 1, FILE_ATTRIBUTE_READONLY),
    ('a', 2, FILE_ATTRIBUTE_ARCHIVE),
    ('h', 3, FILE_ATTRIBUTE_HIDDEN),
    ('s', 4, FILE_ATTRIBUTE_SYSTEM),
    ('c', 5, 0x800),
    ('e', 5, 0x4000),
    ('t', 6, 0x100),
    ('p', 7, 0x200),
];

/// Windows attributes as `d-a-----` (upstream `FormatNtfsAttributes`).
pub fn windows_attributes_text(attributes: u32) -> String {
    let mut text = ['-'; 8];
    for (letter, at, bit) in WINDOWS_ATTRIBUTES {
        if attributes & bit != 0 {
            text[at] = letter;
        }
    }
    text.iter().collect()
}

/// Unix mode bits as `drwxr-xr-x` (upstream `FormatUnixAttributes`).
pub fn mode_text(mode: u32) -> String {
    let kind = match mode & 0o170000 {
        0o040000 => 'd',
        0o120000 => 'l',
        0o020000 => 'c',
        0o060000 => 'b',
        0o010000 => 'p',
        0o140000 => 's',
        _ => '-',
    };
    let mut out = String::with_capacity(10);
    out.push(kind);
    let bit = |mask: u32, c: char| if mode & mask != 0 { c } else { '-' };
    let exec =
        |x: u32, special: u32, set: char, unset: char| match (mode & x != 0, mode & special != 0) {
            (true, true) => set,
            (false, true) => unset,
            (true, false) => 'x',
            (false, false) => '-',
        };
    out.push(bit(0o400, 'r'));
    out.push(bit(0o200, 'w'));
    out.push(exec(0o100, 0o4000, 's', 'S'));
    out.push(bit(0o040, 'r'));
    out.push(bit(0o020, 'w'));
    out.push(exec(0o010, 0o2000, 's', 'S'));
    out.push(bit(0o004, 'r'));
    out.push(bit(0o002, 'w'));
    out.push(exec(0o001, 0o1000, 't', 'T'));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_attributes() {
        assert_eq!(mode_text(0o040755), "drwxr-xr-x");
        assert_eq!(mode_text(0o104755), "-rwsr-xr-x");
        assert_eq!(mode_text(0o041777), "drwxrwxrwt");
        assert_eq!(mode_text(0o120777), "lrwxrwxrwx");
    }

    #[test]
    fn windows_attributes() {
        assert_eq!(windows_attributes_text(0x80), "--------");
        assert_eq!(windows_attributes_text(0x10 | 0x1 | 0x20), "dra-----");
        assert_eq!(windows_attributes_text(0x410 | 0x2 | 0x4), "l--hs---");
        assert_eq!(windows_attributes_text(0x4000 | 0x100 | 0x200), "-----etp");
    }
}
