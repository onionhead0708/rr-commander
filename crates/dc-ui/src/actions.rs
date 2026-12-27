// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Commands under upstream's names (`doublecmd/src/umaincommands.pas`,
//! `cm_*`), so Double Commander hotkeys and toolbars map onto them. Each
//! takes upstream's parameter strings (`trashcan=reversesetting`,
//! `index=2`, …) as `params`.
//!
//! Keys that upstream handles inside the file view itself (arrows, Enter,
//! Insert, …) are the `panel::*` actions: they are not commands and cannot
//! be rebound through `shortcuts.scf`.

#![allow(non_camel_case_types)]

macro_rules! dc_commands {
    ($($name:ident),* $(,)?) => {
        $(
            #[doc = concat!("Upstream `", stringify!($name), "`.")]
            #[derive(Clone, Debug, Default, PartialEq, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
            #[action(namespace = dc)]
            #[serde(deny_unknown_fields)]
            pub struct $name {
                /// Upstream parameters, `key=value` or bare words.
                #[serde(default)]
                pub params: Vec<String>,
            }
        )*

        /// The names of all commands we implement.
        pub const COMMANDS: &[&str] = &[$(stringify!($name)),*];
    };
}

dc_commands![
    // Files
    cm_View,
    cm_Edit,
    cm_EditNew,
    cm_AddToStash,
    cm_RemoveFromStash,
    cm_EmptyStash,
    cm_OpenStash,
    cm_Copy,
    cm_CopySamePanel,
    cm_Rename,
    cm_RenameOnly,
    cm_MakeDir,
    cm_Delete,
    cm_Open,
    cm_OpenArchive,
    cm_ShellExecute,
    cm_RunTerm,
    cm_CopyToClipboard,
    cm_CutToClipboard,
    cm_PasteFromClipboard,
    cm_CopyNamesToClip,
    cm_CopyFullNamesToClip,
    cm_CopyFileDetailsToClip,
    // Navigation
    cm_ChangeDirToParent,
    cm_ChangeDirToRoot,
    cm_ChangeDirToHome,
    cm_Refresh,
    cm_ViewHistoryPrev,
    cm_ViewHistoryNext,
    cm_Exchange,
    cm_TargetEqualSource,
    cm_TransferLeft,
    cm_TransferRight,
    cm_LeftOpenDrives,
    cm_RightOpenDrives,
    cm_OpenDriveByIndex,
    cm_FocusCmdLine,
    cm_AddFilenameToCmdLine,
    cm_AddPathToCmdLine,
    cm_AddPathAndFilenameToCmdLine,
    cm_QuickSearch,
    cm_QuickFilter,
    cm_ShowSysFiles,
    // Tabs
    cm_NewTab,
    cm_CloseTab,
    cm_NextTab,
    cm_PrevTab,
    cm_OpenDirInNewTab,
    cm_ActivateTabByIndex,
    cm_ToggleLockTab,
    cm_SetTabOptionNormal,
    cm_SetTabOptionPathLocked,
    cm_SetTabOptionPathResets,
    cm_SetTabOptionDirsInNewTab,
    cm_SetAllTabsOptionNormal,
    cm_SetAllTabsOptionPathLocked,
    cm_SetAllTabsOptionPathResets,
    cm_SetAllTabsOptionDirsInNewTab,
    // Sorting
    cm_SortByName,
    cm_SortByExt,
    cm_SortBySize,
    cm_SortByDate,
    cm_SortByAttr,
    cm_ReverseOrder,
    // Views
    cm_ColumnsView,
    cm_LeftColumnsView,
    cm_RightColumnsView,
    cm_BriefView,
    cm_LeftBriefView,
    cm_RightBriefView,
    cm_ThumbnailsView,
    cm_LeftThumbView,
    cm_RightThumbView,
    // Not upstream's: the view remembered for a folder (ADR-000100).
    cm_ResetFolderView,
    cm_ResetFolderViewTree,
    // Selection
    cm_MarkPlus,
    cm_MarkMinus,
    cm_MarkMarkAll,
    cm_MarkUnmarkAll,
    cm_MarkInvert,
    cm_MarkCurrentExtension,
    cm_UnmarkCurrentExtension,
    cm_DirHistory,
    cm_DirHotList,
    cm_ConfigDirHotList,
    cm_WorkWithDirectoryHotlist,
    cm_ConfigToolbars,
    cm_ConfigPlugins,
    cm_Options,
    cm_AddPlugin,
    cm_LoadFavoriteTabs,
    cm_SaveFavoriteTabs,
    cm_ResaveFavoriteTabs,
    cm_ReloadFavoriteTabs,
    cm_PreviousFavoriteTabs,
    cm_NextFavoriteTabs,
    cm_ConfigFavoriteTabs,
    cm_CalculateSpace,
    cm_PackFiles,
    cm_ExtractFiles,
    cm_TestArchive,
    cm_Wipe,
    cm_SymLink,
    cm_HardLink,
    cm_FlatView,
    cm_NetworkConnect,
    cm_NetworkQuickConnect,
    cm_NetworkDisconnect,
    cm_OpenVirtualFileSystemList,
    cm_FileProperties,
    cm_SetFileProperties,
    cm_EditComment,
    cm_Search,
    cm_CompareContents,
    // Ours (ADR-000161, 162).
    cm_GitStage,
    cm_GitUnstage,
    cm_GitDiscard,
    cm_GitCommit,
    cm_GitFetch,
    cm_GitPull,
    cm_GitPush,
    cm_GitResolve,
    cm_GitContinue,
    cm_GitAbort,
    cm_GitDiffHead,
    cm_GitDiffIndex,
    cm_GitDiffStaged,
    cm_GitHistory,
    cm_GitSwitch,
    cm_GitOpenVersion,
    cm_GitCompareFolder,
    cm_GitStashSave,
    cm_GitStashList,
    cm_GitShowChanged,
    cm_GitMarkChanged,
    cm_GitIgnore,
    cm_GitCopyWebAddress,
    cm_GitClone,
    cm_GitTrust,
    cm_CompareDirectories,
    cm_SyncDirs,
    cm_ExecuteScript,
    cm_SyncChangeDir,
    cm_MultiRename,
    cm_CountDirContent,
    cm_ShowCmdLineHistory,
    cm_ShowTabsList,
    // Smaller ones (`more_commands`)
    // Not upstream's: it has `trash:///` in the VFS list.
    cm_OpenTrash,
    cm_FileAssoc,
    cm_TreeView,
    cm_FocusTreeView,
    cm_QuickView,
    cm_ViewLogFile,
    cm_ClearLogFile,
    cm_AddNewSearch,
    cm_ViewSearches,
    cm_DeleteSearches,
    cm_SaveTabs,
    cm_LoadTabs,
    cm_About,
    cm_ChangeDir,
    cm_CloseAllTabs,
    cm_CloseDuplicateTabs,
    cm_CmdLineNext,
    cm_CmdLinePrev,
    cm_ConfigArchivers,
    cm_ConfigFolderTabs,
    cm_ConfigHotKeys,
    cm_ConfigTooltips,
    cm_CopyAllTabsToOpposite,
    cm_CopyNoAsk,
    cm_CopyPathNoSepOfFilesToClip,
    cm_CopyPathOfFilesToClip,
    cm_EditPath,
    cm_FlatViewSel,
    cm_FocusSwap,
    cm_GoToFirstEntry,
    cm_GoToFirstFile,
    cm_GoToLastEntry,
    cm_GoToLastFile,
    cm_GoToNextEntry,
    cm_GoToPrevEntry,
    cm_HorizontalFilePanels,
    cm_Keyboard,
    cm_LeftEqualRight,
    cm_LeftFlatView,
    cm_LeftReverseOrder,
    cm_LeftSortByAttr,
    cm_LeftSortByDate,
    cm_LeftSortByExt,
    cm_LeftSortByName,
    cm_LeftSortBySize,
    cm_LoadSelectionFromClip,
    cm_LoadSelectionFromFile,
    cm_MarkCurrentName,
    cm_MarkCurrentNameExt,
    cm_MarkCurrentPath,
    cm_Minimize,
    cm_MoveTabLeft,
    cm_MoveTabRight,
    cm_PanelsSplitterPerPos,
    cm_RenameNoAsk,
    cm_RenameTab,
    cm_RestoreSelection,
    cm_RightEqualLeft,
    cm_RightFlatView,
    cm_RightReverseOrder,
    cm_RightSortByAttr,
    cm_RightSortByDate,
    cm_RightSortByExt,
    cm_RightSortByName,
    cm_RightSortBySize,
    cm_SaveSelection,
    cm_SaveSelectionToFile,
    cm_SrcOpenDrives,
    cm_SwitchIgnoreList,
    cm_UniversalSingleDirectSort,
    cm_UnmarkCurrentName,
    cm_UnmarkCurrentNameExt,
    cm_UnmarkCurrentPath,
    cm_DoAnyCmCommand,
    cm_CheckSumCalc,
    cm_CheckSumVerify,
    cm_FileSpliter,
    cm_FileLinker,
    cm_MainFontZoomIn,
    cm_MainFontZoomOut,
    // Windows
    cm_OperationsViewer,
    cm_ContextMenu,
    cm_Exit,
];

/// Built-in keys of the file view.
pub mod panel {
    gpui::actions!(
        panel,
        [
            CursorUp,
            /// While a name is typed in its row.
            RenamePrevious,
            RenameNext,
            RenameCancel,
            CursorDown,
            CursorLeft,
            CursorRight,
            PageUp,
            PageDown,
            Home,
            End,
            SelectUp,
            SelectDown,
            SelectLeft,
            SelectRight,
            SelectPageUp,
            SelectPageDown,
            SelectHome,
            SelectEnd,
            /// Insert: toggle the cursor's selection, move down.
            ToggleSelectDown,
            /// Space: toggle the cursor's selection.
            ToggleSelect,
            /// Enter: open the cursor's entry.
            Activate,
            /// Backspace: parent directory.
            Parent,
            /// Tab: the other panel.
            SwitchPanel,
            /// Escape: close quick search, clear the filter.
            Cancel,
        ]
    );
}

/// Keys of the dialogs.
pub mod dialog {
    gpui::actions!(
        dialog,
        [
            /// F2 in the copy dialog: shows or hides the options.
            ToggleOptions,
        ]
    );

    /// Alt+1…9: toggle a prompt's checkbox (0-based `index`).
    #[derive(
        Clone, Debug, Default, PartialEq, serde::Deserialize, schemars::JsonSchema, gpui::Action,
    )]
    #[action(namespace = dialog)]
    #[serde(deny_unknown_fields)]
    pub struct ToggleCheck {
        /// Which checkbox, from 0.
        pub index: usize,
    }
}

/// Looks a parameter up: `params` holds `key=value` strings.
pub fn param<'a>(params: &'a [String], key: &str) -> Option<&'a str> {
    params.iter().find_map(|param| {
        let (k, v) = param.split_once('=')?;
        (k.trim().eq_ignore_ascii_case(key)).then(|| v.trim())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A command without a handler is offered by keys, menus and the command
    /// list and does nothing.
    #[test]
    fn every_command_has_a_handler() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let text: String = std::fs::read_dir(src)
            .unwrap()
            .map(|file| file.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
            .map(|path| std::fs::read_to_string(path).unwrap())
            .collect();
        // `.on_action(cx.listener(|this, _: &cm_X, …`, or `cm_X => |this, …`
        // in the macros that write that.
        let dead: Vec<_> = COMMANDS
            .iter()
            .filter(|name| {
                !text.contains(&format!(": &{name},")) && !text.contains(&format!(" {name} => "))
            })
            .collect();
        assert!(dead.is_empty(), "no handler: {dead:?}");
    }
}
