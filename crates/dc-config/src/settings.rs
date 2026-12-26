// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Our own settings, stored as TOML. Defaults are upstream's
//! (`doublecmd/src/uglobs.pas`, `SetDefaultConfigGlobs`).

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use dc_core::options::{
    CopyAttributes, DirExists, DuplicateRename, FileExists, PropertyErrors, Symlinks,
};
use serde::{Deserialize, Serialize};

use crate::color::Color;

/// Errors reading or writing settings.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A file could not be read or written.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// The error.
        #[source]
        source: io::Error,
    },
    /// A settings file is not valid TOML for [`Settings`].
    #[error("{path}: {message}")]
    Parse {
        /// The file.
        path: PathBuf,
        /// What is wrong.
        message: String,
    },
}

/// All settings.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Settings {
    /// The program's language: a code such as `de` or `pt_BR`, `en`, or
    /// empty for the system's (upstream `Language/POFileName`).
    pub language: String,
    /// Copy, move, delete.
    pub file_operations: FileOperations,
    /// Key bindings (upstream `shortcuts.scf`).
    pub hotkeys: Vec<Hotkey>,
    /// Column layouts of the file panels (upstream `ColumnsSets`).
    pub column_sets: Vec<ColumnSet>,
    /// The brief view of the file panels.
    pub brief_view: crate::views::BriefView,
    /// The thumbnails view of the file panels.
    pub thumbnails: crate::views::Thumbnails,
    /// Sorting and view remembered per folder (ADR-000100).
    pub folder_views: crate::folders::FolderViewOptions,
    /// Name colours by file type (upstream `FileColors` of `colors.json`).
    pub file_colors: Vec<FileColor>,
    /// Colours of the file panels.
    pub panel_colors: crate::panel_colors::PanelColors,
    /// The directory hotlist (upstream `DirectoryHotList`).
    pub hotlist: crate::hotlist::Hotlist,
    /// The main toolbar (upstream `Toolbars/MainToolbar`).
    pub toolbar: crate::toolbar::Toolbar,
    /// Favorite Tabs (upstream `favoritetabs.xml`, `FavoriteTabsOptions`).
    pub favorite_tabs: crate::tabs::FavoriteTabs,
    /// Folder tab options (upstream `Tabs`).
    pub folder_tabs: crate::tabs::FolderTabs,
    /// Saved Find Files searches (upstream `SearchTemplates`).
    pub search_templates: Vec<crate::search::SearchTemplate>,
    /// Multi-rename options and presets (upstream
    /// `FileOperations/MultiRename`, `MultiRenamePresets`).
    pub multi_rename: crate::rename::MultiRename,
    /// The external diff tool (upstream `Tools/Differ`).
    pub differ: ExternalTool,
    /// The merge tool for git's conflicts; when not enabled, the differ.
    pub merge: ExternalTool,
    /// The external viewer for F3 (upstream `Tools/Viewer`); when not
    /// enabled, the desktop's default application.
    pub viewer: ExternalTool,
    /// The external editor for F4 (upstream `Tools/Editor`); when not
    /// enabled, the default application for text.
    pub editor: ExternalTool,
    /// The terminal commands (upstream `Behaviours/JustRunTerminal`,
    /// `RunInTerminalCloseCmd`, `RunInTerminalStayOpenCmd`).
    pub terminal: Terminal,
    /// Fonts by place (upstream `Fonts`).
    pub fonts: Fonts,
    /// Sorting, dates and sizes in the panels.
    pub files_view: FilesView,
    /// The log file of what was done with files.
    pub log: Log,
    /// The user's actions by file type (upstream `extassoc.xml`).
    pub file_types: Vec<crate::file_types::FileType>,
    /// The checksum dialog.
    pub checksums: Checksums,
    /// Saved servers (upstream `wfx.ini`).
    pub network: crate::network::Network,
    /// Plugins by file extension (upstream `Plugins`).
    pub plugins: crate::plugins::Plugins,
    /// Entries the panels do not show (upstream `IgnoreList` and its
    /// `ignorelist.txt`).
    pub ignore_list: IgnoreList,
    /// When panels follow changes on disk (upstream `AutoRefresh`).
    pub auto_refresh: AutoRefresh,
    /// Quick search and quick filter (upstream `QuickSearch`, `QuickFilter`).
    pub quick_search: QuickSearch,
    /// Which parts of the main window are shown (upstream `Layout`).
    pub layout: Layout,
    /// Miscellaneous (upstream `Behaviours/GoToRoot`, `ShowCurDirTitleBar`).
    pub misc: Misc,
    /// What the session file keeps (upstream Configuration page).
    pub session: Session,
    /// Upstream Behaviors page: drives not to list.
    pub behavior: Behavior,
    /// Tooltips over files (upstream `ToolTips`).
    pub tooltips: Tooltips,
    /// Git repositories (ADR-000172).
    pub git: Git,
    /// Width of the Path column the flat view adds to a set without one
    /// (0: the default).
    #[serde(skip_serializing_if = "is_zero")]
    pub flat_path_width: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Upstream's Behaviors page, the options dblcmdr has.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Behavior {
    /// Masks (`;`-separated) of drives left out of the drive list and the
    /// drive line, matched against the mount point and the device
    /// (`gDriveBlackList`).
    pub hidden_drives: String,
}

/// The last choices of the checksum dialog (upstream keeps them in its
/// history file).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Checksums {
    /// The algorithm's name (upstream `Hash_Type`); empty at first.
    pub algorithm: String,
    /// A checksum file for each file.
    pub per_file: bool,
    /// A checksum file for each folder.
    pub per_folder: bool,
    /// Lines end with CR LF, and paths have `\\`.
    pub windows_format: bool,
}

/// Where directories are among the files (upstream `TSortFolderMode`, stored
/// by number in this order).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FolderSorting {
    /// First, and always by name.
    ByNameFirst,
    /// First, sorted like the files (upstream's default).
    #[default]
    LikeFilesFirst,
    /// Among the files.
    LikeFiles,
}

impl FolderSorting {
    /// From upstream's number; unknown ones give the default.
    pub fn from_upstream(n: i64) -> Self {
        match n {
            0 => Self::ByNameFirst,
            2 => Self::LikeFiles,
            _ => Self::LikeFilesFirst,
        }
    }
}

/// Upstream's "Files views" page: sorting and how files are written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct FilesView {
    /// `file2` before `file10` (`NaturalSorting`).
    pub natural_sorting: bool,
    /// Capital letters before small ones (`CaseSensitivity`).
    pub case_sensitive: bool,
    /// Where directories are (`SortFolderMode`).
    pub folders: FolderSorting,
    /// Date and time, as a Free Pascal pattern (`DateTimeFormat`); empty:
    /// `yyyy-mm-dd hh:nn`.
    pub date_format: String,
    /// Sizes: `FLOAT`, `BYTE`, `KILO`, `MEGA`, `GIGA`, `TERA`, or with
    /// `PERS` before it and units such as MB (`FileSizeFormat`); empty is
    /// `FLOAT`.
    pub size_format: String,
    /// Square brackets around directories (`DirBrackets`).
    pub dir_brackets: bool,
    /// Renaming in the list: the field opens with only the name selected,
    /// not the extension (`RenameSelOnlyName`).
    pub rename_selects_name: bool,
    /// A second, slow click on a file renames it (`InplaceRename`).
    pub rename_on_click: bool,
    /// A click elsewhere takes the new name instead of dropping it
    /// (`RenameConfirmMouse`).
    pub rename_mouse_confirms: bool,
}

impl Default for FilesView {
    fn default() -> Self {
        Self {
            natural_sorting: false,
            case_sensitive: false,
            folders: FolderSorting::default(),
            date_format: String::new(),
            size_format: String::new(),
            dir_brackets: true,
            rename_selects_name: false,
            rename_on_click: false,
            rename_mouse_confirms: false,
        }
    }
}

/// The log file (upstream `Log` node, `TLogOptions`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Log {
    pub enabled: bool,
    /// Empty: `dblcmdr.log` beside the settings.
    pub file: String,
    /// A file a day (`LogFileWithDateInName`).
    pub date_in_name: bool,
    /// Of these, how many stay; 0: all (`Count`).
    pub keep_files: u32,
    /// Copying, moving, links.
    pub files: bool,
    pub delete: bool,
    /// Making and removing directories.
    pub folders: bool,
    pub archives: bool,
    /// Servers and file system plugins.
    pub remote: bool,
    /// Programs started.
    pub programs: bool,
    /// Start and end of dblcmdr.
    pub session: bool,
    pub successes: bool,
    pub errors: bool,
    pub info: bool,
}

impl Default for Log {
    fn default() -> Self {
        Self {
            enabled: false,
            file: String::new(),
            date_in_name: false,
            keep_files: 0,
            files: true,
            delete: true,
            folders: true,
            archives: true,
            remote: true,
            programs: true,
            session: true,
            successes: true,
            errors: true,
            info: true,
        }
    }
}

/// Git repositories in the panels (ADR-000172; upstream has none).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Git {
    /// All of it: without, nothing of git is shown, and git is not run.
    pub enabled: bool,
    /// A bar with git's commands under the toolbar.
    pub toolbar: bool,
    /// Signs on the icons of changed files.
    pub marks: bool,
    /// Files left out by `.gitignore` are drawn paler.
    pub dim_ignored: bool,
    /// A column with the state in words.
    pub column: bool,
    /// Its width (0: the default).
    #[serde(skip_serializing_if = "is_zero")]
    pub column_width: u32,
    /// Also on network drives.
    pub network: bool,
    /// The program; empty: the installed one.
    pub program: String,
    /// Repositories that may name programs for git to run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub trusted: Vec<String>,
}

impl Default for Git {
    fn default() -> Self {
        Self {
            enabled: true,
            toolbar: true,
            marks: true,
            dim_ignored: true,
            column: true,
            column_width: 0,
            network: false,
            program: String::new(),
            trusted: Vec::new(),
        }
    }
}

/// Tooltips over the files of a panel (upstream `ToolTips` node).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Tooltips {
    /// Pointing at a file shows its name, date and size (`ShowToolTipMode`).
    pub files: bool,
}

impl Default for Tooltips {
    fn default() -> Self {
        Self { files: true }
    }
}

/// What `tabs.toml` and `history.toml` keep between runs (upstream `gSaveFolderTabs`,
/// `gSaveWindowState`, `gSaveDirHistory`). Off: neither saved nor
/// restored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Session {
    /// The open folder tabs (`Configuration/FolderTabs Save`).
    pub tabs: bool,
    /// The main window's size and place (`MainWindow/Position Save`).
    pub window: bool,
    /// Each tab's folder history (`History/DirHistory Save`),
    /// and the list of folders visited.
    pub history: bool,
    /// The commands run in the command line (`History/CmdLineHistory Save`).
    pub commands: bool,
    /// The masks typed (`History/FileMaskHistory Save`).
    pub masks: bool,
    /// The other fields of Find Files (`History/SearchReplaceHistory Save`).
    pub search: bool,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            tabs: true,
            window: true,
            history: true,
            commands: true,
            masks: true,
            search: true,
        }
    }
}

/// Upstream's Miscellaneous page, the options dblcmdr has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Misc {
    /// A drive opens at its root, not at the folder last used there
    /// (`gGoToRoot`, default off).
    pub go_to_root: bool,
    /// The window title shows the active folder (`gShowCurDirTitleBar`,
    /// default off).
    pub path_in_title: bool,
}

/// The parts of the main window (upstream `Layout` page,
/// `doublecmd/src/frames/foptionslayout.pas`). The toolbar's switch is
/// `[toolbar] enabled`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Layout {
    /// The panels one above the other (`HorizontalFilePanels`).
    pub horizontal_panels: bool,
    /// Where the divider between the panels is, in thousandths of the room
    /// from the left or the top (upstream `MainSplitterPos`).
    pub splitter: u16,
    /// The folder tree beside the panels (`SeparateTree`).
    pub folder_tree: bool,
    /// Its width in logical pixels.
    pub tree_width: u16,
    /// The menu row (`MainMenu`; macOS has the system menu bar).
    pub main_menu: bool,
    /// The bar with a button per drive (`DriveBar1`).
    pub drive_bar: bool,
    /// One above each panel, else one for the active panel (`DriveBar2`).
    pub two_drive_bars: bool,
    /// The drive button of the drive line (`DrivesListButton Enabled`).
    pub drive_button: bool,
    /// The free space in the drive line (`DriveFreeSpace`).
    pub free_space: bool,
    /// "X free" instead of "X of Y free" (`ShortFormatDriveInfo`).
    pub short_free_space: bool,
    /// A bar of how full the drive is (`DriveIndicator`).
    pub free_space_bar: bool,
    /// The folder tab row (`DirectoryTabs`).
    pub tabs: bool,
    /// The path bar (`CurrentDirectory`).
    pub path_bar: bool,
    /// The column header (`TabHeader`).
    pub column_header: bool,
    /// The status line under each panel (`StatusBar`).
    pub status_bar: bool,
    /// The command line (`CmdLine`).
    pub command_line: bool,
    /// The function key buttons (`KeyButtons`).
    pub function_keys: bool,
    /// The strip of running operations (`PanelOfOperationsInBackground`);
    /// always shown when it is where progress goes.
    pub operations_panel: bool,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            horizontal_panels: false,
            splitter: 500,
            folder_tree: false,
            tree_width: 200,
            main_menu: true,
            drive_bar: true,
            two_drive_bars: true,
            drive_button: true,
            free_space: true,
            short_free_space: true,
            free_space_bar: false,
            tabs: true,
            path_bar: true,
            column_header: true,
            status_bar: true,
            command_line: true,
            function_keys: true,
            operations_panel: true,
        }
    }
}

/// Which entries quick search/filter looks at (`TQuickSearchItems`, stored
/// by number in this order).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QuickItems {
    /// Files; folders are skipped by search and always kept by the filter.
    Files,
    /// Folders; files likewise.
    Folders,
    /// Both (upstream default).
    #[default]
    Both,
}

/// Quick search/filter options (upstream `gQuickSearchOptions`,
/// `gQuickFilterAutoHide`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct QuickSearch {
    /// The typed text starts the name (`qsmBeginning`).
    pub match_beginning: bool,
    /// The typed text ends the name before its extension (`qsmEnding`).
    pub match_ending: bool,
    /// `A` is not `a` (`qscSensitive`).
    pub case_sensitive: bool,
    /// Which entries are looked at (`Items`).
    pub items: QuickItems,
    /// `é` matches `e` (upstream: not `Diacritics`; not saved there).
    pub ignore_accents: bool,
    /// The filter bar hides when the panel's cursor moves away, the filter
    /// staying on (`QuickFilter/AutoHide`).
    pub filter_auto_hide: bool,
}

impl Default for QuickSearch {
    fn default() -> Self {
        Self {
            match_beginning: true,
            match_ending: true,
            case_sensitive: false,
            items: QuickItems::Both,
            ignore_accents: false,
            filter_auto_hide: true,
        }
    }
}

/// Auto refresh (upstream `gWatchDirs`, `gWatchDirsExclude`,
/// `doublecmd/src/fileviews/ufileview.pas:3437` `EnableWatcher`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct AutoRefresh {
    /// Files created, deleted or renamed (`watch_file_name_change`).
    pub names: bool,
    /// Size, times or attributes changed (`watch_attributes_change`).
    pub attributes: bool,
    /// Hold changes back while the main window is in the background and
    /// refresh when it comes back (`watch_only_foreground`).
    pub only_foreground: bool,
    /// Don't watch the folders of `exclude_dirs` (`watch_exclude_dirs`).
    pub exclude: bool,
    /// `;`-separated folders; each covers its sub-folders
    /// (`gWatchDirsExclude`).
    pub exclude_dirs: String,
}

impl Default for AutoRefresh {
    fn default() -> Self {
        Self {
            names: true,
            attributes: true,
            only_foreground: false,
            exclude: false,
            exclude_dirs: String::new(),
        }
    }
}

impl AutoRefresh {
    /// From upstream's `AutoRefresh` node: its `Options` bit set and
    /// `ExcludeDirs`.
    pub fn from_upstream(options: Option<i64>, exclude_dirs: Option<&str>) -> Self {
        let mut out = Self::default();
        if let Some(bits) = options {
            out.names = bits & 1 != 0;
            out.attributes = bits & 2 != 0;
            out.only_foreground = bits & 4 != 0;
            out.exclude = bits & 8 != 0;
        }
        if let Some(dirs) = exclude_dirs {
            out.exclude_dirs = dirs.to_owned();
        }
        out
    }

    /// What to watch in the local folder `dir` (`None`: not a local
    /// folder); empty for an excluded folder (upstream `IsInPathList`).
    pub fn watch_filter(&self, dir: Option<&Path>) -> dc_core::WatchFilter {
        if self.exclude
            && let Some(dir) = dir
            && self
                .exclude_dirs
                .split(';')
                .map(|d| d.trim().trim_end_matches('/'))
                .filter(|d| !d.is_empty())
                .any(|d| dir.starts_with(d))
        {
            return dc_core::WatchFilter::empty();
        }
        let mut filter = dc_core::WatchFilter::empty();
        filter.set(dc_core::WatchFilter::NAMES, self.names);
        filter.set(dc_core::WatchFilter::ATTRIBUTES, self.attributes);
        filter
    }
}

/// The ignore list (upstream `gIgnoreListFileEnabled`, `glsIgnoreList`).
/// The masks live here, not in a file of their own (ADR-000101).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct IgnoreList {
    /// Whether the panels leave out matching entries (upstream default off).
    pub enabled: bool,
    /// One mask list per line, as `dc_core::IgnoreList` reads them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub masks: Vec<String>,
}

/// An external program for a tool (upstream `TExternalToolOptions`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct ExternalTool {
    /// Use [`Self::path`]; otherwise a known tool is looked for.
    pub enabled: bool,
    /// The program (may hold variables such as `$HOME`).
    pub path: String,
    /// Arguments before the files, shell-quoted.
    pub parameters: String,
    /// Start it in a terminal.
    pub run_in_terminal: bool,
    /// Keep that terminal open afterwards.
    pub keep_terminal_open: bool,
}

/// A terminal command line: a program and its parameters (upstream
/// `gRunTermCmd`/`gRunTermParams` and the two pairs beside them).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct TerminalCommand {
    /// The terminal program; empty: one found on the system.
    pub command: String,
    /// Its parameters; `{command}` stands for the command to run.
    pub parameters: String,
}

/// The three terminal commands of upstream's Terminal options page.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Terminal {
    /// Opening a terminal (`cm_RunTerm`, F9).
    pub just_run: TerminalCommand,
    /// Running a command in a terminal that closes afterwards.
    pub run_and_close: TerminalCommand,
    /// Running a command in a terminal that stays open.
    pub run_and_stay_open: TerminalCommand,
}

/// One font setting (upstream `TDCFontOptions`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Font {
    /// The font family; empty: the system's user interface font.
    pub name: String,
    /// The size in points; 0: the default size of that place.
    pub size: f32,
    /// Bold.
    pub bold: bool,
    /// Italic.
    pub italic: bool,
}

/// The fonts of the places dblcmdr has (upstream `TDCFont`; the built-in
/// viewer, editor, log and console fonts have no place here, ADR-000036).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Fonts {
    /// The file panels (upstream `Main`).
    pub main: Font,
    /// The path bar and the command line (upstream `PathEdit`).
    pub path_edit: Font,
    /// The function key buttons (upstream `FunctionButtons`).
    pub function_buttons: Font,
    /// The status bar under each panel (upstream `StatusBar`).
    pub status_bar: Font,
    /// The results of Find Files (upstream `SearchResults`).
    pub search_results: Font,
    /// Popup menus such as the hotlist (upstream `TreeViewMenu`).
    pub tree_view_menu: Font,
}

/// Which operations ask for confirmation (upstream
/// `TFileOperationsConfirmations`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Confirmations {
    /// `focCopy`.
    pub copy: bool,
    /// `focMove`.
    #[serde(rename = "move")]
    pub move_: bool,
    /// `focDelete`.
    pub delete: bool,
    /// `focDeleteToTrash`.
    pub delete_to_trash: bool,
    /// `focDeleteReadOnly`.
    pub delete_read_only: bool,
    /// `focDeleteHiddenSystem`.
    pub delete_hidden_system: bool,
    /// `focVerifyChecksum`.
    pub verify_checksum: bool,
    /// `focTestArchive`.
    pub test_archive: bool,
}

impl Default for Confirmations {
    fn default() -> Self {
        Self {
            copy: true,
            move_: true,
            delete: true,
            delete_to_trash: true,
            delete_read_only: true,
            delete_hidden_system: true,
            verify_checksum: false,
            test_archive: false,
        }
    }
}

impl Confirmations {
    /// From upstream's stored set (bit `n` = `n`-th enum value).
    pub fn from_bits(bits: u32) -> Self {
        let on = |n: u32| bits & (1 << n) != 0;
        Self {
            copy: on(0),
            move_: on(1),
            delete: on(2),
            delete_to_trash: on(3),
            delete_read_only: on(4),
            delete_hidden_system: on(5),
            verify_checksum: on(6),
            test_archive: on(7),
        }
    }
}

/// File operation settings (upstream `FileOperations` node).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct FileOperations {
    /// Copy buffer in bytes (`BufferSize`).
    pub buffer_size: u32,
    /// Delete to the trash (`UseTrash`).
    pub use_trash: bool,
    /// Skip errors without asking (`SkipFileOpError`).
    pub skip_errors: bool,
    /// Overwrite passes of `cm_Wipe` (`WipePassNumber`).
    pub wipe_passes: u32,
    /// Clear the read-only flag on copies (`DropReadOnlyFlag`).
    pub drop_read_only: bool,
    /// How "copy" names look (`TypeOfDuplicatedRename`).
    pub duplicate_rename: DuplicateRename,
    /// What asks first (`Confirmations`).
    pub confirmations: Confirmations,
    /// Symlinks met while copying (`Options/Symlink`).
    pub symlinks: Symlinks,
    /// Relative links that point out of what is copied are rewritten so that
    /// they still find it (`CorrectLinks`, ADR-000135).
    pub correct_links: bool,
    /// A file in the way (`FileExists`).
    pub file_exists: FileExists,
    /// A directory in the way (`DirectoryExists`).
    pub dir_exists: DirExists,
    /// A property that cannot be set (`SetPropertyError`).
    pub property_errors: PropertyErrors,
    /// Check free space before copying (`CheckFreeSpace`).
    pub check_free_space: bool,
    /// Reserve a file's space before writing it (`ReserveSpace`; Linux).
    pub reserve_space: bool,
    /// Verify copies (`Verify`).
    pub verify: bool,
    /// Copy mode bits (`CopyAttributes`).
    pub copy_attributes: bool,
    /// Copy extended attributes (`CopyXattributes`).
    pub copy_xattrs: bool,
    /// Copy times (`CopyTime`).
    pub copy_time: bool,
    /// Copy owner and group (`CopyOwnership`).
    pub copy_ownership: bool,
    /// Copy Windows (NTFS) permissions (`CopyPermissions`). As upstream, it
    /// means nothing elsewhere: Linux ACLs are extended attributes. Kept for
    /// the Windows phase.
    pub copy_permissions: bool,
    /// Copy files back to the server or archive as soon as they are saved in
    /// the editor (`AutoCopyBackward`); else ask first.
    pub auto_copy_back: bool,
    /// Extract dialog: overwrite existing files, else what `file_exists` says
    /// (`Extract/Overwrite`). The dialog keeps the last choice.
    pub extract_overwrite: bool,
    /// Extract dialog: unpack each archive into a subfolder named after it.
    /// dblcmdr's own (upstream starts unchecked and keeps nothing); on by
    /// default and the dialog keeps the last choice (backlog B-001).
    pub extract_separate_folder: bool,
    /// A drop without modifier keys copies (`DefaultDropEffect`); false:
    /// it moves, and Shift/Ctrl copy.
    pub drop_copies: bool,
    /// Show the copy/move dialog after a drop (`ShowDialogOnDragDrop`).
    pub dialog_on_drop: bool,
    /// Where operations show their progress (`ProgressKind`).
    pub progress_kind: ProgressKind,
    /// Comments in `descript.ion` follow files on copy, move, rename and
    /// delete (`ProcessComments`; default off).
    pub process_comments: bool,
}

/// Where a file operation shows its progress (upstream
/// `TFileOperationsProgressKind`, stored by number in this order).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProgressKind {
    /// Its own window (upstream default), and the strip.
    #[default]
    SeparateWindow,
    /// Its own window, minimized, and the strip.
    SeparateWindowMinimized,
    /// Only the strip above the function keys (upstream operations panel).
    OperationsPanel,
}

impl ProgressKind {
    /// From upstream's number; unknown numbers give the default.
    pub fn from_upstream(n: i64) -> Self {
        match n {
            1 => Self::SeparateWindowMinimized,
            2 => Self::OperationsPanel,
            _ => Self::SeparateWindow,
        }
    }
}

impl Default for FileOperations {
    fn default() -> Self {
        Self {
            buffer_size: 524_288,
            use_trash: true,
            skip_errors: false,
            wipe_passes: 1,
            drop_read_only: false,
            duplicate_rename: DuplicateRename::default(),
            confirmations: Confirmations::default(),
            symlinks: Symlinks::default(),
            correct_links: false,
            file_exists: FileExists::default(),
            dir_exists: DirExists::default(),
            property_errors: PropertyErrors::default(),
            check_free_space: true,
            reserve_space: true,
            verify: false,
            copy_attributes: true,
            copy_xattrs: true,
            copy_time: true,
            copy_ownership: false,
            copy_permissions: false,
            auto_copy_back: true,
            extract_overwrite: false,
            extract_separate_folder: true,
            drop_copies: true,
            dialog_on_drop: true,
            progress_kind: ProgressKind::default(),
            process_comments: false,
        }
    }
}

impl FileOperations {
    /// The properties a copy carries over.
    pub fn copy_attributes(&self) -> CopyAttributes {
        CopyAttributes {
            mode: self.copy_attributes,
            times: self.copy_time,
            ownership: self.copy_ownership,
            xattrs: self.copy_xattrs,
        }
    }
}

/// One key binding (upstream `<Hotkey>` of `shortcuts.scf`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Hotkey {
    /// The window or part it applies to (`Form Name`: `Main`, `Viewer`, …).
    pub form: String,
    /// Key presses, in order (more than one for a chord), as upstream
    /// writes them: `Ctrl+Shift+F5`.
    pub shortcuts: Vec<String>,
    /// The command, an upstream name such as `cm_Copy`.
    pub command: String,
    /// Command parameters (`<Param>`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<String>,
    /// Controls it is limited to (`<Control>`), e.g. `Files Panel`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub controls: Vec<String>,
}

/// One column of a column set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Column {
    /// Header text.
    pub title: String,
    /// What it shows, upstream's function string, e.g.
    /// `[DC().GETFILESIZE{}]`.
    pub func: String,
    /// Width in pixels at 96 dpi.
    pub width: u32,
    /// `left`, `right` or `center`.
    pub align: Align,
}

/// Text alignment of a column (upstream `TAlignment`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Align {
    /// `taLeftJustify`.
    #[default]
    Left,
    /// `taRightJustify`.
    Right,
    /// `taCenter`.
    Center,
}

/// A named column layout.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct ColumnSet {
    /// Its name.
    pub name: String,
    /// File system it is the default for (`<General>` for all).
    pub file_system: String,
    /// The columns, left to right.
    pub columns: Vec<Column>,
}

/// A colour for file names matching masks (upstream `TMaskItem`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct FileColor {
    /// Its name.
    pub name: String,
    /// File masks, `;`-separated as upstream, e.g. `*.zip;*.7z`.
    pub masks: String,
    /// Attribute pattern, e.g. `d*` for directories (empty: any).
    pub attributes: String,
    /// Colour in the light style.
    pub light: Color,
    /// Colour in the dark style.
    pub dark: Color,
}

impl Settings {
    /// Reads `path`; a missing file gives the defaults.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => {
                return Err(ConfigError::Io {
                    path: path.to_owned(),
                    source,
                });
            }
        };
        let mut settings: Self = toml::from_str(&text).map_err(|e| ConfigError::Parse {
            path: path.to_owned(),
            message: e.to_string(),
        })?;
        settings.toolbar.upgrade_default();
        Ok(settings)
    }

    /// Writes `path` (and its directory) through a temporary file, so a
    /// crash never leaves half a settings file.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        write_toml(self, path)
    }
}

/// Writes `value` to `path` through a temporary file.
pub(crate) fn write_toml(value: &impl Serialize, path: &Path) -> Result<(), ConfigError> {
    write(value, path, false)
}

/// As [`write_toml`], for the user's eyes only (on Unix).
pub(crate) fn write_private_toml(value: &impl Serialize, path: &Path) -> Result<(), ConfigError> {
    write(value, path, true)
}

fn write(value: &impl Serialize, path: &Path, private: bool) -> Result<(), ConfigError> {
    let io_err = |source| ConfigError::Io {
        path: path.to_owned(),
        source,
    };
    let text = toml::to_string_pretty(value).map_err(|e| ConfigError::Parse {
        path: path.to_owned(),
        message: e.to_string(),
    })?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(io_err)?;
    }
    let temp = path.with_extension("toml.tmp");
    if private {
        // One left behind would keep its permissions.
        match fs::remove_file(&temp) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(io_err(err)),
            _ => {}
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&temp).map_err(io_err)?;
        std::io::Write::write_all(&mut file, text.as_bytes()).map_err(io_err)?;
    } else {
        fs::write(&temp, text).map_err(io_err)?;
    }
    fs::rename(&temp, path).map_err(io_err)
}

#[cfg(test)]
mod tests {
    use super::AutoRefresh;
    use dc_core::WatchFilter;
    use std::path::Path;

    #[test]
    fn auto_refresh_from_upstream_and_excluded_folders() {
        // Upstream's default set: names and attributes.
        assert_eq!(
            AutoRefresh::from_upstream(Some(3), None),
            AutoRefresh::default()
        );
        let auto = AutoRefresh::from_upstream(Some(1 | 4 | 8), Some("/mnt/slow; /tmp/x/"));
        assert!(auto.names && !auto.attributes && auto.only_foreground && auto.exclude);
        assert_eq!(
            auto.watch_filter(Some(Path::new("/home"))),
            WatchFilter::NAMES
        );
        assert!(auto.watch_filter(Some(Path::new("/mnt/slow/a"))).is_empty());
        assert!(auto.watch_filter(Some(Path::new("/tmp/x"))).is_empty());
        // A component prefix only: /mnt/slower is not /mnt/slow.
        assert!(!auto.watch_filter(Some(Path::new("/mnt/slower"))).is_empty());
        assert_eq!(auto.watch_filter(None), WatchFilter::NAMES);
    }
}
