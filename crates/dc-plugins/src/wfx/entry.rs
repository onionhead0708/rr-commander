// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Entries and paths of a file system plugin (upstream
//! `TWfxPluginFileSource.CreateFile`,
//! `doublecmd/src/filesources/wfxplugin/uwfxpluginfilesource.pas`).

use std::{
    ffi::{OsStr, OsString},
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime},
};

use dc_core::entry::{EntryKind, FileEntry};

use crate::{
    contents::system_time,
    header::{WINDOWS_EPOCH, from_windows_time},
    wfx::{
        abi::{
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_UNIX_MODE,
            NO_TIME,
        },
        wire::{Found, Info},
    },
    wire::RawText,
};

const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFLNK: u32 = 0o120000;
const S_IFREG: u32 = 0o100000;

/// An entry with what its plugin said about it.
#[derive(Clone, Debug)]
pub struct Remote {
    pub entry: FileEntry,
    /// `None` if the plugin does not know it; the entry has 0 then.
    pub size: Option<u64>,
    /// For the plugin, when the entry is transferred.
    pub info: Info,
}

impl Remote {
    pub fn is_dir(&self) -> bool {
        self.entry.kind == EntryKind::Dir
    }

    /// Something we put there ourselves, or that must be there.
    pub fn made(name: &OsStr, kind: EntryKind, size: Option<u64>) -> Self {
        Self {
            entry: FileEntry {
                name: name.to_owned(),
                kind,
                size: size.unwrap_or(0),
                modified: None,
                accessed: None,
                created: None,
                mode: None,
                uid: None,
                gid: None,
                attributes: None,
            },
            size,
            info: Info {
                size: size.unwrap_or(u64::MAX),
                modified: NO_TIME,
                attr: 0,
            },
        }
    }
}

impl From<FileEntry> for Remote {
    /// A local entry.
    fn from(entry: FileEntry) -> Self {
        Self {
            size: Some(entry.size),
            info: Info {
                size: entry.size,
                modified: entry.modified.and_then(windows_time).unwrap_or(NO_TIME),
                attr: entry.mode.unwrap_or(0),
            },
            entry,
        }
    }
}

/// `name` if it can be the name of an entry: one plain part of a path that
/// the plugin would get back as it gave it.
fn checked_name(name: RawText) -> Option<OsString> {
    if cfg!(unix) && matches!(name, RawText::Wide(_)) {
        return None;
    }
    let name = name.into_path().into_os_string();
    let bytes = name.as_encoded_bytes();
    let plain = !bytes.contains(&0) && !bytes.iter().any(|&b| std::path::is_separator(b.into()));
    (plain && is_plain(Path::new(&name)) && !name.is_empty()).then_some(name)
}

/// Whether `path` has no `.`, `..` or root in it.
pub fn is_plain(path: &Path) -> bool {
    path.components()
        .all(|part| matches!(part, Component::Normal(_)))
}

fn time(time: u64) -> Option<SystemTime> {
    // The largest signed number is far in the future; more is not a time.
    if time >= i64::MAX as u64 {
        return None;
    }
    system_time(from_windows_time(time)?)
}

/// `time` as `FILETIME`.
pub fn windows_time(time: SystemTime) -> Option<u64> {
    let epoch = SystemTime::UNIX_EPOCH.checked_sub(Duration::from_secs(WINDOWS_EPOCH as u64))?;
    let steps = time.duration_since(epoch).ok()?.as_nanos() / 100;
    u64::try_from(steps).ok().filter(|steps| *steps != 0)
}

impl Remote {
    /// `None` if its name cannot be used.
    pub fn new(found: Found) -> Option<Self> {
        let name = checked_name(found.name)?;
        let dir_flag = found.attr & FILE_ATTRIBUTE_DIRECTORY != 0;
        let link_flag = found.attr & FILE_ATTRIBUTE_REPARSE_POINT != 0;
        let mode = (found.attr & FILE_ATTRIBUTE_UNIX_MODE != 0).then_some(found.mode);
        let file_type = mode.map_or(0, |mode| mode & S_IFMT);
        // Where it points is not known.
        let link = |target_is_dir| EntryKind::Symlink {
            target: PathBuf::new(),
            target_is_dir: Some(target_is_dir),
        };
        let kind = if file_type == S_IFLNK {
            link(dir_flag || link_flag)
        } else if mode.is_none() && link_flag {
            link(dir_flag)
        } else if dir_flag || file_type == S_IFDIR {
            EntryKind::Dir
        } else if matches!(file_type, 0 | S_IFREG) {
            EntryKind::File
        } else {
            EntryKind::Special
        };
        // Negative ones are used for "unknown".
        let size = Some(found.size)
            .filter(|size| *size <= i64::MAX as u64 && !matches!(kind, EntryKind::Symlink { .. }));
        Some(Self {
            entry: FileEntry {
                name,
                size: if kind == EntryKind::Dir {
                    0
                } else {
                    size.unwrap_or(0)
                },
                kind,
                modified: time(found.modified),
                accessed: time(found.accessed),
                created: time(found.created),
                mode: mode.filter(|mode| *mode != 0),
                uid: None,
                gid: None,
                attributes: None,
            },
            size,
            info: Info {
                size: size.unwrap_or(u64::MAX),
                modified: found.modified,
                attr: mode.unwrap_or(found.attr),
            },
        })
    }
}

/// `path` for the plugin.
pub fn wire_path(path: &Path) -> RawText {
    if cfg!(windows) {
        RawText::Text(path.to_string_lossy().replace('/', "\\"))
    } else {
        RawText::from_path(path)
    }
}

/// The directory `path` with a separator at the end, as upstream gives
/// directories to `FsStatusInfo`.
pub fn wire_dir(path: &Path) -> RawText {
    wire_path(&path.join(""))
}

/// `path` below the root of a plugin, without `.` and `..`.
pub fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::from("/");
    for part in path.components() {
        match part {
            Component::Normal(name) => result.push(name),
            Component::ParentDir => {
                result.pop();
            }
            _ => {}
        }
    }
    result
}

/// A path the plugin wants shown.
pub fn plugin_path(path: RawText) -> PathBuf {
    let path = path.into_path();
    if cfg!(windows) {
        normalize(Path::new(&path.to_string_lossy().replace('\\', "/")))
    } else {
        normalize(&path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(name: &str, attr: u32, mode: u32) -> Found {
        Found {
            name: RawText::Text(name.into()),
            attr,
            mode,
            size: 5,
            modified: 0,
            accessed: NO_TIME,
            created: u64::MAX,
        }
    }

    fn kind(attr: u32, mode: u32) -> EntryKind {
        Remote::new(found("a", attr, mode)).unwrap().entry.kind
    }

    fn link(dir: bool) -> EntryKind {
        EntryKind::Symlink {
            target: PathBuf::new(),
            target_is_dir: Some(dir),
        }
    }

    #[test]
    fn kinds() {
        const UNIX: u32 = FILE_ATTRIBUTE_UNIX_MODE;
        assert_eq!(kind(0, 0), EntryKind::File);
        assert_eq!(kind(0x10, 0), EntryKind::Dir);
        assert_eq!(kind(0x410, 0), link(true));
        assert_eq!(kind(0x400, 0), link(false));
        // Without the flag the number is something else.
        assert_eq!(kind(0, S_IFDIR), EntryKind::File);
        assert_eq!(kind(UNIX, S_IFREG | 0o644), EntryKind::File);
        assert_eq!(kind(UNIX, 0o644), EntryKind::File);
        assert_eq!(kind(UNIX, S_IFDIR | 0o755), EntryKind::Dir);
        assert_eq!(kind(UNIX | 0x10, S_IFREG | 0o755), EntryKind::Dir);
        assert_eq!(kind(UNIX, S_IFLNK | 0o777), link(false));
        assert_eq!(kind(UNIX | 0x10, S_IFLNK | 0o777), link(true));
        assert_eq!(kind(UNIX | 0x400, S_IFLNK | 0o777), link(true));
        assert_eq!(kind(UNIX, 0o010644), EntryKind::Special);
    }

    #[test]
    fn names() {
        let ok = |name: &str| Remote::new(found(name, 0, 0)).is_some();
        for name in ["", ".", "..", "/", "a/b", "/a", "a/", "../a", "a\0b"] {
            assert!(!ok(name), "{name:?}");
        }
        for name in ["a", "...", " ", "~", "ä b"] {
            assert!(ok(name), "{name:?}");
        }
        assert!(checked_name(RawText::Wide(vec![0xd800])).is_none() || cfg!(windows));
    }

    #[test]
    fn unknown_values() {
        let remote = Remote::new(found("a", 0, 0)).unwrap();
        let entry = &remote.entry;
        assert_eq!((remote.size, entry.mode), (Some(5), None));
        assert_eq!(entry.modified, None);
        assert_eq!((entry.accessed, entry.created), (None, None));
        for size in [u64::MAX, u64::MAX - 1, 1 << 63] {
            let remote = Remote::new(Found {
                size,
                ..found("a", 0, 0)
            })
            .unwrap();
            assert_eq!((remote.size, remote.entry.size), (None, 0));
            assert_eq!(remote.info.size, u64::MAX);
        }
    }

    #[test]
    fn times() {
        let t = SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_700);
        let windows = windows_time(t).unwrap();
        assert_eq!(windows, 133_444_736_001_234_567);
        assert_eq!(time(windows), Some(t));
        assert_eq!(time(NO_TIME), None);
        assert_eq!(time(0), None);
    }

    #[test]
    fn paths() {
        let path = |p: &str| normalize(Path::new(p));
        assert_eq!(path("a/../b/./c/"), Path::new("/b/c"));
        assert_eq!(path("/../.."), Path::new("/"));
        let wire = |text: &str| {
            let text = text.replace('/', std::path::MAIN_SEPARATOR_STR);
            RawText::Text(text)
        };
        assert_eq!(wire_dir(Path::new("/")), wire("/"));
        assert_eq!(wire_dir(Path::new("/a")), wire("/a/"));
    }
}
