// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Smaller commands of the main window (ADR-000114): saved selections, tabs,
//! the cursor, sorting one side, the panels' layout
//! (`doublecmd/src/umaincommands.pas`).

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use dc_core::params::{self, Interact, PrepareOptions};
use gpui::{App, BorrowAppContext as _, Context, InteractiveElement, Window};

use crate::{
    actions::{self, *},
    config::Config,
    git::Comparison,
    git_actions::GitAction,
    git_remote::Remote,
    i18n::{tr, trf},
    location::{Location, file_task},
    model::{Sort, SortColumn},
    ops::Transfer,
    options::Page,
    panel::FilePanel,
    workspace::{Side, SideId, Workspace},
};

/// Where the cursor goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Jump {
    FirstEntry,
    LastEntry,
    NextEntry,
    PrevEntry,
    FirstFile,
    LastFile,
}

/// Percent variables that would ask or run something are not for paths.
struct Quiet;

impl Interact for Quiet {
    fn echo(&mut self, _: &str) {}
    fn ask(&mut self, _: &str, default: &str) -> Option<String> {
        Some(default.to_owned())
    }
    fn console(&mut self, _: &str) -> String {
        String::new()
    }
    fn list_file(&mut self, _: &[u8]) -> String {
        String::new()
    }
}

/// `side=…` or upstream's older single words (`LeftTabs`, `BothTabs`, …).
pub(crate) fn sides(params: &[String], active: SideId) -> Vec<SideId> {
    let word = params.first().map(String::as_str);
    match (actions::param(params, "side"), word) {
        (Some("both"), _) | (None, Some("BothTabs")) => vec![SideId::Left, SideId::Right],
        (Some("left"), _) | (None, Some("LeftTabs")) => vec![SideId::Left],
        (Some("right"), _) | (None, Some("RightTabs")) => vec![SideId::Right],
        (Some("inactive"), _) | (None, Some("InactiveTabs")) => vec![active.other()],
        _ => vec![active],
    }
}

/// `column=` and `order=` of `cm_UniversalSingleDirectSort`.
fn direct_sort(params: &[String]) -> Sort {
    Sort {
        column: match actions::param(params, "column") {
            Some("ext") => SortColumn::Ext,
            Some("size") => SortColumn::Size,
            Some("datetime") => SortColumn::Modified,
            _ => SortColumn::Name,
        },
        descending: actions::param(params, "order") == Some("descending"),
        ..Sort::default()
    }
}

/// The names of a saved selection: one per line.
fn names(text: &str) -> Vec<OsString> {
    text.lines()
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !line.is_empty())
        .map(OsString::from)
        .collect()
}

/// The files in `dirs`, with everything below; links to folders are not
/// followed (they may lead back up).
fn files_below(dirs: Vec<PathBuf>, out: &mut Vec<PathBuf>) {
    let mut todo = dirs;
    while let Some(dir) = todo.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) => {
                tracing::debug!("{}: {err}", dir.display());
                continue;
            }
        };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => todo.push(entry.path()),
                Ok(_) => out.push(entry.path()),
                Err(_) => {}
            }
        }
    }
}

/// The tabs left when only one of each folder is kept (upstream
/// `DoCloseDuplicateTabs`): a renamed one rather than one that is not, the
/// first of two equal ones, and all locked ones. Each tab is its folder,
/// whether it was renamed and whether it is locked.
fn without_duplicates<P: PartialEq>(tabs: &[(P, bool, bool)]) -> Vec<usize> {
    let mut kept: Vec<usize> = (0..tabs.len()).collect();
    let mut right = kept.len();
    while right > 1 {
        right -= 1;
        let mut left = right;
        while left > 0 {
            left -= 1;
            let (l, r) = (&tabs[kept[left]], &tabs[kept[right]]);
            if l.0 != r.0 {
                continue;
            }
            match ((l.1, l.2), (r.1, r.2)) {
                // Two locked ones stay.
                ((_, true), (_, true)) => {}
                (_, (_, true)) | ((false, false), (true, false)) => {
                    kept.remove(left);
                    right -= 1;
                }
                _ => {
                    kept.remove(right);
                    break;
                }
            }
        }
    }
    kept
}

impl Side {
    /// Makes the tab of `panel` the active one after tabs were removed.
    fn show_tab(&mut self, panel: &gpui::Entity<FilePanel>) {
        let at = self.tabs.iter().position(|tab| tab.panel == *panel);
        self.active = at.unwrap_or(0);
        self.tab_shown = None;
    }
}

impl Workspace {
    /// Adds the handlers of this file's commands to the window's root.
    pub(crate) fn more_commands<E: InteractiveElement>(root: E, cx: &mut Context<Self>) -> E {
        /// A handler that needs no window.
        macro_rules! on {
            ($root:ident, $($command:ident => |$this:ident, $params:ident, $cx:ident| $body:expr),+ $(,)?) => {
                $root$(.on_action(cx.listener(|$this, action: &$command, _, $cx| {
                    let $params: &[String] = &action.params;
                    let _ = $params;
                    $body
                })))+
            };
        }
        let root = on!(root,
            // Selection
            cm_SaveSelection => |this, p, cx| this.update_active(cx, |panel, _| panel.save_selection()),
            cm_RestoreSelection => |this, p, cx| this.update_active(cx, |panel, cx| panel.restore_selection(cx)),
            cm_LoadSelectionFromClip => |this, p, cx| {
                let text = cx.read_from_clipboard().and_then(|item| item.text());
                this.select_names(names(&text.unwrap_or_default()), cx)
            },
            cm_MarkCurrentName => |this, p, cx| this.mark_same_name(false, true, cx),
            cm_UnmarkCurrentName => |this, p, cx| this.mark_same_name(false, false, cx),
            cm_MarkCurrentNameExt => |this, p, cx| this.mark_same_name(true, true, cx),
            cm_UnmarkCurrentNameExt => |this, p, cx| this.mark_same_name(true, false, cx),
            cm_MarkCurrentPath => |this, p, cx| this.mark_same_folder(true, cx),
            cm_UnmarkCurrentPath => |this, p, cx| this.mark_same_folder(false, cx),
            // Cursor
            cm_GoToFirstEntry => |this, p, cx| this.jump(Jump::FirstEntry, cx),
            cm_GoToLastEntry => |this, p, cx| this.jump(Jump::LastEntry, cx),
            cm_GoToNextEntry => |this, p, cx| this.jump(Jump::NextEntry, cx),
            cm_GoToPrevEntry => |this, p, cx| this.jump(Jump::PrevEntry, cx),
            cm_GoToFirstFile => |this, p, cx| this.jump(Jump::FirstFile, cx),
            cm_GoToLastFile => |this, p, cx| this.jump(Jump::LastFile, cx),
            cm_ChangeDir => |this, p, cx| this.change_dir(p, cx),
            // Files
            cm_AddToStash => |this, p, cx| this.add_to_stash(cx),
            cm_RemoveFromStash => |this, p, cx| this.remove_from_stash(cx),
            cm_EmptyStash => |this, p, cx| this.empty_stash(cx),
            // Git
            cm_GitDiffHead => |this, p, cx| this.git_compare(Comparison::Head, cx),
            cm_GitDiffIndex => |this, p, cx| this.git_compare(Comparison::Index, cx),
            cm_GitDiffStaged => |this, p, cx| this.git_compare(Comparison::Staged, cx),
            cm_ShellExecute => |this, p, cx| this.shell_execute(p, cx),
            // Names
            cm_CopyPathOfFilesToClip => |this, p, cx| this.paths_to_clipboard(true, cx),
            cm_CopyPathNoSepOfFilesToClip => |this, p, cx| this.paths_to_clipboard(false, cx),
            // Sides
            cm_LeftEqualRight => |this, p, cx| this.same_folder(SideId::Left, cx),
            cm_RightEqualLeft => |this, p, cx| this.same_folder(SideId::Right, cx),
            cm_LeftFlatView => |this, p, cx| this.on_side(SideId::Left, cx, |panel, cx| panel.toggle_flat(cx)),
            cm_RightFlatView => |this, p, cx| this.on_side(SideId::Right, cx, |panel, cx| panel.toggle_flat(cx)),
            cm_FlatViewSel => |this, p, cx| this.flat_view_of_selection(cx),
            cm_LeftSortByName => |this, p, cx| this.sort_side(SideId::Left, SortColumn::Name, cx),
            cm_LeftSortByExt => |this, p, cx| this.sort_side(SideId::Left, SortColumn::Ext, cx),
            cm_LeftSortBySize => |this, p, cx| this.sort_side(SideId::Left, SortColumn::Size, cx),
            cm_LeftSortByDate => |this, p, cx| this.sort_side(SideId::Left, SortColumn::Modified, cx),
            cm_LeftSortByAttr => |this, p, cx| this.sort_side(SideId::Left, SortColumn::Attributes, cx),
            cm_LeftReverseOrder => |this, p, cx| this.reverse_side(SideId::Left, cx),
            cm_RightSortByName => |this, p, cx| this.sort_side(SideId::Right, SortColumn::Name, cx),
            cm_RightSortByExt => |this, p, cx| this.sort_side(SideId::Right, SortColumn::Ext, cx),
            cm_RightSortBySize => |this, p, cx| this.sort_side(SideId::Right, SortColumn::Size, cx),
            cm_RightSortByDate => |this, p, cx| this.sort_side(SideId::Right, SortColumn::Modified, cx),
            cm_RightSortByAttr => |this, p, cx| this.sort_side(SideId::Right, SortColumn::Attributes, cx),
            cm_RightReverseOrder => |this, p, cx| this.reverse_side(SideId::Right, cx),
            cm_UniversalSingleDirectSort => |this, p, cx| {
                let side = match actions::param(p, "panel") {
                    Some("inactive") => this.active.other(),
                    Some("left") => SideId::Left,
                    Some("right") => SideId::Right,
                    _ => this.active,
                };
                let sort = direct_sort(p);
                this.on_side(side, cx, |panel, cx| panel.choose_sort(sort, cx))
            },
            // Settings
            cm_SwitchIgnoreList => |this, p, cx| this.switch_ignore_list(p, cx),
            cm_HorizontalFilePanels => |this, p, cx| this.switch_horizontal(p, cx),
            cm_PanelsSplitterPerPos => |this, p, cx| {
                let percent = actions::param(p, "splitpct").and_then(|n| n.parse::<u16>().ok());
                this.set_splitter(percent.unwrap_or(50).min(100) * 10, true, cx)
            },
        );
        root.on_action(
            cx.listener(|this, _: &cm_EditNew, window, cx| this.edit_new_dialog(window, cx)),
        )
        .on_action(cx.listener(|this, _: &cm_OpenStash, window, cx| this.open_stash(window, cx)))
        .on_action(cx.listener(|this, a: &cm_SaveSelectionToFile, window, cx| {
            this.save_selection_to_file(&a.params, window, cx)
        }))
        .on_action(
            cx.listener(|this, a: &cm_LoadSelectionFromFile, window, cx| {
                this.load_selection_from_file(&a.params, window, cx)
            }),
        )
        .on_action(cx.listener(|this, _: &cm_CopyNoAsk, window, cx| {
            this.transfer_now(Transfer::Copy, window, cx)
        }))
        .on_action(cx.listener(|this, _: &cm_RenameNoAsk, window, cx| {
            this.transfer_now(Transfer::Move, window, cx)
        }))
        .on_action(cx.listener(|this, a: &cm_FocusSwap, window, cx| {
            let side = match actions::param(&a.params, "side") {
                Some("left") => SideId::Left,
                Some("right") => SideId::Right,
                _ => this.active.other(),
            };
            this.activate_side(side, window, cx)
        }))
        .on_action(cx.listener(|this, _: &cm_EditPath, window, cx| {
            if Config::get(cx).settings.layout.path_bar {
                this.edit_path(this.active, window, cx)
            }
        }))
        .on_action(cx.listener(|this, _: &cm_SrcOpenDrives, window, cx| {
            this.drive_list(this.active, window, cx)
        }))
        .on_action(cx.listener(|this, _: &cm_CmdLinePrev, window, cx| {
            this.step_command_history(true, window, cx)
        }))
        .on_action(cx.listener(|this, _: &cm_CmdLineNext, window, cx| {
            this.step_command_history(false, window, cx)
        }))
        .on_action(cx.listener(|_, _: &cm_Minimize, window, _| window.minimize_window()))
        // Tabs
        .on_action(
            cx.listener(|this, a: &cm_RenameTab, window, cx| {
                this.rename_tab(&a.params, window, cx)
            }),
        )
        .on_action(cx.listener(|this, _: &cm_MoveTabLeft, _, cx| this.move_tab(true, cx)))
        .on_action(cx.listener(|this, _: &cm_MoveTabRight, _, cx| this.move_tab(false, cx)))
        .on_action(cx.listener(|this, a: &cm_CloseAllTabs, window, cx| {
            let sides = sides(&a.params, this.active);
            this.open_confirm(
                tr("Remove all inactive tabs?"),
                move |this, window, cx| {
                    for side in &sides {
                        this.close_other_tabs(*side);
                    }
                    this.focus_active(window, cx);
                },
                window,
                cx,
            )
        }))
        .on_action(cx.listener(|this, a: &cm_CloseDuplicateTabs, window, cx| {
            for side in sides(&a.params, this.active) {
                this.close_duplicate_tabs(side, cx);
            }
            this.focus_active(window, cx);
        }))
        .on_action(
            cx.listener(|this, a: &cm_CopyAllTabsToOpposite, window, cx| {
                this.copy_tabs_across(sides(&a.params, this.active), window, cx)
            }),
        )
        .on_action(
            cx.listener(|this, _: &cm_DoAnyCmCommand, window, cx| {
                this.open_command_list(window, cx)
            }),
        )
        .on_action(cx.listener(|this, _: &cm_MainFontZoomIn, _, cx| this.zoom_font(true, cx)))
        .on_action(cx.listener(|this, _: &cm_MainFontZoomOut, _, cx| this.zoom_font(false, cx)))
        .on_action(cx.listener(|this, _: &cm_OpenTrash, window, cx| this.open_trash(window, cx)))
        // Files
        // One dialog shows and changes them.
        .on_action(cx.listener(|this, _: &cm_SetFileProperties, window, cx| {
            this.show_properties(window, cx)
        }))
        .on_action(
            cx.listener(|this, _: &cm_CheckSumCalc, window, cx| this.create_checksums(window, cx)),
        )
        .on_action(
            cx.listener(|this, _: &cm_CheckSumVerify, window, cx| {
                this.verify_checksums(window, cx)
            }),
        )
        .on_action(cx.listener(|this, _: &cm_FileSpliter, window, cx| this.split_file(window, cx)))
        .on_action(
            cx.listener(|this, _: &cm_FileLinker, window, cx| this.combine_files(window, cx)),
        )
        // The folder tree and the log
        .on_action(cx.listener(|this, _: &cm_TreeView, window, cx| this.toggle_tree(window, cx)))
        .on_action(
            cx.listener(|this, _: &cm_FocusTreeView, window, cx| this.focus_tree(window, cx)),
        )
        .on_action(cx.listener(|this, a: &cm_QuickView, window, cx| {
            this.quick_view_command(&a.params, window, cx)
        }))
        .on_action(cx.listener(|this, _: &cm_ViewLogFile, _, cx| this.view_log_file(cx)))
        .on_action(
            cx.listener(|this, _: &cm_ClearLogFile, window, cx| this.clear_log_file(window, cx)),
        )
        .on_action(cx.listener(|this, _: &cm_GitStage, window, cx| {
            this.git_action(GitAction::Stage, window, cx)
        }))
        .on_action(cx.listener(|this, _: &cm_GitUnstage, window, cx| {
            this.git_action(GitAction::Unstage, window, cx)
        }))
        .on_action(cx.listener(|this, _: &cm_GitDiscard, window, cx| {
            this.git_action(GitAction::Discard, window, cx)
        }))
        .on_action(
            cx.listener(|this, _: &cm_GitCommit, window, cx| this.open_commit_window(window, cx)),
        )
        .on_action(cx.listener(|this, _: &cm_GitFetch, window, cx| {
            this.git_remote(Remote::Fetch, window, cx)
        }))
        .on_action(
            cx.listener(|this, _: &cm_GitPull, window, cx| {
                this.git_remote(Remote::Pull, window, cx)
            }),
        )
        .on_action(
            cx.listener(|this, _: &cm_GitPush, window, cx| {
                this.git_remote(Remote::Push, window, cx)
            }),
        )
        .on_action(cx.listener(|this, _: &cm_GitResolve, window, cx| this.git_resolve(window, cx)))
        .on_action(cx.listener(|this, _: &cm_GitContinue, window, cx| {
            this.git_remote(Remote::Continue, window, cx)
        }))
        .on_action(cx.listener(|this, _: &cm_GitAbort, window, cx| {
            this.git_remote(Remote::Abort, window, cx)
        }))
        .on_action(
            cx.listener(|this, _: &cm_GitSwitch, window, cx| this.git_switch(None, window, cx)),
        )
        .on_action(
            cx.listener(|this, _: &cm_GitShowChanged, window, cx| {
                this.git_show_changed(window, cx)
            }),
        )
        .on_action(cx.listener(|this, _: &cm_GitMarkChanged, _, cx| this.git_mark_changed(cx)))
        .on_action(cx.listener(|this, _: &cm_GitHistory, window, cx| this.git_history(window, cx)))
        .on_action(cx.listener(|this, _: &cm_GitIgnore, window, cx| this.git_ignore(window, cx)))
        .on_action(
            cx.listener(|this, _: &cm_GitCopyWebAddress, _, cx| this.git_copy_web_address(cx)),
        )
        .on_action(
            cx.listener(|this, _: &cm_GitOpenVersion, window, cx| {
                this.git_open_version(window, cx)
            }),
        )
        .on_action(cx.listener(|this, _: &cm_GitCompareFolder, window, cx| {
            this.git_compare_folder(window, cx)
        }))
        .on_action(
            cx.listener(|this, _: &cm_GitStashSave, window, cx| this.git_stash_save(window, cx)),
        )
        .on_action(
            cx.listener(|this, _: &cm_GitStashList, window, cx| this.git_stash_list(window, cx)),
        )
        .on_action(cx.listener(|this, _: &cm_GitClone, window, cx| this.git_clone(window, cx)))
        .on_action(cx.listener(|this, _: &cm_GitTrust, window, cx| {
            this.show_git_problem(this.active, window, cx)
        }))
        // Searches and tabs
        .on_action(cx.listener(|this, a: &cm_AddNewSearch, window, cx| {
            this.open_find(&a.params, window, cx)
        }))
        .on_action(
            cx.listener(|this, _: &cm_ViewSearches, window, cx| this.view_searches(window, cx)),
        )
        .on_action(cx.listener(|this, _: &cm_DeleteSearches, _, cx| this.close_searches(cx)))
        .on_action(cx.listener(|this, a: &cm_SaveTabs, window, cx| {
            this.save_tabs_file(&a.params, window, cx)
        }))
        .on_action(cx.listener(|this, a: &cm_LoadTabs, window, cx| {
            this.load_tabs_file(&a.params, window, cx)
        }))
        // Options pages
        .on_action(cx.listener(|this, _: &cm_ConfigArchivers, window, cx| {
            this.open_options_page(Page::Archivers, window, cx)
        }))
        .on_action(
            cx.listener(|this, _: &cm_FileAssoc, window, cx| this.open_file_types(window, cx)),
        )
        .on_action(cx.listener(|this, _: &cm_ConfigFolderTabs, window, cx| {
            this.open_options_page(Page::FolderTabs, window, cx)
        }))
        .on_action(cx.listener(|this, _: &cm_ConfigHotKeys, window, cx| {
            this.open_options_page(Page::Hotkeys, window, cx)
        }))
        // Upstream shows a help page with the keys; the page has them all.
        .on_action(cx.listener(|this, _: &cm_Keyboard, window, cx| {
            this.open_options_page(Page::Hotkeys, window, cx)
        }))
        .on_action(cx.listener(|this, _: &cm_ConfigTooltips, window, cx| {
            this.open_options_page(Page::Tooltips, window, cx)
        }))
        .on_action(cx.listener(|this, _: &cm_About, window, cx| this.open_about(window, cx)))
    }

    fn on_side(
        &mut self,
        side: SideId,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut FilePanel, &mut Context<FilePanel>),
    ) {
        self.side_panel(side).clone().update(cx, f);
    }

    fn sort_side(&mut self, side: SideId, column: SortColumn, cx: &mut Context<Self>) {
        self.on_side(side, cx, |panel, cx| panel.sort_by(column, cx));
    }

    fn reverse_side(&mut self, side: SideId, cx: &mut Context<Self>) {
        self.on_side(side, cx, |panel, cx| {
            let mut sort = panel.model().sort();
            sort.descending = !sort.descending;
            panel.choose_sort(sort, cx)
        });
    }

    /// `cm_LeftEqualRight`: `side` shows the other one's folder.
    fn same_folder(&mut self, side: SideId, cx: &mut Context<Self>) {
        let location = self.side_panel(side.other()).read(cx).location().clone();
        self.on_side(side, cx, |panel, cx| panel.navigate(location, None, cx));
    }

    fn jump(&mut self, to: Jump, cx: &mut Context<Self>) {
        self.update_active(cx, |panel, cx| panel.jump(to, cx));
    }

    // --- selection ------------------------------------------------------------

    fn select_names(&mut self, names: Vec<OsString>, cx: &mut Context<Self>) {
        self.update_active(cx, |panel, cx| panel.select_names(names, cx));
    }

    /// `cm_MarkCurrentName`: files with the cursor's name and any extension;
    /// `cm_MarkCurrentNameExt`: with the same extension too (in a flat view
    /// from several folders).
    fn mark_same_name(&mut self, with_ext: bool, on: bool, cx: &mut Context<Self>) {
        self.update_active(cx, |panel, cx| {
            panel.update_model(cx, |model| model.select_same_name(with_ext, on))
        });
    }

    fn mark_same_folder(&mut self, on: bool, cx: &mut Context<Self>) {
        self.update_active(cx, |panel, cx| {
            panel.update_model(cx, |model| model.select_same_folder(on))
        });
    }

    /// A path typed for a selection file, against the active folder.
    fn selection_path(&self, text: &str, cx: &App) -> Option<PathBuf> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let dir = self
            .active_panel()
            .read(cx)
            .location()
            .local_dir()?
            .join("");
        Some(match text.strip_prefix("~/") {
            Some(rest) => crate::location::home_dir()?.join(rest),
            None => dir.join(text),
        })
    }

    fn save_selection_to_file(
        &mut self,
        params: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text: String = self
            .active_panel()
            .read(cx)
            .model()
            .selected_in_order()
            .map(|name| format!("{}\n", name.to_string_lossy()))
            .collect();
        if text.is_empty() {
            return self.show_message(tr("No files selected").into(), cx);
        }
        self.update_active(cx, |panel, _| panel.save_selection());
        self.ask_and_write("selection.txt", text, params, window, cx);
    }

    /// Writes `text` to the file of `params`, or to one the user names; asks
    /// before it replaces one.
    fn ask_and_write(
        &mut self,
        name: &str,
        text: String,
        params: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = params.first().and_then(|p| self.selection_path(p, cx)) {
            return self.write_text(path, text, true, window, cx);
        }
        self.open_prompt(
            tr("Save to file:"),
            name,
            false,
            move |this, path, _, window, cx| {
                if let Some(path) = this.selection_path(&path, cx) {
                    this.write_text(path, text.clone(), false, window, cx);
                }
            },
            window,
            cx,
        );
    }

    fn write_text(
        &mut self,
        path: PathBuf,
        text: String,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (file, content) = (path.clone(), text.clone());
        let written = file_task(move || {
            let mut options = std::fs::OpenOptions::new();
            options.write(true);
            if replace {
                options.create(true).truncate(true);
            } else {
                options.create_new(true);
            }
            options
                .open(&file)
                .and_then(|mut file| std::io::Write::write_all(&mut file, content.as_bytes()))
        });
        cx.spawn_in(window, async move |this, cx| {
            let written = written.await;
            this.update_in(cx, |this, window, cx| match written {
                Ok(()) => this.show_message(trf!("Saved: {}", path.display()), cx),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => this.open_confirm(
                    trf!("File {} exists, overwrite?", path.display()),
                    move |this, window, cx| {
                        this.write_text(path.clone(), text.clone(), true, window, cx)
                    },
                    window,
                    cx,
                ),
                Err(err) => this.show_message(trf!("{}: {err}", path.display(), err), cx),
            })
            .ok();
        })
        .detach();
    }

    fn load_selection_from_file(
        &mut self,
        params: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = params.first().and_then(|p| self.selection_path(p, cx)) {
            return self.read_selection(path, cx);
        }
        self.open_prompt(
            tr("Load the selection from file:"),
            "selection.txt",
            false,
            |this, path, _, _, cx| {
                if let Some(path) = this.selection_path(&path, cx) {
                    this.read_selection(path, cx);
                }
            },
            window,
            cx,
        );
    }

    fn read_selection(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let file = path.clone();
        let text = file_task(move || std::fs::read(&file));
        cx.spawn(async move |this, cx| {
            let text = text.await;
            this.update(cx, |this, cx| match text {
                Ok(text) => this.select_names(names(&String::from_utf8_lossy(&text)), cx),
                Err(err) => this.show_message(trf!("{}: {err}", path.display(), err), cx),
            })
            .ok();
        })
        .detach();
    }

    // --- tabs -------------------------------------------------------------------

    /// `cm_RenameTab [TITLE]`: a title kept instead of the folder's name; an
    /// empty one gives that back.
    fn rename_tab(&mut self, params: &[String], window: &mut Window, cx: &mut Context<Self>) {
        let side = self.active;
        if let Some(title) = params.first() {
            let title = title.clone();
            let side = &mut self.sides[side as usize];
            side.tabs[side.active].title = title;
            return cx.notify();
        }
        let (panel, title) = {
            let side = &self.sides[side as usize];
            let tab = &side.tabs[side.active];
            let title = match tab.title.as_str() {
                "" => tab.panel.read(cx).title(),
                title => title.to_owned(),
            };
            (tab.panel.clone(), title)
        };
        self.open_prompt(
            tr("New tab name:"),
            &title,
            false,
            move |this, title, _, _, cx| {
                // The tab may have moved meanwhile.
                let tab = this
                    .sides
                    .iter_mut()
                    .flat_map(|side| &mut side.tabs)
                    .find(|tab| tab.panel == panel);
                if let Some(tab) = tab {
                    tab.title = title.trim().to_owned();
                    cx.notify();
                }
            },
            window,
            cx,
        );
    }

    fn move_tab(&mut self, left: bool, cx: &mut Context<Self>) {
        let side = &mut self.sides[self.active as usize];
        let to = match left {
            true => side.active.checked_sub(1),
            false => Some(side.active + 1).filter(|to| *to < side.tabs.len()),
        };
        if let Some(to) = to {
            side.tabs.swap(side.active, to);
            side.active = to;
            side.tab_shown = None;
            cx.notify();
        }
    }

    /// All but the active tab and the locked ones.
    fn close_other_tabs(&mut self, side: SideId) {
        let side = &mut self.sides[side as usize];
        let active = side.tabs[side.active].panel.clone();
        side.tabs
            .retain(|tab| tab.panel == active || tab.lock != dc_config::TabLock::Normal);
        side.show_tab(&active);
    }

    fn close_duplicate_tabs(&mut self, side: SideId, cx: &mut Context<Self>) {
        let side = &mut self.sides[side as usize];
        let places: Vec<Location> = side
            .tabs
            .iter()
            .map(|tab| tab.panel.read(cx).location().clone())
            .collect();
        let tabs: Vec<(&Location, bool, bool)> = places
            .iter()
            .zip(&side.tabs)
            .map(|(place, tab)| {
                let locked = tab.lock != dc_config::TabLock::Normal;
                (place, !tab.title.is_empty(), locked)
            })
            .collect();
        let keep = without_duplicates(&tabs);
        // One with the active tab's folder is always left.
        let active = match keep.contains(&side.active) {
            true => side.active,
            false => keep
                .iter()
                .copied()
                .find(|at| places[*at] == places[side.active])
                .unwrap_or(keep[0]),
        };
        let active = side.tabs[active].panel.clone();
        let mut at = 0;
        side.tabs.retain(|_| {
            at += 1;
            keep.contains(&(at - 1))
        });
        side.show_tab(&active);
    }

    /// `cm_CopyAllTabsToOpposite`: the folders of a side's tabs in new tabs
    /// of the other.
    fn copy_tabs_across(
        &mut self,
        sides: Vec<SideId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // First all, so that both sides get only what the other had.
        let places: Vec<(SideId, Location)> = sides
            .into_iter()
            .flat_map(|side| {
                let tabs = &self.sides[side as usize].tabs;
                tabs.iter()
                    .map(|tab| (side.other(), tab.panel.read(cx).location().clone()))
                    .collect::<Vec<_>>()
            })
            .collect();
        for (side, place) in places {
            self.new_tab(side, place, false, window, cx);
        }
    }

    // --- names and folders ------------------------------------------------------

    /// `cm_CopyPathOfFilesToClip`: the folder of each selected entry.
    fn paths_to_clipboard(&mut self, separator: bool, cx: &mut Context<Self>) {
        let panel = self.active_panel().read(cx);
        let location = panel.location().clone();
        let lines: Vec<String> = panel
            .model()
            .targets()
            .iter()
            .map(|row| {
                // In a flat view names hold folders.
                let parent = Path::new(&row.entry.name)
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(|p| location.child(p.as_os_str()));
                let place = parent.as_ref().unwrap_or(&location);
                match separator {
                    true => place.with_separator(),
                    // Only roots end in one, and archives.
                    false => {
                        let text = place.to_string();
                        let is_root = matches!(place, Location::Local(p) if p.parent().is_none());
                        match text.strip_suffix('/') {
                            Some(rest) if !is_root => rest.to_owned(),
                            _ => text,
                        }
                    }
                }
            })
            .collect();
        if !lines.is_empty() {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(lines.join("\n")));
        }
    }

    /// `cm_ChangeDir`: `activepath=`, `inactivepath=`, `leftpath=`,
    /// `rightpath=`, or just the path.
    fn change_dir(&mut self, params: &[String], cx: &mut Context<Self>) {
        for param in params {
            let (side, path) = match param.split_once('=') {
                Some(("activepath", path)) => (self.active, path),
                Some(("inactivepath", path)) => (self.active.other(), path),
                Some(("leftpath", path)) => (SideId::Left, path),
                Some(("rightpath", path)) => (SideId::Right, path),
                _ if params.len() == 1 => (self.active, param.as_str()),
                _ => continue,
            };
            let path = self.path_parameter(path, cx);
            if !path.is_empty() {
                self.go_to_text(self.side_panel(side).clone(), path, None, cx);
            }
        }
    }

    /// A path in a command's parameters, with its variables replaced.
    fn path_parameter(&self, path: &str, cx: &App) -> String {
        let context = self.param_context(cx);
        let env = |name: &str| std::env::var(name).ok();
        let options = PrepareOptions {
            replace_tilde: true,
            normalize_separators: false,
        };
        let home = crate::location::home_dir();
        let path = params::prepare(path, &context, options, &env, home.as_deref(), &mut Quiet).text;
        path.trim_matches('"').to_owned()
    }

    /// `cm_ShellExecute` (`doublecmd/src/umaincommands.pas:1451`): what the
    /// system does with the path in the parameter, else with the file or
    /// folder under the cursor (`..`: the folder shown). Unlike Enter, the
    /// user's own actions, archives and folders in the panel do not count.
    fn shell_execute(&mut self, params: &[String], cx: &mut Context<Self>) {
        let panel = self.active_panel().clone();
        let state = panel.read(cx);
        let dir = state.location().local_dir().map(Path::to_path_buf);
        let row = state.model().cursor_row();
        let path = if let Some(param) = params.first() {
            let path = self.path_parameter(param, cx);
            if path.is_empty() {
                return;
            }
            dir.unwrap_or_default().join(path)
        } else if let Some(dir) = dir {
            match row {
                Some(row) => dir.join(&row.entry.name),
                None => dir,
            }
        } else {
            let message = match row {
                Some(row) if !row.entry.is_dir_like() => {
                    let name = row.entry.name.clone();
                    return self.open_copy(panel, &name, crate::workspace::Purpose::Launch, cx);
                }
                _ => tr("This works with local files only"),
            };
            return self.show_message(message.into(), cx);
        };
        self.start_program(
            path.display().to_string(),
            move || dc_platform::launch::execute(&path),
            cx,
        );
    }

    /// `cm_EditNew` (Shift+F4, `doublecmd/src/umaincommands.pas:3909`): asks
    /// for a name, makes the file unless it exists, and edits it.
    fn edit_new_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refuses_changes(cx) {
            return;
        }
        let panel = self.active_panel().read(cx);
        let Some(dir) = panel.location().local_dir().map(Path::to_path_buf) else {
            return self.show_message(tr("This works with local files only").into(), cx);
        };
        let suggestion = match panel.model().cursor_row() {
            Some(row) => row.name.clone(),
            None => "new.txt".to_owned(),
        };
        self.open_prompt(
            tr("Edit new file"),
            &suggestion,
            false,
            move |this, text, _, window, cx| this.edit_new(dir.join(text.trim()), window, cx),
            window,
            cx,
        );
    }

    fn edit_new(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let made = {
            let path = path.clone();
            file_task(move || make_file(&path))
        };
        cx.spawn_in(window, async move |this, cx| {
            let made = made.await;
            this.update_in(cx, |this, window, cx| {
                match made {
                    Ok(true) => this.show_new_file(&path, cx),
                    Ok(false) => {}
                    Err(err) => {
                        return this.show_message(format!("{}: {err}", path.display()), cx);
                    }
                }
                this.edit_file(path, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Lists the folder of the new file `path` again where it is shown; the
    /// active panel's cursor goes to the file.
    fn show_new_file(&mut self, path: &Path, cx: &mut Context<Self>) {
        let path = crate::location::normalize(path);
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return;
        };
        let active = self.active_panel().clone();
        for panel in self.all_panels() {
            if panel.read(cx).location().local_dir() != Some(dir) {
                continue;
            }
            panel.update(cx, |panel_state, cx| {
                if panel == active {
                    panel_state.focus_name(name.to_owned(), cx);
                }
                panel_state.refresh(cx);
            });
        }
    }

    /// `cm_CopyNoAsk`, `cm_RenameNoAsk`.
    fn transfer_now(&mut self, transfer: Transfer, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.active_panel().clone();
        let (from, names) = {
            let panel = source.read(cx);
            let names: Vec<OsString> = panel
                .model()
                .targets()
                .iter()
                .map(|row| row.entry.name.clone())
                .collect();
            (panel.location().clone(), names)
        };
        if names.is_empty() {
            return;
        }
        let target = self.other_panel().read(cx).location().clone();
        self.transfer_prompt(
            transfer,
            from,
            names,
            &target,
            Some(source),
            false,
            window,
            cx,
        );
    }

    /// `cm_FlatViewSel`: the selected files and those in the selected
    /// folders.
    fn flat_view_of_selection(&mut self, cx: &mut Context<Self>) {
        let panel = self.active_panel().clone();
        if panel.read(cx).is_flat() {
            return panel.update(cx, |panel, cx| panel.toggle_flat(cx));
        }
        let (dir, dirs, files) = {
            let panel = panel.read(cx);
            let Location::Local(dir) = panel.location().clone() else {
                return self.show_message(
                    tr("The flat view of a selection works in local folders only").into(),
                    cx,
                );
            };
            let (dirs, files): (Vec<_>, Vec<_>) = panel
                .model()
                .targets()
                .iter()
                .map(|row| (row.entry.is_dir_like(), dir.join(&row.entry.name)))
                .partition(|(is_dir, _)| *is_dir);
            let paths = |list: Vec<(bool, PathBuf)>| list.into_iter().map(|(_, path)| path);
            (
                dir,
                paths(dirs).collect::<Vec<_>>(),
                paths(files).collect::<Vec<_>>(),
            )
        };
        if dirs.is_empty() && files.is_empty() {
            return;
        }
        let generation = panel.read(cx).generation();
        let found = file_task(move || {
            let mut out = files;
            files_below(dirs, &mut out);
            out
        });
        cx.spawn(async move |_, cx| {
            let found = found.await;
            panel.update(cx, |panel, cx| {
                // The user may have gone on meanwhile.
                if panel.generation() == generation {
                    panel.show_results(Location::Local(dir), found, cx);
                }
            });
        })
        .detach();
    }

    // --- settings -----------------------------------------------------------------

    pub(crate) fn save_settings(&mut self, cx: &mut Context<Self>) {
        let saved = cx.update_global::<Config, _>(|config, _| config.save());
        if let Err(err) = saved {
            self.show_message(trf!("Settings not saved: {err}", err), cx);
        }
    }

    fn switch_ignore_list(&mut self, params: &[String], cx: &mut Context<Self>) {
        let wanted = actions::param(params, "ignorelist")
            .map(|value| matches!(value, "1" | "true" | "on" | "yes"));
        cx.update_global::<Config, _>(|config, _| {
            let list = &mut config.settings.ignore_list;
            list.enabled = wanted.unwrap_or(!list.enabled);
            config.update_ignore();
        });
        self.save_settings(cx);
        self.refresh_ignore(cx);
        cx.notify();
    }

    fn switch_horizontal(&mut self, params: &[String], cx: &mut Context<Self>) {
        cx.update_global::<Config, _>(|config, _| {
            let layout = &mut config.settings.layout;
            layout.horizontal_panels = match actions::param(params, "mode") {
                Some("vertical") => false,
                Some("horizontal") => true,
                _ => !layout.horizontal_panels,
            };
        });
        self.save_settings(cx);
        cx.notify();
    }

    /// Puts the divider between the panels, in thousandths of the room from
    /// the left (or the top).
    pub(crate) fn set_splitter(&mut self, permille: u16, save: bool, cx: &mut Context<Self>) {
        cx.update_global::<Config, _>(|config, _| {
            config.settings.layout.splitter = permille.min(1000);
        });
        if save {
            self.save_settings(cx);
        }
        cx.notify();
    }

    /// `cm_MainFontZoomIn`, `cm_MainFontZoomOut`: the panels' font a point
    /// larger or smaller, and kept.
    pub(crate) fn zoom_font(&mut self, larger: bool, cx: &mut Context<Self>) {
        cx.update_global::<Config, _>(|config, _| {
            let font = &mut config.settings.fonts.main;
            let now = match font.size > 0.0 {
                true => font.size,
                false => crate::fonts::Place::Main.default_points(),
            };
            let step = if larger { 1.0 } else { -1.0 };
            // Whole points; upstream's limits for this font.
            font.size = (now + step).round().clamp(6.0, 200.0);
        });
        self.save_settings(cx);
        cx.refresh_windows();
    }

    // --- others -------------------------------------------------------------------

    /// `cm_CmdLinePrev`/`Next`: the older or the newer command, as Up and
    /// Down in upstream's command line.
    fn step_command_history(&mut self, older: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.command_line.read(cx).value().to_string();
        let at = self.command_history.iter().position(|c| *c == text);
        let next = match (at, older) {
            (None, true) => 0,
            (Some(at), true) => at + 1,
            (Some(at), false) if at > 0 => at - 1,
            _ => return,
        };
        let Some(command) = self.command_history.get(next).cloned() else {
            return;
        };
        self.command_line.update(cx, |input, cx| {
            input.set_value(command, window, cx);
            input.focus(window, cx);
        });
    }
}

/// Makes the empty file `path`; `false` if there is one already, which
/// stays as it is. Blocking.
fn make_file(path: &Path) -> std::io::Result<bool> {
    use std::io::{Error, ErrorKind};
    if path.is_dir() {
        return Err(Error::new(
            ErrorKind::IsADirectory,
            tr("There is a folder with this name"),
        ));
    }
    match std::fs::File::create_new(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_file_never_replaces_one() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("new.txt");
        assert!(make_file(&file).unwrap());
        std::fs::write(&file, "kept").unwrap();
        assert!(!make_file(&file).unwrap());
        assert_eq!(std::fs::read(&file).unwrap(), b"kept");
        assert!(make_file(dir.path()).is_err());
        assert!(make_file(&dir.path().join("missing/new.txt")).is_err());
    }

    fn p(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn sides_from_parameters() {
        use SideId::{Left, Right};
        for (text, expected) in [
            ("", vec![Left]),
            ("side=both", vec![Left, Right]),
            ("BothTabs", vec![Left, Right]),
            ("side=inactive", vec![Right]),
            ("InactiveTabs", vec![Right]),
            ("RightTabs", vec![Right]),
            ("ActiveTabs", vec![Left]),
        ] {
            assert!(sides(&p(text), Left) == expected, "{text}");
        }
    }

    #[test]
    fn duplicate_tabs() {
        // Folder, renamed, locked.
        let left = |tabs: &[(char, bool, bool)]| without_duplicates(tabs);
        assert_eq!(left(&[('a', false, false)]), [0]);
        assert_eq!(
            left(&[
                ('a', false, false),
                ('b', false, false),
                ('a', false, false)
            ]),
            [0, 1]
        );
        // The renamed one stays, wherever it is.
        assert_eq!(left(&[('a', false, false), ('a', true, false)]), [1]);
        assert_eq!(left(&[('a', true, false), ('a', false, false)]), [0]);
        // A locked one is stronger than a renamed one.
        assert_eq!(left(&[('a', true, false), ('a', false, true)]), [1]);
        assert_eq!(
            left(&[('a', false, true), ('a', false, true), ('a', false, false)]),
            [0, 1]
        );
        let many = [('a', false, false), ('a', false, false), ('a', true, false)];
        assert_eq!(left(&many), [2]);
    }

    #[test]
    fn sorting_from_parameters() {
        let sort = direct_sort(&p("panel=left column=size order=descending"));
        assert!(sort.column == SortColumn::Size && sort.descending);
        let sort = direct_sort(&p("column=datetime"));
        assert!(sort.column == SortColumn::Modified && !sort.descending);
    }

    #[test]
    fn names_of_a_saved_selection() {
        assert_eq!(names("a b\r\n\nc"), ["a b", "c"]);
    }

    #[test]
    fn files_below_folders() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::write(root.join("a/1"), "").unwrap();
        std::fs::write(root.join("a/b/2"), "").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root, root.join("a/up")).unwrap();
        let mut out = vec![root.join("x")];
        files_below(vec![root.join("a")], &mut out);
        out.sort();
        let mut expected = vec![root.join("a/1"), root.join("a/b/2"), root.join("x")];
        if cfg!(unix) {
            expected.insert(2, root.join("a/up"));
        }
        assert_eq!(out, expected);
    }
}
