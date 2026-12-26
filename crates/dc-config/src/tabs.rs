// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Saved tabs and Favorite Tabs (upstream `TFavoriteTabsList`,
//! `doublecmd/src/ufavoritetabs.pas`, and `TfrmMain.SaveTabsXml` /
//! `LoadTheseTabsWithThisConfig`, `doublecmd/src/fmain.pas`).
//!
//! Upstream keeps the list flat with start-menu / end-menu markers in
//! `favoritetabs.xml` and the tabs of each entry under `ActualTabs`; we keep
//! a tree whose entries hold their tabs.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::ConfigError;
use crate::tree::{self, ItemPath, TreeItem};

/// Upstream `TTabLockState`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TabLock {
    /// `tlsNormal`.
    #[default]
    Normal,
    /// `tlsPathLocked`.
    Locked,
    /// `tlsPathResets`: locked, directory changes allowed.
    Resets,
    /// `tlsDirsInNewTab`: locked, directories open in a new tab.
    DirsInNewTab,
}

impl TabLock {
    /// From upstream's ordinal.
    pub fn from_upstream(value: i64) -> Self {
        match value {
            1 => Self::Locked,
            2 => Self::Resets,
            3 => Self::DirsInNewTab,
            _ => Self::Normal,
        }
    }

    /// Upstream's ordinal.
    pub fn index(self) -> i64 {
        match self {
            Self::Normal => 0,
            Self::Locked => 1,
            Self::Resets => 2,
            Self::DirsInNewTab => 3,
        }
    }

    fn is_normal(&self) -> bool {
        *self == Self::Normal
    }
}

/// One saved tab.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct SavedTab {
    /// The directory (as the path bar shows it; archives too).
    pub path: String,
    /// A title the user gave the tab.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// Lock state.
    #[serde(skip_serializing_if = "TabLock::is_normal")]
    pub lock: TabLock,
    /// The directory a locked tab returns to, if not `path`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub lock_path: String,
    /// Directory history, oldest first, with `path` at `history_pos`;
    /// empty when not saved.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<String>,
    /// Position of `path` in `history`.
    #[serde(skip_serializing_if = "is_zero")]
    pub history_pos: usize,
    /// Sort column name (`name`, `ext`, `size`, `date`, `attr`) and
    /// direction; empty keeps the default.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sort: String,
    /// Sort descending.
    #[serde(skip_serializing_if = "is_false")]
    pub descending: bool,
    /// The panel's column set (upstream `ColumnsSet`); empty: the first.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub column_set: String,
    /// The panel's view mode (upstream `FileView/Type`).
    #[serde(skip_serializing_if = "crate::PanelView::is_default")]
    pub view: crate::PanelView,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The tabs of one side.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct SavedSide {
    /// The active tab.
    pub active: usize,
    /// The tabs, left to right.
    pub tabs: Vec<SavedTab>,
}

/// The tabs of both sides.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct SavedTabs {
    /// Left side.
    pub left: SavedSide,
    /// Right side.
    pub right: SavedSide,
}

/// History entries kept per tab when the open tabs are written.
const OPEN_HISTORY: usize = 50;

/// Where the main window was (upstream `MainWindow/Position`), in logical
/// pixels.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct WindowPlace {
    /// Size of the contents, without a title bar of the system. While the
    /// window is maximised or full screen, the size it goes back to.
    pub width: u32,
    /// See `width`.
    pub height: u32,
    /// Top left corner of the window on `display`, where windows may be
    /// placed (not on Wayland).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<(i32, i32)>,
    /// The screen's UUID.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub display: String,
    /// It filled the screen.
    pub maximized: bool,
    /// It was in full screen mode.
    pub full_screen: bool,
}

/// The tabs open when the program ended (upstream `tabs.xml`), and the
/// window's place, in a file of their own: they change all the time, the
/// settings do not.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct OpenTabs {
    /// The right side was the active one (upstream `ActiveRight`).
    pub active_right: bool,
    /// The main window.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowPlace>,
    /// The tabs.
    #[serde(flatten)]
    pub tabs: SavedTabs,
}

impl OpenTabs {
    /// Reads `path`; `None` when there is no such file.
    pub fn load(path: &Path) -> Result<Option<Self>, ConfigError> {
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
        toml::from_str(&text)
            .map(Some)
            .map_err(|e| ConfigError::Parse {
                path: path.to_owned(),
                message: e.to_string(),
            })
    }

    /// Writes `path`, replacing it in one step.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        crate::settings::write_toml(self, path)
    }

    /// Drops the history entries furthest from the current one.
    pub fn trim_history(&mut self) {
        let sides = [&mut self.tabs.left, &mut self.tabs.right];
        for tab in sides.into_iter().flat_map(|side| &mut side.tabs) {
            if tab.history.len() <= OPEN_HISTORY {
                continue;
            }
            let last = tab.history.len() - OPEN_HISTORY;
            let first = (tab.history_pos + 1)
                .saturating_sub(OPEN_HISTORY / 2 + 1)
                .min(last);
            tab.history = tab.history.split_off(first);
            tab.history.truncate(OPEN_HISTORY);
            tab.history_pos -= first;
        }
    }
}

/// Where saved tabs go, or which side keeps its tabs (upstream
/// `TTabsConfigLocation`; the order is upstream's ordinals).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TabsTarget {
    /// `tclLeft`.
    Left,
    /// `tclRight`.
    Right,
    /// `tclActive`.
    Active,
    /// `tclInactive`.
    Inactive,
    /// `tclBoth`.
    Both,
    /// `tclNone`.
    None,
}

impl TabsTarget {
    /// All values in upstream's order.
    pub const ALL: [Self; 6] = [
        Self::Left,
        Self::Right,
        Self::Active,
        Self::Inactive,
        Self::Both,
        Self::None,
    ];

    /// From upstream's ordinal.
    pub fn from_upstream(value: i64) -> Option<Self> {
        usize::try_from(value)
            .ok()
            .and_then(|i| Self::ALL.get(i).copied())
    }

    /// From a command's parameter (`cm_LoadTabs`).
    pub fn from_name(name: &str) -> Option<Self> {
        const NAMES: [&str; 6] = ["left", "right", "active", "inactive", "both", "none"];
        let at = NAMES.iter().position(|n| n.eq_ignore_ascii_case(name))?;
        Some(Self::ALL[at])
    }

    /// Upstream's ordinal.
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&t| t == self).unwrap_or(0)
    }

    /// With active/inactive resolved; `left_active` says which side is
    /// active (upstream step 1 of `LoadTheseTabsWithThisConfig`).
    pub fn resolve(self, left_active: bool) -> Self {
        match (self, left_active) {
            (Self::Active, true) | (Self::Inactive, false) => Self::Left,
            (Self::Active, false) | (Self::Inactive, true) => Self::Right,
            (other, _) => other,
        }
    }

    /// Whether this (resolved) target covers the left side.
    pub fn has_left(self) -> bool {
        matches!(self, Self::Left | Self::Both)
    }

    /// Whether this (resolved) target covers the right side.
    pub fn has_right(self) -> bool {
        matches!(self, Self::Right | Self::Both)
    }
}

/// Where a new favorite goes (upstream `TPositionWhereToAddFavoriteTabs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FavoriteWhere {
    /// `afte_First`.
    First,
    /// `afte_Last`.
    #[default]
    Last,
    /// `afte_Alphabetical`: before the first entry sorting after it.
    Alphabetical,
}

impl FavoriteWhere {
    /// From upstream's ordinal.
    pub fn from_upstream(value: i64) -> Self {
        match value {
            0 => Self::First,
            2 => Self::Alphabetical,
            _ => Self::Last,
        }
    }
}

/// A saved set of tabs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct FavoriteSetup {
    /// Its name in the menus.
    pub name: String,
    /// A unique ID (upstream `UniqueID`, a GUID).
    pub id: String,
    /// Where the saved left tabs go.
    pub left_to: TabsTarget,
    /// Where the saved right tabs go.
    pub right_to: TabsTarget,
    /// Which side keeps its tabs (the new ones are added).
    pub keep: TabsTarget,
    /// Save the directory history; also re-saves the entry before another
    /// one is loaded (upstream `SaveDirHistory`).
    pub save_history: bool,
    /// The tabs.
    #[serde(default)]
    pub tabs: SavedTabs,
}

/// One entry of the Favorite Tabs list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum FavoriteItem {
    /// `fte_ACTUALFAVTABS`.
    Tabs(FavoriteSetup),
    /// `fte_SEPARATOR`.
    Separator,
    /// `fte_STARTMENU` … `fte_ENDMENU`.
    Menu {
        /// Menu caption.
        name: String,
        /// Its entries.
        #[serde(default)]
        items: Vec<FavoriteItem>,
    },
}

impl TreeItem for FavoriteItem {
    fn children(&self) -> Option<&Vec<Self>> {
        match self {
            Self::Menu { items, .. } => Some(items),
            _ => None,
        }
    }

    fn children_mut(&mut self) -> Option<&mut Vec<Self>> {
        match self {
            Self::Menu { items, .. } => Some(items),
            _ => None,
        }
    }
}

/// What a double click on a folder tab does (upstream
/// `TTabsOptionsDoubleClick`; its favorite-tabs and tab-menu actions are
/// not there yet and import as closing).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TabDoubleClick {
    /// `tadc_Nothing`.
    Nothing,
    /// `tadc_CloseTab`.
    #[default]
    CloseTab,
}

/// Options of the folder tabs (upstream `Tabs` node, `gDirTab*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct FolderTabs {
    /// Show the tab row with a single tab too (`tb_always_visible`;
    /// upstream's default is on, dblcmdr keeps its look: off).
    pub always_visible: bool,
    /// Cut titles longer than [`Self::title_limit`] characters
    /// (`tb_text_length_limit`).
    pub limit_title: bool,
    /// `gDirTabLimit`.
    pub title_limit: u32,
    /// Mark locked tabs with `*` (`tb_show_asterisk_for_locked`).
    pub show_asterisk: bool,
    /// New tabs go right of the current one, else at the end
    /// (`tb_open_new_near_current`; upstream's default is off, dblcmdr
    /// keeps its behaviour: on).
    pub open_near_current: bool,
    /// `gDirTabActionOnDoubleClick`.
    pub double_click: TabDoubleClick,
}

impl Default for FolderTabs {
    fn default() -> Self {
        Self {
            always_visible: false,
            limit_title: false,
            title_limit: 32,
            show_asterisk: true,
            open_near_current: true,
            double_click: TabDoubleClick::CloseTab,
        }
    }
}

impl FolderTabs {
    /// From upstream's `Options` set (bit `n` = `n`-th `TTabsOptions`
    /// value), `CharacterLimit` and `ActionOnDoubleClick`.
    pub fn from_upstream(
        options: Option<i64>,
        limit: Option<i64>,
        double_click: Option<i64>,
    ) -> Self {
        let mut tabs = Self::default();
        if let Some(bits) = options {
            let on = |n: u32| bits & (1 << n) != 0;
            tabs.always_visible = on(0);
            tabs.limit_title = on(3);
            tabs.open_near_current = on(7);
            tabs.show_asterisk = on(8);
        }
        if let Some(limit) = limit.and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0) {
            tabs.title_limit = limit;
        }
        if double_click == Some(0) {
            tabs.double_click = TabDoubleClick::Nothing;
        }
        tabs
    }

    /// A tab's title as shown (upstream `TFileViewPage.UpdateTitle`).
    pub fn title(&self, title: &str, locked: bool) -> String {
        let mut title = if self.limit_title && title.chars().count() > self.title_limit as usize {
            let cut: String = title.chars().take(self.title_limit as usize).collect();
            format!("{cut}...")
        } else {
            title.to_owned()
        };
        if locked && self.show_asterisk {
            title.insert_str(0, "* ");
        }
        title
    }
}

/// Favorite Tabs and their options (upstream `FavoriteTabsOptions`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct FavoriteTabs {
    /// Use each entry's targets and kept side when loading
    /// (`gFavoriteTabsUseRestoreExtraOptions`); otherwise left goes left,
    /// right goes right, nothing is kept.
    pub use_restore_options: bool,
    /// Where new entries go (`gWhereToAddNewFavoriteTabs`).
    pub where_to_add: FavoriteWhere,
    /// Open the configuration after saving a new entry.
    pub config_after_save: bool,
    /// Open the configuration after re-saving an entry.
    pub config_after_resave: bool,
    /// New entries: where the left tabs go (`gDefaultTargetPanelLeftSaved`).
    pub default_left_to: TabsTarget,
    /// New entries: where the right tabs go.
    pub default_right_to: TabsTarget,
    /// New entries: which side keeps its tabs.
    pub default_keep: TabsTarget,
    /// New entries: save the directory history.
    pub default_save_history: bool,
    /// The ID of the entry loaded last (`FavTabsLastUniqueID`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_loaded: String,
    /// The entries.
    pub items: Vec<FavoriteItem>,
}

impl Default for FavoriteTabs {
    /// Upstream's defaults (`doublecmd/src/uglobs.pas:2166`).
    fn default() -> Self {
        Self {
            use_restore_options: false,
            where_to_add: FavoriteWhere::Last,
            config_after_save: false,
            config_after_resave: false,
            default_left_to: TabsTarget::Left,
            default_right_to: TabsTarget::Right,
            default_keep: TabsTarget::None,
            default_save_history: false,
            last_loaded: String::new(),
            items: Vec::new(),
        }
    }
}

impl FavoriteTabs {
    /// The entries holding tabs, in menu order.
    pub fn setups(&self) -> Vec<(ItemPath, &FavoriteSetup)> {
        tree::flatten(&self.items)
            .into_iter()
            .filter_map(|(path, item)| match item {
                FavoriteItem::Tabs(setup) => Some((path, setup)),
                _ => None,
            })
            .collect()
    }

    /// The entry at `path`, if it holds tabs.
    pub fn setup(&self, path: &[usize]) -> Option<&FavoriteSetup> {
        match tree::get(&self.items, path)? {
            FavoriteItem::Tabs(setup) => Some(setup),
            _ => None,
        }
    }

    /// The entry at `path`, to change it.
    pub fn setup_mut(&mut self, path: &[usize]) -> Option<&mut FavoriteSetup> {
        match tree::get_mut(&mut self.items, path)? {
            FavoriteItem::Tabs(setup) => Some(setup),
            _ => None,
        }
    }

    /// The entry with `id`.
    pub fn find_id(&self, id: &str) -> Option<ItemPath> {
        if id.is_empty() {
            return None;
        }
        self.setups()
            .into_iter()
            .find(|(_, s)| s.id == id)
            .map(|(p, _)| p)
    }

    /// The first entry named `name` (`GetIndexForSuchFavoriteTabsName`).
    pub fn find_name(&self, name: &str) -> Option<ItemPath> {
        self.setups()
            .into_iter()
            .find(|(_, s)| s.name == name)
            .map(|(p, _)| p)
    }

    /// The entry loaded last.
    pub fn last(&self) -> Option<ItemPath> {
        self.find_id(&self.last_loaded)
    }

    /// The entry before (`up`) or after the one loaded last, in menu order;
    /// none past either end (`GetIndexPreviousLastFavoriteTabsLoaded`).
    pub fn neighbour(&self, up: bool) -> Option<ItemPath> {
        let setups = self.setups();
        let at = setups.iter().position(|(_, s)| s.id == self.last_loaded)?;
        let other = if up { at.checked_sub(1)? } else { at + 1 };
        setups.get(other).map(|(p, _)| p.clone())
    }

    /// Upstream `GetSuggestedParamsForFavoriteTabs`: `attempt` with a
    /// capital first letter, `(1)`, `(2)`, … added while the name is taken.
    pub fn suggest_name(&self, attempt: &str) -> String {
        let mut chars = attempt.chars();
        let base: String = match chars.next() {
            Some(first) => first.to_uppercase().chain(chars).collect(),
            None => String::new(),
        };
        let mut name = base.clone();
        let mut n = 1;
        while self.find_name(&name).is_some() {
            name = format!("{base}({n})");
            n += 1;
        }
        name
    }

    /// A new entry named `name` with the default options, holding `tabs`.
    pub fn new_setup(&self, name: String, id: String, tabs: SavedTabs) -> FavoriteSetup {
        FavoriteSetup {
            name,
            id,
            left_to: self.default_left_to,
            right_to: self.default_right_to,
            keep: self.default_keep,
            save_history: self.default_save_history,
            tabs,
        }
    }

    /// Adds `setup` where the options say and remembers it as loaded
    /// (upstream `SaveNewEntryFavoriteTabs`); gives its path.
    pub fn add(&mut self, setup: FavoriteSetup) -> ItemPath {
        let at = match self.where_to_add {
            FavoriteWhere::First => vec![0],
            FavoriteWhere::Last => vec![self.items.len()],
            FavoriteWhere::Alphabetical => self.alphabetical_place(&setup.name),
        };
        self.last_loaded = setup.id.clone();
        tree::insert(&mut self.items, &at, FavoriteItem::Tabs(setup));
        at
    }

    /// Upstream `GetBestIndexForAlphabeticalNewFavoriteTabs`: before the
    /// first entry whose lowercased name sorts after `name`, else after the
    /// last one, else at the end.
    fn alphabetical_place(&self, name: &str) -> ItemPath {
        let name = name.to_lowercase();
        let mut setups: Vec<(String, ItemPath)> = self
            .setups()
            .into_iter()
            .map(|(p, s)| (s.name.to_lowercase(), p))
            .collect();
        setups.sort_by(|a, b| a.0.cmp(&b.0));
        if let Some((_, path)) = setups.iter().find(|(n, _)| *n > name) {
            return path.clone();
        }
        match setups.last() {
            Some((_, path)) => {
                let mut after = path.clone();
                *after.last_mut().expect("non-empty") += 1;
                after
            }
            None => vec![self.items.len()],
        }
    }

    /// Where an entry's left and right tabs go and which side keeps its
    /// tabs, resolved for `left_active` (fixed left/right/none unless
    /// `use_restore_options`).
    pub fn targets(
        &self,
        setup: &FavoriteSetup,
        left_active: bool,
    ) -> (TabsTarget, TabsTarget, TabsTarget) {
        if self.use_restore_options {
            (
                setup.left_to.resolve(left_active),
                setup.right_to.resolve(left_active),
                setup.keep.resolve(left_active),
            )
        } else {
            (TabsTarget::Left, TabsTarget::Right, TabsTarget::None)
        }
    }

    /// Whether an entry saves its directory history (the entry's flag with
    /// the restore options, the default flag without).
    pub fn saves_history(&self, setup: &FavoriteSetup) -> bool {
        if self.use_restore_options {
            setup.save_history
        } else {
            self.default_save_history
        }
    }
}

/// An entry of upstream's flat `FavoriteTabsList`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstreamFavorite {
    /// `Name`: `-` separator, `-Name` menu start, `--` menu end.
    pub name: String,
    /// `UniqueID`.
    pub id: String,
    /// `DestLeft`, `DestRight`, `ExistingKeep` ordinals.
    pub dest_left: i64,
    /// See `dest_left`.
    pub dest_right: i64,
    /// See `dest_left`.
    pub keep: i64,
    /// `SaveDirHistory`.
    pub save_history: bool,
    /// The tabs from `ActualTabs`.
    pub tabs: SavedTabs,
}

/// Upstream `LoadAllListFromXml`: the flat list with menu markers becomes a
/// tree; a stray end marker is dropped, open menus are closed at the end.
pub fn from_upstream(entries: impl IntoIterator<Item = UpstreamFavorite>) -> Vec<FavoriteItem> {
    let mut stack: Vec<(String, Vec<FavoriteItem>)> = vec![(String::new(), Vec::new())];
    for entry in entries {
        let name = entry.name;
        if name == "-" {
            stack
                .last_mut()
                .expect("root")
                .1
                .push(FavoriteItem::Separator);
        } else if name == "--" {
            if stack.len() > 1 {
                let (name, items) = stack.pop().expect("menu");
                stack
                    .last_mut()
                    .expect("root")
                    .1
                    .push(FavoriteItem::Menu { name, items });
            }
        } else if name.chars().count() > 1 && name.starts_with('-') && !name.starts_with("--") {
            stack.push((name[1..].to_owned(), Vec::new()));
        } else {
            stack
                .last_mut()
                .expect("root")
                .1
                .push(FavoriteItem::Tabs(FavoriteSetup {
                    name,
                    id: entry.id,
                    left_to: TabsTarget::from_upstream(entry.dest_left).unwrap_or(TabsTarget::Left),
                    right_to: TabsTarget::from_upstream(entry.dest_right)
                        .unwrap_or(TabsTarget::Right),
                    keep: TabsTarget::from_upstream(entry.keep).unwrap_or(TabsTarget::None),
                    save_history: entry.save_history,
                    tabs: entry.tabs,
                }));
        }
    }
    while stack.len() > 1 {
        let (name, items) = stack.pop().expect("menu");
        stack
            .last_mut()
            .expect("root")
            .1
            .push(FavoriteItem::Menu { name, items });
    }
    stack.pop().expect("root").1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_tabs_from_upstream() {
        // Upstream's defaults: always visible, confirm close all, asterisk,
        // activate panel, close on double click, reuse, confirm locked,
        // unavailable marker.
        let bits = (1 << 0)
            | (1 << 4)
            | (1 << 8)
            | (1 << 9)
            | (1 << 12)
            | (1 << 14)
            | (1 << 15)
            | (1 << 17);
        let tabs = FolderTabs::from_upstream(Some(bits), Some(20), Some(2));
        assert!(tabs.always_visible && tabs.show_asterisk);
        assert!(!tabs.limit_title && !tabs.open_near_current);
        assert_eq!(tabs.title_limit, 20);
        assert_eq!(tabs.double_click, TabDoubleClick::CloseTab);
        let none = FolderTabs::from_upstream(Some(1 << 3), None, Some(0));
        assert!(none.limit_title && !none.show_asterisk);
        assert_eq!(none.double_click, TabDoubleClick::Nothing);
    }

    #[test]
    fn folder_tab_titles() {
        let mut tabs = FolderTabs {
            limit_title: true,
            title_limit: 4,
            ..FolderTabs::default()
        };
        assert_eq!(tabs.title("Documents", false), "Docu...");
        assert_eq!(tabs.title("Docs", true), "* Docs");
        tabs.show_asterisk = false;
        assert_eq!(tabs.title("Ünïcödé", true), "Ünïc...");
    }

    fn setup(name: &str) -> FavoriteSetup {
        FavoriteTabs::default().new_setup(name.into(), format!("id-{name}"), SavedTabs::default())
    }

    fn up(name: &str) -> UpstreamFavorite {
        UpstreamFavorite {
            name: name.into(),
            id: format!("id-{name}"),
            dest_left: 0,
            dest_right: 1,
            keep: 5,
            save_history: false,
            tabs: SavedTabs::default(),
        }
    }

    #[test]
    fn flat_list_becomes_a_tree() {
        let items = from_upstream(
            [
                "--",
                "Work",
                "-",
                "-Projects",
                "A",
                "-Deep",
                "B",
                "--",
                "--",
                "-Open",
                "C",
            ]
            .map(up),
        );
        let names: Vec<String> = tree::flatten(&items)
            .into_iter()
            .map(|(p, item)| {
                let label = match item {
                    FavoriteItem::Tabs(s) => s.name.clone(),
                    FavoriteItem::Separator => "-".into(),
                    FavoriteItem::Menu { name, .. } => format!("[{name}]"),
                };
                format!("{}{label}", "  ".repeat(p.len() - 1))
            })
            .collect();
        assert_eq!(
            names,
            [
                "Work",
                "-",
                "[Projects]",
                "  A",
                "  [Deep]",
                "    B",
                "[Open]",
                "  C"
            ]
        );
    }

    #[test]
    fn suggested_names() {
        let mut fav = FavoriteTabs::default();
        assert_eq!(fav.suggest_name("src"), "Src");
        fav.add(setup("Src"));
        fav.add(setup("Src(1)"));
        assert_eq!(fav.suggest_name("src"), "Src(2)");
        assert_eq!(fav.suggest_name(""), "");
    }

    #[test]
    fn where_new_entries_go() {
        let mut fav = FavoriteTabs::default();
        fav.add(setup("b"));
        fav.add(setup("d"));
        assert_eq!(fav.last_loaded, "id-d");
        fav.where_to_add = FavoriteWhere::First;
        assert_eq!(fav.add(setup("z")), vec![0]);
        fav.items.push(FavoriteItem::Menu {
            name: "m".into(),
            items: vec![FavoriteItem::Tabs(setup("f"))],
        });
        fav.where_to_add = FavoriteWhere::Alphabetical;
        // Before "d"; inside the menu before "f"; after the last ("z").
        assert_eq!(fav.add(setup("C")), vec![2]);
        assert_eq!(fav.add(setup("e")), vec![4, 0]);
        assert_eq!(fav.add(setup("zz")), vec![1]);
        let order: Vec<&str> = fav
            .setups()
            .into_iter()
            .map(|(_, s)| s.name.as_str())
            .collect();
        assert_eq!(order, ["z", "zz", "b", "C", "d", "e", "f"]);
    }

    #[test]
    fn previous_and_next_do_not_wrap() {
        let mut fav = FavoriteTabs {
            items: vec![
                FavoriteItem::Tabs(setup("a")),
                FavoriteItem::Separator,
                FavoriteItem::Menu {
                    name: "m".into(),
                    items: vec![FavoriteItem::Tabs(setup("b"))],
                },
            ],
            last_loaded: "id-a".into(),
            ..FavoriteTabs::default()
        };
        assert_eq!(fav.neighbour(true), None);
        assert_eq!(fav.neighbour(false), Some(vec![2, 0]));
        fav.last_loaded = "id-b".into();
        assert_eq!(fav.neighbour(false), None);
        fav.last_loaded = "gone".into();
        assert_eq!(fav.neighbour(false), None);
    }

    fn open_tabs(len: usize, pos: usize) -> OpenTabs {
        let history: Vec<String> = (0..len).map(|n| format!("/{n}")).collect();
        let tab = SavedTab {
            path: format!("/{pos}"),
            history,
            history_pos: pos,
            lock: TabLock::Resets,
            title: "a \"b\" = [c]".into(),
            ..SavedTab::default()
        };
        OpenTabs {
            active_right: true,
            window: Some(WindowPlace {
                width: 1300,
                height: 800,
                position: Some((-20, 40)),
                display: "id".into(),
                ..WindowPlace::default()
            }),
            tabs: SavedTabs {
                left: SavedSide::default(),
                right: SavedSide {
                    active: 1,
                    tabs: vec![SavedTab::default(), tab],
                },
            },
        }
    }

    #[test]
    fn open_tabs_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new/tabs.toml");
        assert_eq!(OpenTabs::load(&path).unwrap(), None);
        let open = open_tabs(3, 1);
        open.save(&path).unwrap();
        assert_eq!(OpenTabs::load(&path).unwrap(), Some(open));
        std::fs::write(&path, "left = 3").unwrap();
        assert!(OpenTabs::load(&path).is_err());
    }

    #[test]
    fn a_long_history_is_trimmed_around_the_current_place() {
        for pos in [0, 10, 60, 100, 199] {
            let mut open = open_tabs(200, pos);
            open.trim_history();
            let tab = &open.tabs.right.tabs[1];
            assert_eq!(tab.history.len(), OPEN_HISTORY);
            assert_eq!(tab.history[tab.history_pos], tab.path);
        }
        let mut open = open_tabs(OPEN_HISTORY, 7);
        let before = open.clone();
        open.trim_history();
        assert_eq!(open, before);
    }

    #[test]
    fn restore_targets() {
        let mut fav = FavoriteTabs::default();
        let mut s = setup("a");
        s.left_to = TabsTarget::Inactive;
        s.right_to = TabsTarget::Both;
        s.keep = TabsTarget::Active;
        assert_eq!(
            fav.targets(&s, true),
            (TabsTarget::Left, TabsTarget::Right, TabsTarget::None)
        );
        fav.use_restore_options = true;
        assert_eq!(
            fav.targets(&s, true),
            (TabsTarget::Right, TabsTarget::Both, TabsTarget::Left)
        );
        assert_eq!(TabsTarget::from_upstream(4), Some(TabsTarget::Both));
        assert_eq!(TabsTarget::from_upstream(6), None);
    }
}
