// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Hotlist editor tools: the path helper menu beside the path fields
//! (upstream `TSpecialDirList.PopulateMenuWithSpecialDir(mp_PATHHELPER)`
//! and `SpecialDirMenuClick`, `doublecmd/src/uspecialdir.pas`) and
//! `.hotlist` import, export, backup and restore (upstream
//! `miImportFromAnythingClick` / `miExportToAnythingClick`,
//! `doublecmd/src/frames/foptionsdirectoryhotlist.pas`).

use std::path::{Path, PathBuf};

use dc_config::{
    HotlistItem, SpecialKind,
    hotlist::{caption_with_path, expand_path, make_relative},
};
use gpui::{App, Context, PathPromptOptions, WeakEntity, Window};
use gpui_component::menu::{PopupMenu, PopupMenuItem};

use crate::{
    config::Config,
    hotlist::HotlistEditor,
    i18n::{tr, trf},
};

/// What a path helper entry does to the field.
#[derive(Clone)]
pub(crate) enum Helper {
    /// "Use …": the variable or hotlist path itself.
    Use(String),
    /// "Make relative to …": `var` stands for `base`.
    Relative { var: String, base: String },
    /// "Make path absolute".
    Absolute,
    /// "Add path from active/inactive frame".
    Panel { other: bool },
    /// "Browse and use selected path".
    Browse,
}

/// A file operation of the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileOp {
    /// Import a `.hotlist` file: its entries are added at the end.
    Import,
    /// Restore a backup: it replaces every entry.
    Restore,
    /// Export every entry (`true`) or the selected one.
    Export(bool),
}

impl FileOp {
    pub(crate) fn caption(self) -> &'static str {
        match self {
            Self::Import => tr("Import from"),
            Self::Restore => tr("Restore from"),
            Self::Export(_) => tr("Export to"),
        }
    }
}

/// What the "hotdir" sub-menus of the helper do.
#[derive(Clone)]
struct HotdirMenu {
    /// "Make relative to" instead of "Use".
    relative: bool,
    show_path: bool,
    editor: WeakEntity<HotlistEditor>,
    target: bool,
}

/// The working copy's entries as the "hotdir" sub-menus of the helper,
/// sub-menus included.
fn hotdir_menu(
    mut menu: PopupMenu,
    items: Vec<HotlistItem>,
    how: HotdirMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    for item in items {
        match item {
            HotlistItem::Dir(d) => {
                let label = if how.show_path {
                    caption_with_path(&d.name, &d.path)
                } else {
                    d.name.clone()
                };
                let helper = if how.relative {
                    Helper::Relative {
                        var: d.path.clone(),
                        base: d.path.clone(),
                    }
                } else {
                    Helper::Use(d.path.clone())
                };
                menu = menu.item(helper_item(label, helper, how.editor.clone(), how.target));
            }
            HotlistItem::Menu { name, items } => {
                let how = how.clone();
                menu = menu.submenu(name, window, cx, move |m, window, cx| {
                    hotdir_menu(m, items.clone(), how.clone(), window, cx)
                });
            }
            HotlistItem::Separator => menu = menu.separator(),
            HotlistItem::Command { .. } => {}
        }
    }
    menu
}

fn helper_item(
    label: String,
    helper: Helper,
    editor: WeakEntity<HotlistEditor>,
    target: bool,
) -> PopupMenuItem {
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        editor
            .update(cx, |editor, cx| {
                editor.apply_helper(target, helper.clone(), window, cx)
            })
            .ok();
    })
}

/// Builds the path helper menu for the path (`target` false) or target
/// field: upstream's order, Windows groups left out.
pub(crate) fn path_helper_menu(
    menu: PopupMenu,
    editor: WeakEntity<HotlistEditor>,
    target: bool,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(entity) = editor.upgrade() else {
        return menu;
    };
    let items = entity.read(cx).list.items.clone();
    let config = Config::get(cx);
    let show_path = config.settings.hotlist.show_path;
    let dirs: Vec<_> = config
        .special_dirs()
        .into_iter()
        .filter(|d| d.in_menus())
        .collect();
    let mut menu = crate::main_menu_bar::scroll_if_needed(menu, window);
    for relative in [false, true] {
        for (kind, use_title, relative_title) in [
            (
                SpecialKind::Commander,
                tr("Use Double Commander special path..."),
                tr("Make relative to Double Commander special path..."),
            ),
            (
                SpecialKind::Environment,
                tr("Use environment variable..."),
                tr("Make relative to environment variable..."),
            ),
        ] {
            let group: Vec<_> = dirs.iter().filter(|d| d.kind == kind).cloned().collect();
            if group.is_empty() {
                continue;
            }
            let editor = editor.clone();
            let title = if relative { relative_title } else { use_title };
            menu = menu.submenu(title, window, cx, move |mut m, window, _| {
                m = crate::main_menu_bar::scroll_if_needed(m, window);
                for d in &group {
                    let label = if show_path {
                        caption_with_path(&d.name, &d.path)
                    } else {
                        d.name.clone()
                    };
                    let helper = if relative {
                        Helper::Relative {
                            var: d.name.clone(),
                            base: d.path.clone(),
                        }
                    } else {
                        Helper::Use(d.name.clone())
                    };
                    m = m.item(helper_item(label, helper, editor.clone(), target));
                }
                m
            });
        }
        let hotdirs = items.clone();
        let how = HotdirMenu {
            relative,
            show_path,
            editor: editor.clone(),
            target,
        };
        let title = if relative {
            tr("Make relative to hotdir path")
        } else {
            tr("Use hotdir path")
        };
        menu = menu
            .submenu(title, window, cx, move |m, window, cx| {
                let m = crate::main_menu_bar::scroll_if_needed(m, window);
                hotdir_menu(m, hotdirs.clone(), how.clone(), window, cx)
            })
            .separator();
    }
    for (label, helper) in [
        (tr("Make path absolute"), Some(Helper::Absolute)),
        ("-", None),
        (
            tr("Add path from active frame"),
            Some(Helper::Panel { other: false }),
        ),
        (
            tr("Add path from inactive frame"),
            Some(Helper::Panel { other: true }),
        ),
        (tr("Browse and use selected path"), Some(Helper::Browse)),
    ] {
        menu = match helper {
            Some(helper) => menu.item(helper_item(label.into(), helper, editor.clone(), target)),
            None => menu.separator(),
        };
    }
    menu
}

/// The configuration directory (for backups and file defaults), else home.
fn config_dir(cx: &App) -> PathBuf {
    Config::get(cx)
        .path
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .or_else(crate::location::home_dir)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Upstream `GetDateTimeInStrEZSortable`: `2026-12-11@09-05-07`.
fn sortable_now() -> String {
    jiff::Zoned::now().strftime("%Y-%m-%d@%H-%M-%S").to_string()
}

impl HotlistEditor {
    /// Upstream `SpecialDirMenuClick`: changes the path or target field.
    pub(crate) fn apply_helper(
        &mut self,
        target: bool,
        helper: Helper,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let field = if target {
            self.target.clone()
        } else {
            self.path.clone()
        };
        let original = field.read(cx).value().to_string();
        let result = match helper {
            Helper::Use(value) => value,
            Helper::Relative { var, base } => {
                Config::get(cx).with_path_vars(|vars| make_relative(&original, &var, &base, vars))
            }
            Helper::Absolute => Config::get(cx).with_path_vars(|vars| expand_path(&original, vars)),
            Helper::Panel { other } => match self.panel_dir(other, cx) {
                Some(dir) => dir.display().to_string(),
                None => return,
            },
            Helper::Browse => {
                let rx = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(tr("Use").into()),
                });
                cx.spawn_in(window, async move |this, cx| {
                    let chosen = rx.await;
                    this.update_in(cx, |this, window, cx| match chosen {
                        Ok(Ok(Some(paths))) => {
                            if let Some(dir) = paths.first() {
                                this.set_path_field(target, dir.display().to_string(), window, cx);
                            }
                        }
                        Ok(Ok(None)) => {}
                        Ok(Err(err)) => this.set_status(trf!("No folder chooser: {err}", err), cx),
                        Err(_) => {}
                    })
                    .ok();
                })
                .detach();
                return;
            }
        };
        self.set_path_field(target, result, window, cx);
    }

    fn set_path_field(
        &mut self,
        target: bool,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let field = if target {
            self.target.clone()
        } else {
            self.path.clone()
        };
        // Our entries keep paths without a trailing `/` (`/` itself stays).
        let value = if value.len() > 1 && !value.contains("://") {
            value.trim_end_matches('/').to_owned()
        } else {
            value
        };
        if field.read(cx).value().to_lowercase() == value.to_lowercase() {
            return;
        }
        field.update(cx, |input, cx| input.set_value(value, window, cx));
        self.store_fields(cx);
    }

    pub(crate) fn set_status(&mut self, text: String, cx: &mut Context<Self>) {
        self.status = Some(text);
        cx.notify();
    }

    fn set_info(&mut self, text: String, cx: &mut Context<Self>) {
        self.status = None;
        self.info = Some(text);
        cx.notify();
    }

    /// Upstream's Backup: the saved hotlist (not this working copy) to
    /// `<config>/Backup/Backup_<date>.hotlist`.
    pub(crate) fn backup(&mut self, cx: &mut Context<Self>) {
        let dir = config_dir(cx).join("Backup");
        let file = dir.join(format!("Backup_{}.hotlist", sortable_now()));
        let items = Config::get(cx).settings.hotlist.items.clone();
        let result = std::fs::create_dir_all(&dir)
            .map_err(|e| e.to_string())
            .and_then(|()| {
                dc_config::export_hotlist_file(&file, &items).map_err(|e| e.to_string())
            });
        match result {
            Ok(()) => self.set_info(
                format!("{} entries backed up to {}", count(&items), file.display()),
                cx,
            ),
            Err(err) => self.set_status(trf!("Backup failed: {err}", err), cx),
        }
    }

    /// Asks for the file of `op` with the desktop's file chooser; without
    /// one (no portal), the path is typed into the editor instead.
    pub(crate) fn start_file_op(
        &mut self,
        op: FileOp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if op == FileOp::Export(false) && self.selected.is_none() {
            return self.set_status(tr("Select the entry to export first").into(), cx);
        }
        let dir = config_dir(cx);
        let rx = match op {
            FileOp::Import | FileOp::Restore => cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(op.caption().split(' ').next().unwrap_or(tr("Open")).into()),
            }),
            FileOp::Export(_) => {
                let rx = cx.prompt_for_new_path(&dir, Some("New Directory Hotlist.hotlist"));
                cx.spawn_in(window, async move |this, cx| {
                    let chosen = rx.await;
                    this.update_in(cx, |this, window, cx| match chosen {
                        Ok(Ok(Some(path))) => this.finish_file_op(op, &path, window, cx),
                        Ok(Ok(None)) | Err(_) => {}
                        Ok(Err(err)) => this.ask_file_path(op, Some(err.to_string()), window, cx),
                    })
                    .ok();
                })
                .detach();
                return;
            }
        };
        cx.spawn_in(window, async move |this, cx| {
            let chosen = rx.await;
            this.update_in(cx, |this, window, cx| match chosen {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.first() {
                        this.finish_file_op(op, path, window, cx);
                    }
                }
                Ok(Ok(None)) | Err(_) => {}
                Ok(Err(err)) => this.ask_file_path(op, Some(err.to_string()), window, cx),
            })
            .ok();
        })
        .detach();
    }

    /// The typed-path fallback: shows the file row, filled with a default.
    fn ask_file_path(
        &mut self,
        op: FileOp,
        why: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(why) = why {
            tracing::info!("file chooser unavailable, asking for a path: {why}");
        }
        let dir = config_dir(cx);
        let default = match op {
            FileOp::Import => crate::location::Location::Local(dir).with_separator(),
            FileOp::Restore => {
                crate::location::Location::Local(dir.join("Backup")).with_separator()
            }
            FileOp::Export(_) => dir
                .join("New Directory Hotlist.hotlist")
                .display()
                .to_string(),
        };
        self.file_op = Some(op);
        self.file_path.update(cx, |input, cx| {
            input.set_value(default, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// OK in the file row.
    pub(crate) fn submit_file_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(op) = self.file_op.take() else {
            return;
        };
        let text = self.file_path.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return cx.notify();
        }
        let path = Config::get(cx).with_path_vars(|vars| PathBuf::from(expand_path(&text, vars)));
        self.finish_file_op(op, &path, window, cx);
        window.focus(&self.focus, cx);
    }

    pub(crate) fn cancel_file_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.file_op = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn finish_file_op(
        &mut self,
        op: FileOp,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match op {
            FileOp::Import | FileOp::Restore => {
                let items = match dc_config::import_hotlist_file(path) {
                    Ok(items) => items,
                    Err(err) => return self.set_status(err.to_string(), cx),
                };
                if items.is_empty() {
                    return self.set_status(
                        format!("{}: no Directory Hotlist entries", path.display()),
                        cx,
                    );
                }
                let n = count(&items);
                let first_new = if op == FileOp::Restore {
                    self.list.items = items;
                    0
                } else {
                    let at = self.list.items.len();
                    self.list.items.extend(items);
                    at
                };
                self.changed = true;
                self.select(Some(vec![first_new]), window, cx);
                let verb = if op == FileOp::Restore {
                    "restored"
                } else {
                    "imported"
                };
                self.set_info(format!("{n} entries {verb} from {}", path.display()), cx);
            }
            FileOp::Export(all) => {
                self.store_fields(cx);
                let items: Vec<HotlistItem> = if all {
                    self.list.items.clone()
                } else {
                    self.selected
                        .as_ref()
                        .and_then(|p| self.list.get(p))
                        .cloned()
                        .into_iter()
                        .collect()
                };
                if items.is_empty() {
                    return self.set_info(tr("Nothing to export").into(), cx);
                }
                match dc_config::export_hotlist_file(path, &items) {
                    Ok(()) => self.set_info(
                        format!("{} entries exported to {}", count(&items), path.display()),
                        cx,
                    ),
                    Err(err) => self.set_status(err.to_string(), cx),
                }
            }
        }
    }

    /// Upstream "Apply current settings to directory hotlist".
    pub(crate) fn apply_path_style(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.store_fields(cx);
        let before = self.list.items.clone();
        let mut list = self.list.clone();
        Config::get(cx).with_path_vars(|vars| list.apply_path_style(vars));
        self.list = list;
        if self.list.items != before {
            self.changed = true;
        }
        let selected = self.selected.clone();
        self.select(selected, window, cx);
    }
}

/// Entries in a tree, menus and separators included.
fn count(items: &[HotlistItem]) -> usize {
    items
        .iter()
        .map(|item| match item {
            HotlistItem::Menu { items, .. } => 1 + count(items),
            _ => 1,
        })
        .sum()
}
