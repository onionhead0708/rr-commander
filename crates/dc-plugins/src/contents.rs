// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The headers of an archive as a [`dc_vfs_archive::Index`], with what it
//! takes to find an entry again in the plugin.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};

use dc_core::entry::{EntryKind, FileEntry};
use dc_vfs_archive::{
    Index, Item,
    index::{name, normalize},
};

use crate::wire::{Header, RawText};

/// Where an index entry is in the archive.
#[derive(Clone, Debug)]
pub struct Slot {
    /// Its place among the headers, from 0.
    pub position: u64,
    /// Its name as the plugin gave it.
    pub raw: RawText,
    /// What it counts in the progress: its size, or if the plugin does not
    /// know that, its packed size.
    pub weight: u64,
}

/// What an archive contains.
#[derive(Debug)]
pub struct Contents {
    pub index: Arc<Index>,
    /// By index path; directories that only exist as parents have none.
    pub slots: HashMap<String, Slot>,
    /// The index path of each header; `None` if its name is not used.
    pub paths: Vec<Option<String>>,
}

#[cfg(not(windows))]
mod attributes {
    //! `FileAttr` holds Unix mode bits on Unix (`UnixToWcxFileAttr`,
    //! `dcfileattributes.pas`).
    use super::*;

    /// The mode, unless these are Windows attributes after all: those have
    /// neither a file type nor the owner's read bit.
    pub fn mode(attr: u32) -> Option<u32> {
        (attr & 0o170000 != 0 || attr & 0o400 != 0).then_some(attr)
    }

    pub fn kind(attr: u32) -> EntryKind {
        match (mode(attr), attr & 0o170000) {
            // FILE_ATTRIBUTE_DIRECTORY, as the SDK's documentation has it.
            (None, _) if attr & 0x10 != 0 => EntryKind::Dir,
            (None, _) | (_, 0 | 0o100000) => EntryKind::File,
            (_, 0o040000) => EntryKind::Dir,
            (_, 0o120000) => EntryKind::Symlink {
                // The plugin only knows when it extracts it.
                target: PathBuf::new(),
                target_is_dir: None,
            },
            _ => EntryKind::Special,
        }
    }
}

#[cfg(windows)]
mod attributes {
    use super::*;

    pub fn mode(_: u32) -> Option<u32> {
        None
    }

    pub fn kind(attr: u32) -> EntryKind {
        if attr & 0x10 != 0 {
            EntryKind::Dir
        } else if attr & 0x400 != 0 {
            EntryKind::Symlink {
                target: PathBuf::new(),
                target_is_dir: None,
            }
        } else {
            EntryKind::File
        }
    }
}

pub fn system_time((secs, nanos): (i64, u32)) -> Option<SystemTime> {
    let nanos = Duration::from_nanos(nanos.into());
    let whole = Duration::from_secs(secs.unsigned_abs());
    if secs >= 0 {
        SystemTime::UNIX_EPOCH.checked_add(whole + nanos)
    } else {
        SystemTime::UNIX_EPOCH
            .checked_sub(whole)?
            .checked_add(nanos)
    }
}

/// Whether the entry is a directory, also for plugins that only end its name
/// with a separator (`ReadArchiveImpl`).
pub fn kind(header: &Header) -> EntryKind {
    if header.name.display().ends_with(std::path::is_separator) {
        EntryKind::Dir
    } else {
        attributes::kind(header.attr)
    }
}

impl Slot {
    pub fn new(position: usize, header: &Header) -> Self {
        Self {
            position: position as u64,
            raw: header.name.clone(),
            weight: header.size.or(header.packed).unwrap_or(0),
        }
    }
}

impl Contents {
    pub fn new(headers: &[Header]) -> Self {
        let mut slots: HashMap<String, Slot> = HashMap::new();
        let mut items = Vec::new();
        let mut paths = vec![None; headers.len()];
        for (position, header) in headers.iter().enumerate() {
            let Some(mut path) = normalize(&header.name.display()) else {
                tracing::debug!(name = header.name.display(), "entry name not used");
                continue;
            };
            // Names that are not Unicode can look the same: keep them apart.
            if !matches!(header.name, RawText::Text(_)) {
                let plain = path.clone();
                let mut n = 2;
                while slots.get(&path).is_some_and(|slot| slot.raw != header.name) {
                    path = format!("{plain} ({n})");
                    n += 1;
                }
            }
            let kind = kind(header);
            let size = match kind {
                EntryKind::Dir => 0,
                _ => header.size.unwrap_or(0),
            };
            items.push(Item {
                entry: FileEntry {
                    name: name(&path).into(),
                    kind,
                    size,
                    modified: header.modified.and_then(system_time),
                    accessed: None,
                    created: None,
                    mode: attributes::mode(header.attr),
                    uid: None,
                    gid: None,
                    attributes: None,
                },
                path: path.clone(),
                hard_link: None,
            });
            paths[position] = Some(path.clone());
            // The last of several entries counts, as in the index.
            slots.insert(path, Slot::new(position, header));
        }
        Self {
            index: Arc::new(Index::from_items(items)),
            slots,
            paths,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn header(name: &[u8], attr: u32) -> Header {
        Header {
            name: RawText::from_bytes(name),
            attr,
            size: Some(3),
            packed: None,
            modified: Some((-1, 500_000_000)),
        }
    }

    #[cfg(unix)]
    #[test]
    fn attributes_of_both_worlds() {
        let kind = |attr| super::kind(&header(b"x", attr));
        assert_eq!(kind(0), EntryKind::File);
        assert_eq!(kind(0o644), EntryKind::File);
        assert_eq!(kind(0o100644), EntryKind::File);
        assert_eq!(kind(0o040755), EntryKind::Dir);
        assert_eq!(kind(0o664), EntryKind::File, "0o020 is 0x10");
        assert_eq!(kind(0x10), EntryKind::Dir);
        assert_eq!(kind(0x20), EntryKind::File);
        assert!(matches!(kind(0o120777), EntryKind::Symlink { .. }));
        assert_eq!(kind(0o010644), EntryKind::Special);
        assert_eq!(attributes::mode(0x20), None, "not chmod 040");
        assert_eq!(super::kind(&header(b"dir/", 0)), EntryKind::Dir);
    }

    // Windows shows the names in its old code page.
    #[cfg(unix)]
    #[test]
    fn names() {
        let contents = Contents::new(&[
            header(b"./a/b", 0),
            header(b"../../etc/passwd", 0),
            header(b"a/\xe4", 0),
            header(b"a/\xf6", 0),
            header(b"./a/b", 0),
        ]);
        let mut paths: Vec<_> = contents.index.items().iter().map(|i| &*i.path).collect();
        paths.sort_unstable();
        assert_eq!(paths, ["a", "a/b", "a/\u{fffd}", "a/\u{fffd} (2)"]);
        assert_eq!(contents.slots["a/b"].position, 4, "the last one counts");
        assert_eq!(contents.slots["a/\u{fffd} (2)"].position, 3);
        assert!(!contents.slots.contains_key("a"));
    }

    #[test]
    fn times_before_1970() {
        assert_eq!(
            system_time((-1, 500_000_000)),
            Some(SystemTime::UNIX_EPOCH - Duration::from_millis(500))
        );
        // Out of range for the system: none, no panic.
        let _ = system_time((i64::MIN, 0));
        let _ = system_time((i64::MAX, 999_999_999));
    }
}
