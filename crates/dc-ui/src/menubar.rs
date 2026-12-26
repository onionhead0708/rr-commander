// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The main menu (upstream `mnuMain` in `doublecmd/src/fmain.lfm`). The
//! table is upstream's menu with its captions; commands we do not
//! implement yet are left out, and come in by themselves once they exist.
//! [`crate::main_menu_bar`] draws it in the window; macOS gets it through
//! `cx.set_menus`.

use gpui::{App, Menu, MenuItem};

use crate::actions::COMMANDS;
use crate::i18n::{tr, tr_command};

/// The title of the Favorites menu.
const FAVORITES: &str = "F&avorites";

/// Upstream's main menu: (menu, [(command, caption)]); "-" is a separator,
/// "{" opens a sub-menu with the caption, "}" closes it.
const MAIN_MENU: &[(&str, &[(&str, &str)])] = &[
    (
        "&Files",
        &[
            ("cm_SymLink", "Create Symbolic &Link..."),
            ("cm_HardLink", "Create &Hard Link..."),
            ("cm_MakeDir", "Create &Directory"),
            ("-", ""),
            ("cm_SetFileProperties", "Change &Attributes..."),
            ("cm_FileProperties", "Show &File Properties"),
            ("cm_EditComment", "Edit Co&mment..."),
            ("cm_CalculateSpace", "Calculate &Occupied Space"),
            ("cm_CompareContents", "Compare by &Contents"),
            ("cm_MultiRename", "Multi-&Rename Tool"),
            ("-", ""),
            ("cm_PackFiles", "&Pack Files..."),
            ("cm_ExtractFiles", "&Extract Files..."),
            ("cm_TestArchive", "&Test Archive(s)"),
            ("cm_FileSpliter", "Spl&it File..."),
            ("cm_FileLinker", "Com&bine Files..."),
            ("cm_CheckSumCalc", "Calculate Check&sum..."),
            ("cm_CheckSumVerify", "&Verify Checksum..."),
            ("-", ""),
            ("cm_Wipe", "Wipe"),
            ("cm_Delete", "Delete"),
            ("-", ""),
            ("cm_Exit", "E&xit"),
        ],
    ),
    (
        "&Mark",
        &[
            ("cm_MarkPlus", "Select a &Group..."),
            ("cm_MarkMinus", "Unselect a Gro&up..."),
            ("cm_MarkMarkAll", "&Select All"),
            ("cm_MarkUnmarkAll", "&Unselect All"),
            ("cm_MarkInvert", "&Invert Selection"),
            (
                "cm_MarkCurrentExtension",
                "Select All with the Same E&xtension",
            ),
            (
                "cm_UnmarkCurrentExtension",
                "Unselect All with the Same Ex&tension",
            ),
            ("-", ""),
            ("cm_SaveSelection", "Sa&ve Selection"),
            ("cm_RestoreSelection", "&Restore Selection"),
            ("cm_SaveSelectionToFile", "Save S&election to File..."),
            ("cm_LoadSelectionFromFile", "&Load Selection from File..."),
            ("cm_LoadSelectionFromClip", "Load Selection from Clip&board"),
            ("-", ""),
            ("cm_CopyNamesToClip", "Copy &Filename(s) to Clipboard"),
            ("cm_CopyFullNamesToClip", "Copy Filename(s) with Full &Path"),
            ("cm_CopyFileDetailsToClip", "Copy all shown &columns"),
            ("-", ""),
            ("cm_CompareDirectories", "Compare Directories"),
        ],
    ),
    (
        "&Commands",
        &[
            ("cm_Search", "&Search..."),
            ("cm_AddNewSearch", "New search instance..."),
            ("cm_ViewSearches", "View current search instances"),
            ("cm_DirHotList", "Directory &Hotlist"),
            ("cm_SyncDirs", "Syn&chronize dirs..."),
            ("-", ""),
            ("cm_RunTerm", "Run &Terminal"),
            ("cm_DoAnyCmCommand", "Execute &internal command..."),
            ("-", ""),
            ("cm_FlatView", "&Flat view"),
            ("cm_OpenVirtualFileSystemList", "Open &VFS List"),
            // Not in upstream's menu.
            ("cm_OpenTrash", "Open the trash"),
            // Upstream has only the first, and the others on the toolbar.
            ("{", "Stash"),
            ("cm_OpenStash", "Open Stash"),
            ("cm_AddToStash", "Add to Stash"),
            ("cm_RemoveFromStash", "Remove Stash Items"),
            ("cm_EmptyStash", "Empty Stash"),
            ("}", ""),
            // Ours.
            ("{", "Git"),
            ("cm_GitStage", "Stage"),
            ("cm_GitUnstage", "Unstage"),
            ("cm_GitDiscard", "Discard changes..."),
            ("cm_GitIgnore", "Add to .gitignore..."),
            ("-", ""),
            ("cm_GitShowChanged", "Show changed files"),
            ("cm_GitMarkChanged", "Mark changed files"),
            ("-", ""),
            ("cm_GitCommit", "Commit..."),
            ("cm_GitSwitch", "Switch branch..."),
            ("cm_GitStashSave", "Put changes in git stash..."),
            ("cm_GitStashList", "git stash..."),
            ("cm_GitFetch", "Fetch"),
            ("cm_GitPull", "Pull"),
            ("cm_GitPush", "Push"),
            ("cm_GitResolve", "Solve conflict..."),
            ("cm_GitContinue", "Continue merge or rebase"),
            ("cm_GitAbort", "Abort merge or rebase..."),
            ("-", ""),
            ("cm_GitDiffHead", "Compare with last commit"),
            ("cm_GitDiffIndex", "Compare with staged version"),
            (
                "cm_GitDiffStaged",
                "Compare staged version with last commit",
            ),
            ("-", ""),
            ("cm_GitHistory", "File history..."),
            ("cm_GitCompareFolder", "Compare folder with last commit"),
            ("cm_GitOpenVersion", "Open a version..."),
            ("-", ""),
            ("cm_GitCopyWebAddress", "Copy web address"),
            ("cm_GitClone", "Clone a repository..."),
            ("cm_GitTrust", "Trust this git repository..."),
            ("}", ""),
            ("cm_Exchange", "Swap &Panels"),
            ("cm_TargetEqualSource", "Target &= Source"),
            ("-", ""),
            ("cm_CountDirContent", "Sho&w Occupied Space"),
        ],
    ),
    (
        "&Network",
        &[
            ("cm_NetworkConnect", "Network &Connect..."),
            ("cm_NetworkQuickConnect", "Network &Quick Connect..."),
            ("cm_NetworkDisconnect", "Network &Disconnect"),
        ],
    ),
    (
        "&Tabs",
        &[
            ("cm_NewTab", "&New Tab"),
            ("cm_RenameTab", "&Rename Tab"),
            ("cm_OpenDirInNewTab", "Open &Folder in a New Tab"),
            ("-", ""),
            ("cm_CloseTab", "&Close Tab"),
            ("cm_CloseAllTabs", "Close &All Tabs"),
            ("cm_CloseDuplicateTabs", "Close Duplicate Tabs"),
            ("-", ""),
            ("{", "Tab &Options"),
            ("cm_SetTabOptionNormal", "&Normal"),
            ("cm_SetTabOptionPathLocked", "&Locked"),
            (
                "cm_SetTabOptionPathResets",
                "Locked with &Directory Changes Allowed",
            ),
            (
                "cm_SetTabOptionDirsInNewTab",
                "Locked with Directories Opened in New &Tabs",
            ),
            ("-", ""),
            ("cm_SetAllTabsOptionNormal", "Set all tabs to Normal"),
            ("cm_SetAllTabsOptionPathLocked", "Set all tabs to Locked"),
            (
                "cm_SetAllTabsOptionPathResets",
                "All tabs Locked with Dir Changes Allowed",
            ),
            (
                "cm_SetAllTabsOptionDirsInNewTab",
                "All tabs Locked with Dir Opened in New Tabs",
            ),
            ("}", ""),
            ("-", ""),
            ("cm_NextTab", "Switch to Nex&t Tab"),
            ("cm_PrevTab", "Switch to &Previous Tab"),
            ("-", ""),
            ("cm_SaveTabs", "&Save Tabs to File"),
            ("cm_LoadTabs", "&Load Tabs from File"),
            (
                "cm_SaveFavoriteTabs",
                "Save current tabs to a New Favorite Tabs",
            ),
            ("cm_LoadFavoriteTabs", "Load tabs from Favorite Tabs"),
            ("-", ""),
            ("cm_ConfigFolderTabs", "Configuration of folder tabs"),
            ("cm_ConfigFavoriteTabs", "Configuration of Favorite Tabs"),
        ],
    ),
    (
        "F&avorites",
        &[
            (
                "cm_SaveFavoriteTabs",
                "Save current tabs to a New Favorite Tabs",
            ),
            (
                "cm_ResaveFavoriteTabs",
                "Resave on the last Favorite Tabs loaded",
            ),
            (
                "cm_ReloadFavoriteTabs",
                "Reload the last Favorite Tabs loaded",
            ),
            ("cm_ConfigFavoriteTabs", "Configuration of Favorite Tabs"),
        ],
    ),
    (
        "&Show",
        &[
            ("cm_BriefView", "Brief view"),
            ("cm_ColumnsView", "Full"),
            ("cm_ThumbnailsView", "Thumbnails"),
            ("-", ""),
            ("cm_QuickView", "&Quick View Panel"),
            // Not in upstream.
            ("cm_QuickView window", "Quick View &Window"),
            ("cm_TreeView", "&Tree View Panel"),
            ("-", ""),
            ("cm_SortByName", "Sort by &Name"),
            ("cm_SortByExt", "Sort by &Extension"),
            ("cm_SortBySize", "Sort by &Size"),
            ("cm_SortByDate", "Sort by &Date"),
            ("cm_SortByAttr", "Sort by &Attributes"),
            ("-", ""),
            ("cm_ReverseOrder", "Re&verse Order"),
            ("cm_Refresh", "&Refresh"),
            ("-", ""),
            // Not in upstream: the view remembered per folder (ADR-000100).
            ("cm_ResetFolderView", "Reset f&older view"),
            (
                "cm_ResetFolderViewTree",
                "Reset folder view and su&bfolders",
            ),
            ("-", ""),
            ("cm_ShowSysFiles", "Show &Hidden/System Files"),
            ("-", ""),
            ("cm_HorizontalFilePanels", "&Horizontal Panels Mode"),
            ("-", ""),
            ("cm_OperationsViewer", "Operations &Viewer"),
        ],
    ),
    (
        "C&onfiguration",
        &[
            ("cm_Options", "&Options..."),
            ("-", ""),
            ("cm_ConfigDirHotList", "Configuration of Directory Hotlist"),
            ("cm_ConfigFavoriteTabs", "Configuration of Favorite Tabs"),
            // Not in upstream's menu (Options → Toolbar there).
            ("cm_ConfigToolbars", "&Toolbar..."),
            ("cm_ConfigPlugins", "Configuration of &Plugins"),
            ("cm_FileAssoc", "Configuration of File &Associations"),
            ("cm_ConfigFolderTabs", "Configuration of folder tabs"),
            ("cm_ConfigArchivers", "Configuration of Archivers"),
            ("-", ""),
            ("cm_ConfigSavePos", "Save Position"),
            ("cm_ConfigSaveSettings", "Save Settings"),
        ],
    ),
    (
        "&Help",
        &[
            ("cm_HelpIndex", "&Contents"),
            ("cm_Keyboard", "&Keyboard"),
            ("cm_VisitHomePage", "&Visit Double Commander Website"),
            ("-", ""),
            ("cm_About", "&About"),
        ],
    ),
];

/// Builds the main menu; `checked` tells which commands show a check mark
/// (upstream sets `Checked` on its actions as state changes).
pub(crate) fn menus(cx: &App, checked: &dyn Fn(&str) -> bool) -> Vec<Menu> {
    let action = |name: &str, params: Vec<String>| {
        COMMANDS
            .contains(&name)
            .then(|| {
                cx.build_action(
                    &format!("dc::{name}"),
                    Some(serde_json::json!({ "params": params })),
                )
                .ok()
            })
            .flatten()
    };
    let git = crate::config::Config::get(cx).settings.git.enabled;
    // A command with parameters after it.
    let mut menus = main_menu(
        &|name| {
            if name == "cm_QuickView window" && !dc_platform::preview::AVAILABLE {
                return None;
            }
            if !git && name.starts_with("cm_Git") {
                return None;
            }
            let mut words = name.split(' ');
            action(words.next()?, words.map(str::to_owned).collect())
        },
        checked,
    );
    // Upstream lists the Favorite Tabs under the Favorites menu's commands
    // (`RefreshAssociatedMainMenu`).
    let favorites = crate::favorites::main_menu_items(
        &crate::config::Config::get(cx).settings.favorite_tabs,
        &|setup| action("cm_LoadFavoriteTabs", vec![format!("setup={setup}")]),
    );
    if !favorites.is_empty()
        && let Some(menu) = menus
            .iter_mut()
            .find(|m| m.name.as_ref() == plain(tr(FAVORITES)))
    {
        menu.items.push(MenuItem::Separator);
        menu.items.extend(favorites);
    }
    menus
}

/// The menu titles with their mnemonic letter's byte offset, for the menus
/// [`menus`] returns.
pub(crate) fn titles(menus: &[Menu]) -> Vec<(String, Option<usize>)> {
    menus
        .iter()
        .map(|menu| {
            MAIN_MENU
                .iter()
                .map(|(caption, _)| crate::dialog::mnemonic(tr(caption)))
                .find(|(text, _)| text.as_str() == menu.name.as_ref())
                .unwrap_or_else(|| (menu.name.to_string(), None))
        })
        .collect()
}

/// The menus' mnemonic letters, lower case (Alt+letter opens the menu).
pub(crate) fn mnemonic_letters() -> Vec<char> {
    MAIN_MENU
        .iter()
        .filter_map(|(caption, _)| {
            let (text, at) = crate::dialog::mnemonic(tr(caption));
            text[at?..].chars().next()?.to_lowercase().next()
        })
        .collect()
}

/// Hands the main menu to the platform (macOS).
pub fn install(cx: &mut App) {
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut menus = menus(cx, &|_| false);
    // macOS shows the first menu under the program's name, whatever it is
    // called, and users expect Quit with Cmd+Q there.
    #[cfg(target_os = "macos")]
    {
        use crate::actions::cm_Exit;
        cx.bind_keys([gpui::KeyBinding::new("cmd-q", cm_Exit::default(), None)]);
        menus.insert(
            0,
            Menu {
                name: crate::APP_NAME.into(),
                items: vec![MenuItem::action(
                    tr("Quit RR Commander"),
                    cm_Exit::default(),
                )],
                disabled: false,
            },
        );
    }
    cx.set_menus(menus);
}

/// Builds the menus from [`MAIN_MENU`] with the commands `action` knows.
fn main_menu(
    action: &dyn Fn(&str) -> Option<Box<dyn gpui::Action>>,
    checked: &dyn Fn(&str) -> bool,
) -> Vec<Menu> {
    MAIN_MENU
        .iter()
        .filter_map(|(name, items)| {
            let mut rest = items.iter();
            let items = level(&mut rest, action, checked);
            (!items.is_empty()).then(|| Menu {
                name: plain(tr(name)).into(),
                items,
                disabled: false,
            })
        })
        .collect()
}

/// One menu level, up to its "}" (or the end).
fn level<'a>(
    rest: &mut impl Iterator<Item = &'a (&'static str, &'static str)>,
    action: &dyn Fn(&str) -> Option<Box<dyn gpui::Action>>,
    checked: &dyn Fn(&str) -> bool,
) -> Vec<MenuItem> {
    let mut items = Vec::new();
    while let Some(&(command, caption)) = rest.next() {
        match command {
            "}" => break,
            "-" => items.push(MenuItem::Separator),
            "{" => {
                let sub = level(rest, action, checked);
                if !sub.is_empty() {
                    items.push(MenuItem::Submenu(Menu {
                        name: plain(tr(caption)).into(),
                        items: sub,
                        disabled: false,
                    }));
                }
            }
            _ => {
                if let Some(action) = action(command) {
                    items.push(MenuItem::Action {
                        name: plain(tr_command(command, "caption", caption)).into(),
                        action,
                        os_action: None,
                        checked: checked(command),
                        disabled: false,
                    });
                }
            }
        }
    }
    tidy(items)
}

/// Drops separators at either end and next to each other.
fn tidy(items: Vec<MenuItem>) -> Vec<MenuItem> {
    let mut out: Vec<MenuItem> = Vec::with_capacity(items.len());
    for item in items {
        let separator = matches!(item, MenuItem::Separator);
        if separator
            && out
                .last()
                .is_none_or(|last| matches!(last, MenuItem::Separator))
        {
            continue;
        }
        out.push(item);
    }
    if matches!(out.last(), Some(MenuItem::Separator)) {
        out.pop();
    }
    out
}

/// The caption without LCL's `&` mnemonic marker (`&&` is a literal `&`).
fn plain(caption: &str) -> String {
    crate::dialog::mnemonic(caption).0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(menus: &[Menu]) -> Vec<(String, Vec<String>)> {
        menus
            .iter()
            .map(|menu| {
                let items = menu
                    .items
                    .iter()
                    .map(|item| match item {
                        MenuItem::Action { name, checked, .. } => {
                            format!("{}{name}", if *checked { "✓" } else { "" })
                        }
                        MenuItem::Submenu(menu) => format!("{} ▸", menu.name),
                        _ => "-".to_owned(),
                    })
                    .collect();
                (menu.name.to_string(), items)
            })
            .collect()
    }

    #[test]
    fn missing_commands_and_stray_separators_are_left_out() {
        #[derive(Clone, Default, PartialEq, gpui::Action)]
        #[action(namespace = test, no_json)]
        struct Stub;
        let known = ["cm_MakeDir", "cm_Exit", "cm_Search"];
        let menus = main_menu(
            &|name| {
                known
                    .contains(&name)
                    .then(|| Box::new(Stub) as Box<dyn gpui::Action>)
            },
            &|_| false,
        );
        assert_eq!(
            shape(&menus),
            vec![
                (
                    "Files".to_owned(),
                    vec!["Create Directory".into(), "-".into(), "Exit".into()]
                ),
                ("Commands".to_owned(), vec!["Search...".into()]),
            ]
        );
    }

    #[test]
    fn sub_menus_and_check_marks() {
        #[derive(Clone, Default, PartialEq, gpui::Action)]
        #[action(namespace = test, no_json)]
        struct Stub;
        let known = [
            "cm_NewTab",
            "cm_SetTabOptionNormal",
            "cm_SetTabOptionPathLocked",
        ];
        let menus = main_menu(
            &|name| {
                known
                    .contains(&name)
                    .then(|| Box::new(Stub) as Box<dyn gpui::Action>)
            },
            &|name| name == "cm_SetTabOptionPathLocked",
        );
        assert_eq!(
            shape(&menus),
            vec![(
                "Tabs".to_owned(),
                vec!["New Tab".into(), "-".into(), "Tab Options ▸".into()]
            )]
        );
        let MenuItem::Submenu(sub) = &menus[0].items[2] else {
            panic!("no sub-menu");
        };
        assert_eq!(
            shape(std::slice::from_ref(sub))[0].1,
            vec!["Normal".to_owned(), "✓Locked".into()]
        );
        assert_eq!(titles(&menus), vec![("Tabs".to_owned(), Some(0))]);
    }
}
