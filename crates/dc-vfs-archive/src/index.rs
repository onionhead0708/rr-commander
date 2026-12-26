// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The entries of an archive, as a tree (upstream `FArcFileList` and the
//! directory entries added for paths that have none,
//! `doublecmd/src/filesources/uarchivefilesourceutil.pas`).
//!
//! Paths inside an archive are `/`-separated strings without a leading
//! `/`: `"dir/sub/file"`. The root is `""`.

use std::collections::{HashMap, HashSet};

use dc_core::entry::{EntryKind, FileEntry};

/// One entry of an archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// Normalised path inside the archive.
    pub path: String,
    /// Its name, kind, size, time and mode.
    pub entry: FileEntry,
    /// For a tar hard link: the path of the entry it shares data with.
    pub hard_link: Option<String>,
}

/// All entries of an archive, with the directories that only exist as
/// parents of other entries filled in.
#[derive(Clone, Debug, Default)]
pub struct Index {
    items: Vec<Item>,
    by_path: HashMap<String, usize>,
}

/// Makes a stored name safe and canonical: `\` and `/` both separate,
/// `.` and empty parts go, a leading `/` or drive goes. `None` for a name
/// that climbs out with `..` or is empty: such entries are never shown or
/// extracted ("zip slip").
pub fn normalize(name: &str) -> Option<String> {
    let mut parts = Vec::new();
    for part in name.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => return None,
            // A Windows drive ("C:") at the start.
            p if parts.is_empty() && p.len() == 2 && p.ends_with(':') => {}
            p => parts.push(p),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// The parent of `path` (`""` for a top-level entry).
pub fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

/// The last component of `path`.
pub fn name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

/// `base/rel`, or `rel` when `base` is the root.
pub fn join(base: &str, rel: &str) -> String {
    if base.is_empty() {
        rel.to_owned()
    } else {
        format!("{base}/{rel}")
    }
}

/// `path` as seen from the directory `base`: `"b/c"` for `"a/b/c"` in `"a"`.
/// Only the name for a path that is not in `base`.
pub fn relative<'p>(base: &str, path: &'p str) -> &'p str {
    if base.is_empty() {
        return path;
    }
    path.strip_prefix(base)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(name(path))
}

/// A directory entry for an implied parent.
pub fn dir_entry(path: &str) -> FileEntry {
    FileEntry {
        name: name(path).into(),
        kind: EntryKind::Dir,
        size: 0,
        modified: None,
        accessed: None,
        created: None,
        mode: None,
        uid: None,
        gid: None,
        attributes: None,
    }
}

impl Index {
    /// Builds the index from entries in archive order. A later entry with
    /// the same path replaces an earlier one (tar appends updates).
    pub fn from_items(raw: impl IntoIterator<Item = Item>) -> Self {
        let mut index = Self::default();
        for item in raw {
            index.insert(item);
        }
        // Parents that have no entry of their own.
        let paths: Vec<String> = index.items.iter().map(|i| i.path.clone()).collect();
        for path in paths {
            let mut p = parent(&path);
            while !p.is_empty() && !index.by_path.contains_key(p) {
                let owned = p.to_owned();
                index.insert(Item {
                    entry: dir_entry(&owned),
                    path: owned,
                    hard_link: None,
                });
                p = parent(p);
            }
        }
        index
    }

    fn insert(&mut self, item: Item) {
        match self.by_path.get(&item.path) {
            Some(&i) => self.items[i] = item,
            None => {
                self.by_path.insert(item.path.clone(), self.items.len());
                self.items.push(item);
            }
        }
    }

    /// All entries, in archive order (implied directories last).
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// The entry at `path`.
    pub fn get(&self, path: &str) -> Option<&Item> {
        self.by_path.get(path).map(|&i| &self.items[i])
    }

    /// Whether `path` is the root or a directory of the archive.
    pub fn is_dir(&self, path: &str) -> bool {
        path.is_empty()
            || self
                .get(path)
                .is_some_and(|i| i.entry.kind == EntryKind::Dir)
    }

    /// The entries directly inside directory `dir`, in archive order.
    pub fn children(&self, dir: &str) -> Vec<FileEntry> {
        self.items
            .iter()
            .filter(|item| parent(&item.path) == dir)
            .map(|item| item.entry.clone())
            .collect()
    }

    /// The given paths and, for directories, everything below them.
    pub fn expand(&self, paths: &[String]) -> HashSet<String> {
        let mut out = HashSet::new();
        for path in paths {
            if path.is_empty() {
                out.extend(self.items.iter().map(|i| i.path.clone()));
                continue;
            }
            let prefix = format!("{path}/");
            for item in &self.items {
                if item.path == *path || item.path.starts_with(&prefix) {
                    out.insert(item.path.clone());
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> Item {
        Item {
            path: path.into(),
            entry: FileEntry {
                kind: EntryKind::File,
                size: 1,
                ..dir_entry(path)
            },
            hard_link: None,
        }
    }

    #[test]
    fn normalize_rejects_escapes() {
        assert_eq!(normalize("a/b/c").as_deref(), Some("a/b/c"));
        assert_eq!(normalize("/a//./b/").as_deref(), Some("a/b"));
        assert_eq!(normalize("a\\b").as_deref(), Some("a/b"));
        assert_eq!(normalize("C:\\x\\y").as_deref(), Some("x/y"));
        assert_eq!(normalize("../evil"), None);
        assert_eq!(normalize("a/../../evil"), None);
        assert_eq!(normalize("./"), None);
    }

    #[test]
    fn implied_parents_and_children() {
        let index = Index::from_items([file("a/b/c.txt"), file("top")]);
        assert!(index.is_dir("a"));
        assert!(index.is_dir("a/b"));
        assert!(!index.is_dir("top"));
        let names = |dir| {
            index
                .children(dir)
                .into_iter()
                .map(|e| e.name.into_string().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(""), vec!["top", "a"]);
        assert_eq!(names("a"), vec!["b"]);
        assert_eq!(names("a/b"), vec!["c.txt"]);
    }

    #[test]
    fn later_entries_replace_earlier_ones() {
        let mut newer = file("x");
        newer.entry.size = 9;
        let index = Index::from_items([file("x"), newer]);
        assert_eq!(index.items().len(), 1);
        assert_eq!(index.get("x").unwrap().entry.size, 9);
    }

    #[test]
    fn expand_takes_whole_directories() {
        let index = Index::from_items([file("a/1"), file("a/b/2"), file("ab")]);
        let got = index.expand(&["a".into()]);
        let mut got: Vec<_> = got.into_iter().collect();
        got.sort();
        assert_eq!(got, vec!["a", "a/1", "a/b", "a/b/2"]);
    }
}
