// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Comparing what an archive contained before and after a plugin changed it
//! (ADR-000069).

use std::{
    collections::{HashMap, HashSet},
    time::{SystemTime, UNIX_EPOCH},
};

use dc_core::entry::EntryKind;
use dc_vfs_archive::{
    index::{normalize, parent},
    pack::{NewItem, Source},
};

use crate::{
    contents::kind,
    names,
    wire::{Header, RawText},
};

/// What tells entries apart: the same name however it is written, also for
/// names the index leaves out.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    path: String,
    /// Names that are not Unicode can look the same.
    raw: Option<RawText>,
}

impl Key {
    pub fn new(name: &RawText) -> Self {
        let text = name.display();
        Self {
            path: normalize(&text).unwrap_or(text),
            raw: (!matches!(name, RawText::Text(_))).then(|| names::trim(name)),
        }
    }
}

/// The directories `path` is in.
fn parents(path: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(parent(path)), |path| Some(parent(path)))
        .take_while(|path| !path.is_empty())
}

/// The headers of an archive by name.
pub struct Snapshot<'h> {
    /// In archive order: an archive can have several entries of one name.
    entries: HashMap<Key, Vec<&'h Header>>,
    /// Directories with something in them, whether they are listed or not.
    parents: HashSet<String>,
    /// Whether any size is given.
    sizes: bool,
}

fn is_dir(header: &Header) -> bool {
    kind(header) == EntryKind::Dir
}

/// Whether the sizes agree as far as they are known.
fn same_size(a: &Header, b: &Header) -> bool {
    !matches!((a.size, b.size), (Some(a), Some(b)) if a != b)
}

/// Whether a listed time is that of a file: to two seconds, as DOS times,
/// and whatever time zone the plugin took it for.
fn same_time(listed: (i64, u32), file: SystemTime) -> bool {
    let file = match file.duration_since(UNIX_EPOCH) {
        Ok(time) => time.as_secs() as i64,
        Err(err) => -(err.duration().as_secs() as i64),
    };
    let apart = listed.0.abs_diff(file);
    apart <= 15 * 3600 && (apart % 900 <= 2 || apart % 900 >= 898)
}

/// What the new listing says about a packed item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// It is there as it should be: a move may delete the local one.
    Safe,
    /// It is there, but the listing does not tell enough to be sure.
    Unsure,
    /// Nothing shows that it was stored: an empty directory is not listed, or
    /// an entry is the same as before.
    NotDone,
}

impl<'h> Snapshot<'h> {
    pub fn new(headers: &'h [Header]) -> Self {
        let mut entries: HashMap<Key, Vec<&Header>> = HashMap::new();
        let mut dirs = HashSet::new();
        for header in headers {
            let key = Key::new(&header.name);
            for dir in parents(&key.path) {
                if !dirs.insert(dir.to_owned()) {
                    break;
                }
            }
            entries.entry(key).or_default().push(header);
        }
        Self {
            entries,
            parents: dirs,
            sizes: headers.iter().any(|h| h.size.is_some_and(|size| size > 0)),
        }
    }

    /// The last entry of this name: the one that counts.
    fn last(&self, key: &Key) -> Option<&'h Header> {
        self.entries.get(key)?.last().copied()
    }

    /// Which entry is missing or has another size in `after`, although it is
    /// not among the `changed` ones, with what is wrong.
    ///
    /// Not missed are older entries of the same name, and the entry of a
    /// directory that is still there through its contents or lost some of
    /// them: some plugins only list directories as parents.
    pub fn lost(&self, after: &Snapshot<'_>, changed: &HashSet<Key>) -> Option<String> {
        let emptied: HashSet<&str> = changed.iter().flat_map(|key| parents(&key.path)).collect();
        self.entries.iter().find_map(|(key, entries)| {
            let before = *entries.last()?;
            if changed.contains(key) {
                return None;
            }
            let now = after.entries.get(key).map_or(&[][..], Vec::as_slice);
            let name = before.name.display();
            if is_dir(before) {
                let there = now.iter().any(|now| is_dir(now))
                    || after.parents.contains(&key.path)
                    || (now.is_empty() && emptied.contains(key.path.as_str()));
                (!there).then(|| format!("lost {name}"))
            } else if now.iter().any(|now| !is_dir(now) && same_size(before, now)) {
                None
            } else if now.is_empty() {
                Some(format!("lost {name}"))
            } else {
                Some(format!("changed {name}"))
            }
        })
    }

    /// The entries of `keys` that are there.
    pub fn those(&self, keys: &HashSet<Key>) -> Vec<&'h Header> {
        let found = keys.iter().filter_map(|key| self.entries.get(key));
        found.flatten().copied().collect()
    }

    /// Looks for the packed `item`, called `name` in the archive, after it
    /// replaced an entry of `before` (if there was one). `alone` if nothing
    /// else was packed. An error says what the plugin did wrong.
    pub fn find(
        &self,
        item: &NewItem,
        name: &RawText,
        alone: bool,
        before: &Snapshot<'_>,
    ) -> Result<Found, String> {
        let key = Key::new(name);
        let only = || {
            (alone && !item.is_dir())
                .then(|| self.only_file(before))
                .flatten()
        };
        let Some(header) = self.last(&key).or_else(only) else {
            if item.is_dir() {
                // Not every format keeps empty directories.
                return Ok(if self.parents.contains(&key.path) {
                    Found::Safe
                } else {
                    Found::NotDone
                });
            }
            return Err(format!("did not add {}", name.display()));
        };
        let kind = kind(header);
        if item.is_dir() != (kind == EntryKind::Dir) {
            return Err(format!("did not add {} as what it is", name.display()));
        }
        if item.is_dir() {
            return Ok(Found::Safe);
        }
        let time_fits = || match (header.modified, item.entry.modified) {
            (Some(listed), Some(file)) => same_time(listed, file),
            _ => false,
        };
        if before.last(&key) == Some(header) && !time_fits() {
            return Ok(Found::NotDone);
        }
        match item.source {
            // As its target it would be safe, but the link is lost.
            Source::Symlink(_) => Ok(match kind {
                EntryKind::Symlink { .. } if item.is_unchanged() => Found::Safe,
                _ => Found::Unsure,
            }),
            _ => match header.size {
                Some(size) if size == item.entry.size => Ok(if item.is_unchanged() {
                    Found::Safe
                } else {
                    Found::Unsure
                }),
                Some(size) if item.is_unchanged() && (size > 0 || self.sizes) => Err(format!(
                    "added {} with {size} instead of {} bytes",
                    name.display(),
                    item.entry.size
                )),
                _ => Ok(Found::Unsure),
            },
        }
    }

    /// The only entry of a new archive, whatever its name: formats for a
    /// single file need not keep it.
    fn only_file(&self, before: &Snapshot<'_>) -> Option<&'h Header> {
        let mut all = self.entries.values().flatten();
        match (all.next(), all.next()) {
            (Some(header), None) if before.entries.is_empty() && !is_dir(header) => Some(header),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(name: &str, size: Option<u64>) -> Header {
        Header {
            name: RawText::Text(name.into()),
            attr: 0,
            size,
            packed: None,
            modified: None,
        }
    }

    fn lost(before: &[Header], after: &[Header], changed: &[&str]) -> Option<String> {
        let changed = changed
            .iter()
            .map(|name| Key::new(&RawText::Text((*name).into())))
            .collect();
        Snapshot::new(before).lost(&Snapshot::new(after), &changed)
    }

    #[test]
    fn what_counts_as_lost() {
        let one = |name: &str| header(name, Some(1));
        let before = [one("a"), one("d/b"), header("e/", None), one("../x")];
        assert_eq!(lost(&before, &before, &[]), None);
        // Written in another way, with the directory listed.
        let after = [one("a"), one("d/"), one("./d\\b"), one("e"), one("../x")];
        assert!(lost(&before, &after, &[]).is_some(), "e is a file now");
        let after = [one("a"), one("d/"), one("./d\\b"), one("e/"), one("../x")];
        assert_eq!(lost(&before, &after, &[]), None);
        assert_eq!(lost(&before, &before[1..], &["a"]), None);
        assert_eq!(lost(&before, &before[1..], &[]).unwrap(), "lost a");
        assert_eq!(lost(&before, &before[..3], &[]).unwrap(), "lost ../x");
        let after = [header("a", Some(2)), one("d/b"), one("e/"), one("../x")];
        assert_eq!(lost(&before, &after, &[]).unwrap(), "changed a");
        let after = [header("a", None), one("d/b"), one("e/"), one("../x")];
        assert_eq!(lost(&before, &after, &[]), None, "size not known");
    }

    #[test]
    fn directories_that_are_only_parents() {
        let before = [
            header("d/", None),
            header("d/e/", None),
            header("d/e/a", None),
        ];
        // Listed no more, as they are empty now.
        assert_eq!(lost(&before, &[], &["d/e/a"]), None);
        // Still there through what is in them.
        assert_eq!(lost(&before, &before[2..], &[]), None);
        assert!(lost(&before[..1], &[], &[]).is_some());
    }

    #[test]
    fn several_entries_of_one_name() {
        let before = [header("a", Some(1)), header("a", Some(2))];
        assert_eq!(lost(&before, &before[1..], &[]), None);
        assert!(lost(&before, &before[..1], &[]).is_some());
    }

    #[test]
    fn times_of_other_zones() {
        let file = UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_001);
        assert!(same_time((1_700_000_000, 0), file));
        assert!(same_time((1_700_007_200, 0), file));
        assert!(!same_time((1_700_000_100, 0), file));
        assert!(!same_time((1_700_090_000, 0), file));
    }
}
