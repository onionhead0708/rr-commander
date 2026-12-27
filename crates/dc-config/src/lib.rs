// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Settings, keymaps and Double Commander config import.
//!
//! Our settings live in one TOML file ([`Settings`], [`config_file`]).
//! A Double Commander configuration can be imported once
//! ([`import_doublecmd`]); its files are only read, never written.
//!
//! Must not depend on GPUI or any UI crate.

pub mod color;
pub mod file_types;
pub mod folders;
pub mod history;
pub mod hotlist;
pub mod import;
pub mod network;
pub mod panel_colors;
pub mod plugins;
pub mod rename;
pub mod search;
pub mod settings;
pub mod tabs;
pub mod toolbar;
pub mod tree;
mod views;

use std::path::{Path, PathBuf};

pub use color::Color;
pub use file_types::{FileAction, FileType};
pub use folders::{
    Changes, FolderKey, FolderView, FolderViewOptions, FolderViews, Inherit, Resolved, folders_file,
};
pub use history::{Histories, SearchHistory};
pub use hotlist::{
    FilenameStyle, HotDir, HotSort, Hotlist, HotlistItem, PathVars, SpecialDir, SpecialKind,
    WhereToAdd,
};
pub use import::{
    Imported, doublecmd_config_dir, export_hotlist_file, export_tabs_file, import_doublecmd,
    import_hotlist_file, import_tabs_file,
};
pub use panel_colors::{PanelColors, PanelPalette, Style};
pub use plugins::{
    ArchivePlugin, ContentPlugin, FileSystemPlugin, PluginKind, Plugins, SearchPlugin,
    doublecmd_program_dir, free_name, parse_extensions, repair_name,
};
pub use settings::{
    Align, AutoRefresh, Behavior, Checksums, Column, ColumnSet, ConfigError, Confirmations,
    ExternalTool, FileColor, FileOperations, FilesView, FolderSorting, Font, Fonts, Git, Hotkey,
    IgnoreList, Layout, Log, Misc, ProgressKind, QuickItems, QuickSearch, Session, Settings,
    Terminal, TerminalCommand, Tooltips,
};
pub use tabs::{
    FavoriteItem, FavoriteSetup, FavoriteTabs, FavoriteWhere, FolderTabs, OpenTabs, SavedSide,
    SavedTab, SavedTabs, TabDoubleClick, TabLock, TabsTarget, WindowPlace,
};
pub use toolbar::{Button, SeparatorStyle, ToolItem, Toolbar};
pub use views::{BriefView, BriefWidth, PanelView, Thumbnails};

/// Where the open tabs are kept, beside the settings file.
pub fn tabs_file(settings: &Path) -> PathBuf {
    settings.with_file_name("tabs.toml")
}

/// Where what was typed is kept, beside the settings file.
pub fn history_file(settings: &Path) -> PathBuf {
    settings.with_file_name("history.toml")
}

/// The folder beside the program that holds the settings of a portable copy,
/// and the file in there that says so (as upstream's `doublecmd.inf`,
/// `doublecmd/src/platform/uglobspaths.pas`, `LoadPaths`).
const PORTABLE: (&str, &str) = ("settings", "portable.txt");

/// The settings file of a portable copy, if the program in `dir` is one.
fn portable_file(dir: &Path) -> Option<PathBuf> {
    let settings = dir.join(PORTABLE.0);
    settings
        .join(PORTABLE.1)
        .is_file()
        .then(|| settings.join("settings.toml"))
}

/// Our settings file for this user: `dblcmdr/settings.toml` in the
/// platform's configuration directory, or beside a portable program.
pub fn config_file() -> Option<PathBuf> {
    let program = std::env::current_exe().ok();
    if let Some(file) = program
        .as_deref()
        .and_then(Path::parent)
        .and_then(portable_file)
    {
        return Some(file);
    }
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let dir = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        home().map(|h| h.join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| home().map(|h| h.join(".config")))
    };
    dir.map(|d| d.join("dblcmdr").join("settings.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_marked_folder_makes_a_portable_copy() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(portable_file(dir.path()), None);
        let settings = dir.path().join("settings");
        std::fs::create_dir(&settings).unwrap();
        assert_eq!(portable_file(dir.path()), None);
        std::fs::write(settings.join("portable.txt"), "").unwrap();
        assert_eq!(
            portable_file(dir.path()),
            Some(settings.join("settings.toml"))
        );
    }
}
