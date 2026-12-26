// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Sorting, view and column set remembered per folder (ADR-000100).
//!
//! [`FolderViews`] holds what the user chose for folders. Local folders are
//! kept in `folders.toml` ([`folders_file`]); folders in archives, on servers
//! and in file system plugins only for the running session. Which folder
//! gets which setting is decided by [`FolderViews::resolve`]: its own entry,
//! else (option `inherit = "parent"`) the nearest parent's, else the default.
//!
//! No UI types here: the sort is kept as the key of the UI's sort column.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{ConfigError, PanelView};

/// Where the remembered local folders are kept, beside the settings file.
pub fn folders_file(settings: &Path) -> PathBuf {
    settings.with_file_name("folders.toml")
}

/// Where a folder without an entry of its own gets its setting from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Inherit {
    /// The default view.
    #[default]
    Default,
    /// The view of the nearest parent folder that has one, else the default.
    Parent,
}

/// How a folder is shown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct FolderView {
    /// Columns, brief or thumbnails.
    pub view: PanelView,
    /// The sort column's key (`name`, `ext`, `size`, `date`, …).
    pub sort: String,
    /// Sort descending.
    pub descending: bool,
    /// The column set's name; empty: the first one.
    pub column_set: String,
}

impl Default for FolderView {
    fn default() -> Self {
        Self {
            view: PanelView::Columns,
            sort: "name".into(),
            descending: false,
            column_set: String::new(),
        }
    }
}

/// The options of the feature (`[folder-views]` in `settings.toml`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct FolderViewOptions {
    /// Remember anything at all; off: a tab keeps its view and sort from
    /// folder to folder.
    pub remember: bool,
    /// What a folder without an entry of its own shows.
    pub inherit: Inherit,
    /// How many local folders are kept in the file; the longest unused go
    /// first.
    pub max_folders: usize,
    /// The view of a folder nobody changed.
    pub default: FolderView,
}

impl Default for FolderViewOptions {
    fn default() -> Self {
        Self {
            remember: true,
            inherit: Inherit::Default,
            max_folders: 2000,
            default: FolderView::default(),
        }
    }
}

/// A folder as the store knows it: the place it is in (`""` for local
/// folders, else the archive, server or plugin) and its absolute path
/// there, with `/` as separator and without a trailing one.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FolderKey {
    scope: String,
    path: String,
}

impl FolderKey {
    /// A local folder. Not resolved through links, so no disk access.
    /// Names that are not UTF-8 cannot go in the TOML file; those are
    /// session-only.
    pub fn local(path: &Path) -> Self {
        match path.to_str() {
            Some(text) => Self {
                scope: String::new(),
                path: normalize(text),
            },
            None => Self {
                scope: "lossy:".into(),
                path: normalize(&path.to_string_lossy()),
            },
        }
    }

    /// A folder in `scope` (an archive, a server, a plugin: any text that
    /// names it and nothing else does).
    pub fn scoped(scope: impl Into<String>, path: &str) -> Self {
        Self {
            scope: scope.into(),
            path: normalize(path),
        }
    }

    /// Whether the entry goes to the file.
    fn is_persistent(&self) -> bool {
        self.scope.is_empty()
    }

    /// The folder above, within the same scope.
    pub fn parent(&self) -> Option<Self> {
        let path = parent_path(&self.path)?;
        Some(Self {
            scope: self.scope.clone(),
            path,
        })
    }

    /// Whether `self` is below `ancestor` (not equal).
    fn is_below(&self, ancestor: &Self) -> bool {
        if self.scope != ancestor.scope || self.path.len() <= ancestor.path.len() {
            return false;
        }
        let Some(rest) = self.path.strip_prefix(&ancestor.path) else {
            return false;
        };
        ancestor.path.ends_with('/') || rest.starts_with('/')
    }
}

/// `/` as separator, no trailing separator (except for a root); lower case
/// on Windows, where names do not distinguish case.
fn normalize(path: &str) -> String {
    let mut text = if cfg!(windows) {
        path.replace('\\', "/").to_lowercase()
    } else {
        path.to_owned()
    };
    while text.len() > 1 && text.ends_with('/') && !text.ends_with(":/") {
        text.pop();
    }
    if text.is_empty() {
        text.push('/');
    }
    text
}

fn parent_path(path: &str) -> Option<String> {
    if path == "/" || path.ends_with(":/") {
        return None;
    }
    let cut = path.rfind('/')?;
    let mut parent = path[..cut].to_owned();
    if parent.is_empty() || parent.ends_with(':') {
        parent.push('/');
    }
    Some(parent)
}

/// What a folder shows and whether that is its own choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    /// The view.
    pub view: FolderView,
    /// The folder has an entry of its own (the reset button shows).
    pub own: bool,
}

/// One entry of `folders.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Saved {
    key: String,
    #[serde(flatten)]
    view: FolderView,
    /// When the folder was last entered (seconds since 1970).
    #[serde(default)]
    used: u64,
}

/// The file's contents.
#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    #[serde(default, rename = "folder")]
    folders: Vec<Saved>,
}

#[derive(Clone, Debug)]
struct Entry {
    view: FolderView,
    used: u64,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The remembered folders.
#[derive(Debug, Default)]
pub struct FolderViews {
    /// Local folders, as in the file.
    local: HashMap<String, Entry>,
    /// Everything else, for this run only.
    session: HashMap<FolderKey, FolderView>,
    /// Local folders changed or removed since the last [`Self::take_changes`].
    pending: BTreeMap<String, Option<Entry>>,
    /// Folders entered since then: their `used` goes along with the next
    /// write, visiting alone never makes one.
    visited: HashMap<String, u64>,
}

/// What [`FolderViews::take_changes`] hands to the thread that writes.
#[derive(Debug, Default)]
pub struct Changes {
    pending: BTreeMap<String, Option<Entry>>,
    visited: HashMap<String, u64>,
}

impl Changes {
    /// Nothing to write.
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Reads `path` again, applies the changes to what is there, drops the
    /// longest unused entries beyond `max_folders` and writes the result in
    /// one step. A second running program's changes are thus kept.
    pub fn write(self, path: &Path, max_folders: usize) -> Result<(), ConfigError> {
        if self.is_empty() {
            return Ok(());
        }
        let mut map: HashMap<String, Entry> = match read(path) {
            Ok(Some(map)) => map,
            Ok(None) => HashMap::new(),
            Err(err) => {
                // Better a new file than never saving again.
                tracing::warn!("{err}; starting a new file");
                HashMap::new()
            }
        };
        for (key, used) in self.visited {
            if let Some(entry) = map.get_mut(&key) {
                entry.used = entry.used.max(used);
            }
        }
        for (key, entry) in self.pending {
            match entry {
                Some(entry) => {
                    map.insert(key, entry);
                }
                None => {
                    map.remove(&key);
                }
            }
        }
        let mut folders: Vec<Saved> = map
            .into_iter()
            .map(|(key, e)| Saved {
                key,
                view: e.view,
                used: e.used,
            })
            .collect();
        // Newest first, so truncating drops the longest unused.
        folders.sort_by(|a, b| b.used.cmp(&a.used).then_with(|| a.key.cmp(&b.key)));
        folders.truncate(max_folders);
        crate::settings::write_toml(&File { folders }, path)
    }
}

fn read(path: &Path) -> Result<Option<HashMap<String, Entry>>, ConfigError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ConfigError::Io {
                path: path.to_owned(),
                source,
            });
        }
    };
    let file: File = toml::from_str(&text).map_err(|e| ConfigError::Parse {
        path: path.to_owned(),
        message: e.to_string(),
    })?;
    Ok(Some(
        file.folders
            .into_iter()
            .map(|s| {
                let entry = Entry {
                    view: s.view,
                    used: s.used,
                };
                (s.key, entry)
            })
            .collect(),
    ))
}

impl FolderViews {
    /// Reads `path`; a missing file gives an empty store, a broken one is
    /// logged and does too (and is replaced at the next write).
    pub fn load(path: &Path) -> Self {
        let mut views = Self::default();
        match read(path) {
            Ok(Some(map)) => views.local = map,
            Ok(None) => {}
            Err(err) => tracing::warn!("remembered folders not loaded: {err}"),
        }
        views
    }

    /// How many folders are in the file (those in memory only left out).
    pub fn count(&self) -> usize {
        self.local.len()
    }

    /// The entry `key` has of its own.
    fn own(&self, key: &FolderKey) -> Option<&FolderView> {
        if key.is_persistent() {
            self.local.get(&key.path).map(|e| &e.view)
        } else {
            self.session.get(key)
        }
    }

    /// Whether `key` has an entry of its own.
    pub fn has_own(&self, key: &FolderKey) -> bool {
        self.own(key).is_some()
    }

    /// What `key` would show without an entry of its own.
    pub fn inherited(&self, key: &FolderKey, options: &FolderViewOptions) -> FolderView {
        if options.inherit == Inherit::Parent {
            let mut at = key.parent();
            while let Some(parent) = at {
                if let Some(view) = self.own(&parent) {
                    return view.clone();
                }
                at = parent.parent();
            }
        }
        options.default.clone()
    }

    /// What `key` shows. Entering a folder counts as using it.
    pub fn resolve(&mut self, key: &FolderKey, options: &FolderViewOptions) -> Resolved {
        if key.is_persistent() && self.local.contains_key(&key.path) {
            let used = now();
            self.visited.insert(key.path.clone(), used);
            if let Some(entry) = self.local.get_mut(&key.path) {
                entry.used = used;
            }
        }
        match self.own(key) {
            Some(view) => Resolved {
                view: view.clone(),
                own: true,
            },
            None => Resolved {
                view: self.inherited(key, options),
                own: false,
            },
        }
    }

    /// The user chose `view` for `key`: stored unless it is what the folder
    /// would show anyway, then the folder's entry is dropped. Whether the
    /// folder now has an entry.
    pub fn remember(
        &mut self,
        key: &FolderKey,
        view: FolderView,
        options: &FolderViewOptions,
    ) -> bool {
        if view == self.inherited(key, options) {
            self.forget(key);
            return false;
        }
        if key.is_persistent() {
            let entry = Entry { view, used: now() };
            self.local.insert(key.path.clone(), entry.clone());
            self.pending.insert(key.path.clone(), Some(entry));
        } else {
            self.session.insert(key.clone(), view);
        }
        true
    }

    /// Drops the folder's own entry; whether it had one.
    pub fn forget(&mut self, key: &FolderKey) -> bool {
        if key.is_persistent() {
            let had = self.local.remove(&key.path).is_some();
            if had {
                self.pending.insert(key.path.clone(), None);
            }
            had
        } else {
            self.session.remove(key).is_some()
        }
    }

    /// Drops the entries of the folder and of all folders below it; how
    /// many there were.
    pub fn forget_tree(&mut self, key: &FolderKey) -> usize {
        let mut count = usize::from(self.forget(key));
        if key.is_persistent() {
            let below: Vec<String> = self
                .local
                .keys()
                .filter(|k| FolderKey::scoped("", k).is_below(key))
                .cloned()
                .collect();
            for path in below {
                self.local.remove(&path);
                self.pending.insert(path, None);
                count += 1;
            }
        } else {
            let before = self.session.len();
            self.session.retain(|k, _| !k.is_below(key));
            count += before - self.session.len();
        }
        count
    }

    /// Forgets everything, including what is only in memory; how many local
    /// entries there were.
    pub fn forget_all(&mut self) -> usize {
        let count = self.local.len();
        for (key, _) in self.local.drain() {
            self.pending.insert(key, None);
        }
        self.session.clear();
        count
    }

    /// The changes since the last call, to be written by
    /// [`Changes::write`].
    pub fn take_changes(&mut self) -> Changes {
        Changes {
            pending: std::mem::take(&mut self.pending),
            visited: std::mem::take(&mut self.visited),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(path: &str) -> FolderKey {
        FolderKey::local(Path::new(path))
    }

    fn thumbs() -> FolderView {
        FolderView {
            view: PanelView::Thumbnails,
            sort: "date".into(),
            descending: true,
            column_set: String::new(),
        }
    }

    fn parent_mode() -> FolderViewOptions {
        FolderViewOptions {
            inherit: Inherit::Parent,
            ..Default::default()
        }
    }

    #[test]
    fn unknown_folder_shows_the_default() {
        let mut views = FolderViews::default();
        let shown = views.resolve(&key("/a"), &Default::default());
        assert_eq!(
            shown,
            Resolved {
                view: FolderView::default(),
                own: false
            }
        );
    }

    #[test]
    fn a_change_is_remembered_and_comes_back() {
        let options = FolderViewOptions::default();
        let mut views = FolderViews::default();
        assert!(views.remember(&key("/a"), thumbs(), &options));
        let shown = views.resolve(&key("/a"), &options);
        assert_eq!(shown.view, thumbs());
        assert!(shown.own);
        // Another folder is not touched.
        assert!(!views.resolve(&key("/b"), &options).own);
    }

    #[test]
    fn the_default_is_not_remembered_and_clears_an_entry() {
        let options = FolderViewOptions::default();
        let mut views = FolderViews::default();
        assert!(!views.remember(&key("/a"), FolderView::default(), &options));
        assert!(!views.has_own(&key("/a")));
        views.remember(&key("/a"), thumbs(), &options);
        assert!(!views.remember(&key("/a"), FolderView::default(), &options));
        assert!(!views.has_own(&key("/a")));
        assert_eq!(views.count(), 0);
    }

    #[test]
    fn children_use_the_default_unless_told_to_inherit() {
        let mut views = FolderViews::default();
        let options = FolderViewOptions::default();
        views.remember(&key("/a"), thumbs(), &options);
        assert_eq!(
            views.resolve(&key("/a/b/c"), &options).view,
            FolderView::default()
        );
        let options = parent_mode();
        let shown = views.resolve(&key("/a/b/c"), &options);
        assert_eq!(shown.view, thumbs());
        assert!(!shown.own);
        // A sibling of /a does not inherit it.
        assert_eq!(
            views.resolve(&key("/ab"), &options).view,
            FolderView::default()
        );
    }

    #[test]
    fn nearest_parent_wins() {
        let options = parent_mode();
        let mut views = FolderViews::default();
        let brief = FolderView {
            view: PanelView::Brief,
            ..FolderView::default()
        };
        views.remember(&key("/a"), thumbs(), &options);
        views.remember(&key("/a/b"), brief.clone(), &options);
        assert_eq!(views.resolve(&key("/a/b/c"), &options).view, brief);
        assert_eq!(views.resolve(&key("/a/x"), &options).view, thumbs());
    }

    #[test]
    fn a_child_back_to_the_default_is_an_override_when_inheriting() {
        let options = parent_mode();
        let mut views = FolderViews::default();
        views.remember(&key("/a"), thumbs(), &options);
        // Equal to what /a/b inherits: nothing to store.
        assert!(!views.remember(&key("/a/b"), thumbs(), &options));
        // The default differs from the inherited view: stored.
        assert!(views.remember(&key("/a/b"), FolderView::default(), &options));
        assert_eq!(
            views.resolve(&key("/a/b/c"), &options).view,
            FolderView::default()
        );
    }

    #[test]
    fn the_root_has_no_parent_and_inherits_from_nobody() {
        let options = parent_mode();
        let mut views = FolderViews::default();
        views.remember(&key("/a"), thumbs(), &options);
        assert_eq!(key("/").parent(), None);
        assert_eq!(key("/a").parent(), Some(key("/")));
        assert_eq!(
            views.resolve(&key("/"), &options).view,
            FolderView::default()
        );
        views.remember(&key("/"), thumbs(), &options);
        assert_eq!(views.resolve(&key("/zzz"), &options).view, thumbs());
    }

    #[test]
    fn trailing_slashes_do_not_matter() {
        let options = FolderViewOptions::default();
        let mut views = FolderViews::default();
        views.remember(&key("/a/b/"), thumbs(), &options);
        assert!(views.has_own(&key("/a/b")));
    }

    #[test]
    fn archives_and_servers_stay_in_memory_and_stop_at_their_root() {
        let options = parent_mode();
        let mut views = FolderViews::default();
        let zip = |p: &str| FolderKey::scoped("archive:/x/y.zip", p);
        views.remember(&key("/x"), thumbs(), &options);
        // The archive does not inherit from the folder it lies in.
        assert_eq!(
            views.resolve(&zip("/in/side"), &options).view,
            FolderView::default()
        );
        views.remember(&zip("/in"), thumbs(), &options);
        assert_eq!(views.resolve(&zip("/in/side"), &options).view, thumbs());
        assert_eq!(views.count(), 1, "only the local entry counts");
        let changes = views.take_changes();
        assert_eq!(changes.pending.len(), 1);
        assert!(changes.pending.contains_key("/x"));
    }

    #[test]
    fn non_utf8_local_names_are_session_only() {
        #[cfg(unix)]
        {
            use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
            let odd = Path::new(OsStr::from_bytes(b"/a/\xff"));
            let options = FolderViewOptions::default();
            let mut views = FolderViews::default();
            views.remember(&FolderKey::local(odd), thumbs(), &options);
            assert_eq!(views.count(), 0);
            assert!(views.has_own(&FolderKey::local(odd)));
        }
    }

    #[test]
    fn forget_tree_takes_the_folders_below_and_not_siblings() {
        let options = FolderViewOptions::default();
        let mut views = FolderViews::default();
        for p in ["/a", "/a/b", "/a/b/c", "/ab", "/z"] {
            views.remember(&key(p), thumbs(), &options);
        }
        assert_eq!(views.forget_tree(&key("/a")), 3);
        assert!(views.has_own(&key("/ab")) && views.has_own(&key("/z")));
        assert_eq!(views.count(), 2);
    }

    #[test]
    fn forget_all_clears_both_kinds() {
        let options = FolderViewOptions::default();
        let mut views = FolderViews::default();
        views.remember(&key("/a"), thumbs(), &options);
        views.remember(&FolderKey::scoped("s", "/a"), thumbs(), &options);
        assert_eq!(views.forget_all(), 1);
        assert!(!views.has_own(&FolderKey::scoped("s", "/a")));
    }

    #[test]
    fn file_round_trip_and_nothing_written_without_changes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("folders.toml");
        let options = FolderViewOptions::default();
        let mut views = FolderViews::default();
        views.take_changes().write(&file, 10).unwrap();
        assert!(!file.exists(), "no change, no file");
        views.remember(&key("/a"), thumbs(), &options);
        views.take_changes().write(&file, 10).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("key = \"/a\"") && text.contains("view = \"thumbnails\""));
        let mut again = FolderViews::load(&file);
        assert_eq!(again.resolve(&key("/a"), &options).view, thumbs());
    }

    #[test]
    fn writing_keeps_what_another_program_wrote() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("folders.toml");
        let options = FolderViewOptions::default();
        let mut one = FolderViews::default();
        let mut two = FolderViews::default();
        one.remember(&key("/one"), thumbs(), &options);
        two.remember(&key("/two"), thumbs(), &options);
        one.take_changes().write(&file, 10).unwrap();
        two.take_changes().write(&file, 10).unwrap();
        let loaded = FolderViews::load(&file);
        assert_eq!(loaded.count(), 2);
        // And a removal reaches the file too.
        two.forget(&key("/two"));
        two.take_changes().write(&file, 10).unwrap();
        let loaded = FolderViews::load(&file);
        assert!(loaded.has_own(&key("/one")) && !loaded.has_own(&key("/two")));
    }

    #[test]
    fn the_longest_unused_go_beyond_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("folders.toml");
        let options = FolderViewOptions::default();
        let mut views = FolderViews::default();
        for (i, p) in ["/old", "/mid", "/new"].into_iter().enumerate() {
            views.remember(&key(p), thumbs(), &options);
            views.local.get_mut(p).unwrap().used = 100 + i as u64;
            views.pending.get_mut(p).unwrap().as_mut().unwrap().used = 100 + i as u64;
        }
        views.take_changes().write(&file, 2).unwrap();
        let loaded = FolderViews::load(&file);
        assert!(!loaded.has_own(&key("/old")));
        assert!(loaded.has_own(&key("/mid")) && loaded.has_own(&key("/new")));
    }

    #[test]
    fn visiting_alone_writes_nothing() {
        let options = FolderViewOptions::default();
        let mut views = FolderViews::default();
        views.remember(&key("/a"), thumbs(), &options);
        let _ = views.take_changes();
        views.resolve(&key("/a"), &options);
        assert!(views.take_changes().is_empty());
    }

    #[test]
    fn a_broken_file_is_replaced_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("folders.toml");
        std::fs::write(&file, "this is [not toml").unwrap();
        let options = FolderViewOptions::default();
        let mut views = FolderViews::load(&file);
        assert_eq!(views.count(), 0);
        views.remember(&key("/a"), thumbs(), &options);
        views.take_changes().write(&file, 10).unwrap();
        assert!(FolderViews::load(&file).has_own(&key("/a")));
    }

    #[test]
    fn options_default_and_partial_toml() {
        let options: FolderViewOptions = toml::from_str("inherit = \"parent\"").unwrap();
        assert!(options.remember);
        assert_eq!(options.inherit, Inherit::Parent);
        assert_eq!(options.max_folders, 2000);
        assert_eq!(options.default, FolderView::default());
    }
}
