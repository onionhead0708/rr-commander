// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The right-click menus of the panels and of the folder tabs (ADR-000114;
//! upstream shows the desktop's own file menu: `TShellContextMenu`,
//! `doublecmd/src/platform/unix/ushellcontextmenu.pas`, and `pmTabMenu`).

use gpui::{Context, Window};

use crate::{
    config::Config,
    dialog::MenuAt,
    i18n::{tr, trf},
    location::Location,
    workspace::{SideId, Workspace},
};

/// What a row of a menu does.
enum Item {
    Separator,
    Command(&'static str),
    Open(std::path::PathBuf, bool),
    OpenWith(dc_platform::apps::DesktopEntry, std::path::PathBuf),
    CopyPath(String),
    /// The sub-menu of git's commands.
    Git(Vec<&'static str>),
    /// One of the user's own, for this file or for the selection.
    Action(dc_config::FileAction, Option<std::path::PathBuf>),
    /// The Options page with this file's type.
    Configure,
}

/// The keys of `command`, for the right side of a menu.
pub(crate) fn keys_of(command: &str, cx: &gpui::App) -> String {
    let keys = |hotkeys: &[dc_config::Hotkey]| {
        hotkeys
            .iter()
            .filter(|h| h.form == "Main" && h.command == command && h.params.is_empty())
            .map(|h| h.shortcuts.join(" "))
            .next()
            .unwrap_or_default()
    };
    let hotkeys = &Config::get(cx).settings.hotkeys;
    match hotkeys.is_empty() {
        true => keys(&crate::keymap::default_hotkeys()),
        false => keys(hotkeys),
    }
}

impl Workspace {
    /// The menu for the cursor's entry (upstream `cm_ContextMenu`): a popup
    /// at `at` (the pointer after a right click), else a centred list
    /// (Shift+F10).
    pub(crate) fn context_menu(
        &mut self,
        at: Option<MenuAt>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = self.active_panel().read(cx);
        if let Some(row) = panel.model().cursor_or_gone().filter(|row| row.gone) {
            // Only git can do something with it.
            let name = row.entry.name.clone();
            let mut items: Vec<Item> = Vec::new();
            let git = panel.git_commands(cx);
            if !git.is_empty() {
                items.extend([Item::Git(git), Item::Separator]);
            }
            let path = panel.location().child(&name).to_string();
            items.push(Item::CopyPath(path));
            return self.show_items(name.to_string_lossy().into(), items, at, window, cx);
        }
        if panel.model().cursor_row().is_none() {
            return self.folder_menu(at, window, cx);
        }
        let location = panel.location().clone();
        if self.shell_menu(at, true, window, cx) {
            return;
        }
        let panel = self.active_panel().read(cx);
        let Some(row) = panel.model().cursor_row() else {
            return;
        };
        let is_dir = row.entry.is_dir_like();
        let name = row.entry.name.clone();
        let Location::Local(dir) = &location else {
            let mut items = vec![Item::Command("cm_Open"), Item::Command("cm_View")];
            items.extend([Item::Separator, Item::Command("cm_Copy")]);
            if location.git().is_none() {
                items.extend([Item::Command("cm_Rename"), Item::Command("cm_Delete")]);
            } else if !is_dir {
                items.extend([Item::Separator, Item::Command("cm_GitHistory")]);
            }
            items.extend([
                Item::Separator,
                Item::Command("cm_FileProperties"),
                Item::CopyPath(location.child(&name).to_string()),
            ]);
            return self.show_items(name.to_string_lossy().into(), items, at, window, cx);
        };
        let path = dir.join(&name);
        // Of a file that is not selected the selection is not meant.
        let selected = panel.model().is_selected(panel.model().cursor());
        let shown = name.to_string_lossy();
        let types = &Config::get(cx).settings.file_types;
        let actions: Vec<Item> = dc_config::file_types::menu_actions(types, &shown, is_dir)
            .into_iter()
            .map(|action| Item::Action(action.clone(), (!selected).then(|| path.clone())))
            .collect();
        let is_archive = !is_dir && crate::archives::is_archive(&name);
        let git = panel.git_commands(cx);
        let file = path.clone();
        let apps = crate::location::file_task(move || dc_platform::apps::apps_for_file(&file));
        cx.spawn_in(window, async move |this, cx| {
            let apps = apps.await;
            this.update_in(cx, |this, window, cx| {
                let mut items = vec![Item::Open(path.clone(), is_dir)];
                items.extend(
                    apps.into_iter()
                        .map(|app| Item::OpenWith(app, path.clone())),
                );
                if !actions.is_empty() {
                    items.push(Item::Separator);
                    items.extend(actions);
                    items.push(Item::Separator);
                }
                if is_dir {
                    items.push(Item::Command("cm_OpenDirInNewTab"));
                } else {
                    items.extend([Item::Command("cm_View"), Item::Command("cm_Edit")]);
                }
                if !git.is_empty() {
                    items.extend([Item::Separator, Item::Git(git)]);
                }
                items.extend([
                    Item::Separator,
                    Item::Command("cm_CutToClipboard"),
                    Item::Command("cm_CopyToClipboard"),
                    Item::Command("cm_PasteFromClipboard"),
                    Item::CopyPath(path.display().to_string()),
                    Item::Separator,
                    Item::Command("cm_RenameOnly"),
                    Item::Command("cm_Delete"),
                    Item::Separator,
                    Item::Command("cm_PackFiles"),
                ]);
                if is_archive {
                    items.push(Item::Command("cm_ExtractFiles"));
                }
                items.extend([
                    Item::Separator,
                    Item::Configure,
                    Item::Command("cm_FileProperties"),
                ]);
                this.show_items(path.display().to_string(), items, at, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// The system's own menu with our entries in it, where there is one
    /// (Windows, ADR-000153): for the selected files, or for the folder.
    fn shell_menu(
        &mut self,
        at: Option<MenuAt>,
        files: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use dc_platform::shell_menu::{self, Choice, Request, Subject};
        // Our own is shown for what the system has none for.
        let skip = std::mem::take(&mut self.no_shell_menu);
        if !shell_menu::AVAILABLE || skip {
            return false;
        }
        let panel = self.active_panel().read(cx);
        let Location::Local(dir) = panel.location().clone() else {
            return false;
        };
        let targets = panel.model().targets();
        let types = &Config::get(cx).settings.file_types;
        let mut items: Vec<Item> = Vec::new();
        let subject = match (files, targets.as_slice()) {
            (true, []) => return false,
            (true, [first, rest @ ..]) => {
                let is_dir = first.entry.is_dir_like();
                let shown = first.entry.name.to_string_lossy();
                items.extend([Item::Command("cm_View"), Item::Command("cm_Edit")]);
                // No sub-menus of ours in there.
                let git = panel.git_commands(cx);
                if !git.is_empty() {
                    items.push(Item::Separator);
                    items.extend(git.into_iter().map(Item::Command));
                }
                let actions = dc_config::file_types::menu_actions(types, &shown, is_dir);
                if !actions.is_empty() {
                    items.push(Item::Separator);
                    let own = actions.into_iter().cloned();
                    items.extend(own.map(|action| Item::Action(action, None)));
                }
                items.extend([Item::Separator, Item::Command("cm_PackFiles")]);
                if rest.is_empty() && !is_dir && crate::archives::is_archive(&first.entry.name) {
                    items.push(Item::Command("cm_ExtractFiles"));
                }
                items.extend([
                    Item::Separator,
                    Item::Command("cm_FileProperties"),
                    Item::Configure,
                ]);
                Subject::Files(
                    targets
                        .iter()
                        .map(|row| dir.join(&row.entry.name))
                        .collect(),
                )
            }
            (false, _) => {
                items.extend([
                    Item::Command("cm_Refresh"),
                    Item::Command("cm_MarkMarkAll"),
                    Item::Separator,
                    Item::Command("cm_PasteFromClipboard"),
                    Item::Command("cm_MakeDir"),
                    Item::Command("cm_EditNew"),
                    Item::Command("cm_RunTerm"),
                    Item::Separator,
                ]);
                Subject::Folder(dir)
            }
        };
        let own = items
            .iter()
            .map(|item| {
                let (label, keys) = Self::shown_as(item, cx);
                match item {
                    Item::Separator => None,
                    _ if keys.is_empty() => Some(label),
                    _ => Some(format!("{label}\t{keys}")),
                }
            })
            .collect();
        let place = at.unwrap_or_else(|| self.at_list(self.active)).point;
        let request = Request {
            subject,
            at: (f32::from(place.x), f32::from(place.y)),
            extended: window.modifiers().shift && at.is_some(),
            own,
            own_title: files.then(|| tr("Actions").to_owned()),
        };
        // Window's own `window_handle` is GPUI's.
        let handle = raw_window_handle::HasWindowHandle::window_handle(window).map(|h| h.as_raw());
        let Ok(handle) = handle else {
            return false;
        };
        let chosen = shell_menu::show(handle, request);
        cx.spawn_in(window, async move |this, cx| {
            let choice = chosen.await.unwrap_or(Choice::Done);
            this.update_in(cx, |this, window, cx| match choice {
                Choice::Done => {}
                Choice::Own(at) => {
                    if let Some(item) = items.get(at) {
                        this.do_item(item, window, cx);
                    }
                }
                Choice::Verb(verb) => {
                    let command = match verb.as_str() {
                        "rename" => "cm_RenameOnly",
                        "delete" => "cm_Delete",
                        "cut" => "cm_CutToClipboard",
                        "copy" => "cm_CopyToClipboard",
                        "paste" => "cm_PasteFromClipboard",
                        "newfolder" => "cm_MakeDir",
                        "copyaspath" => "cm_CopyFullNamesToClip",
                        _ => "cm_Open",
                    };
                    this.run_tool_command(command, &[], window, cx);
                }
                Choice::NoMenu(why) => {
                    tracing::debug!("no menu of the system: {why}");
                    this.no_shell_menu = true;
                    match files {
                        true => this.context_menu(at, window, cx),
                        false => this.folder_menu(at, window, cx),
                    }
                }
                Choice::Failed(err) => this.show_message(err, cx),
            })
            .ok();
        })
        .detach();
        true
    }

    /// A right click beside the files: what can be done in the folder.
    pub(crate) fn folder_menu(
        &mut self,
        at: Option<MenuAt>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shell_menu(at, false, window, cx) {
            return;
        }
        let location = self.active_panel().read(cx).location().clone();
        let mut items = match location.git() {
            Some(_) => Vec::new(),
            None => vec![Item::Command("cm_MakeDir")],
        };
        if location.local_dir().is_some() {
            items.extend([
                Item::Command("cm_EditNew"),
                Item::Separator,
                Item::Command("cm_PasteFromClipboard"),
                Item::Separator,
                Item::Command("cm_RunTerm"),
            ]);
        }
        let git = self.active_panel().read(cx).repository_commands(cx);
        if !git.is_empty() {
            items.push(Item::Separator);
            items.extend(git.into_iter().map(Item::Command));
            items.push(Item::Separator);
        }
        items.extend([
            Item::Command("cm_Refresh"),
            Item::Command("cm_MarkMarkAll"),
            Item::CopyPath(location.to_string()),
        ]);
        self.show_items(location.to_string(), items, at, window, cx);
    }

    fn show_items(
        &mut self,
        title: String,
        items: Vec<Item>,
        at: Option<MenuAt>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = items.iter().map(|item| Self::shown_as(item, cx)).collect();
        self.open_menu(
            title,
            rows,
            0,
            at,
            move |this, index, window, cx| this.do_item(&items[index], window, cx),
            window,
            cx,
        );
    }

    /// The text and the keys of a row.
    fn shown_as(item: &Item, cx: &gpui::App) -> (String, String) {
        match item {
            Item::Separator => ("-".to_owned(), String::new()),
            Item::Command(command) => (command_label(command), keys_of(command, cx)),
            Item::Open(..) => (tr("Open").to_owned(), "Enter".to_owned()),
            Item::OpenWith(app, _) => (trf!("Open with {}", app.name), String::new()),
            Item::CopyPath(_) => (tr("Copy path").to_owned(), String::new()),
            Item::Action(action, _) => (action.name.replace('&', ""), String::new()),
            Item::Git(_) => ("Git".to_owned(), "▸".to_owned()),
            Item::Configure => (tr("Actions for this file type…").to_owned(), String::new()),
        }
    }

    fn do_item(&mut self, item: &Item, window: &mut Window, cx: &mut Context<Self>) {
        let this = self;
        match item {
            Item::Separator => {}
            Item::Command(command) => this.run_tool_command(command, &[], window, cx),
            Item::Open(path, true) => {
                let location = Location::Local(path.clone());
                this.update_active(cx, |panel, cx| panel.navigate(location, None, cx));
            }
            Item::Open(path, false) => this.open_by_type(path.clone(), window, cx),
            Item::Action(action, file) => this.run_file_action(action, file.clone(), window, cx),
            Item::Git(commands) => {
                let items = commands.iter().copied().map(Item::Command).collect();
                this.show_items("Git".to_owned(), items, None, window, cx);
            }
            Item::Configure => this.open_file_types(window, cx),
            Item::OpenWith(app, path) => {
                let (app, file) = (app.clone(), path.clone());
                this.start_program(
                    path.display().to_string(),
                    move || dc_platform::apps::launch_with(&app, &[file]),
                    cx,
                );
            }
            Item::CopyPath(path) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(path.clone()));
            }
        }
    }

    /// A right click on a tab, which becomes the active one (upstream
    /// `pmTabMenu`).
    pub(crate) fn tab_menu(
        &mut self,
        side: SideId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_tab(side, index, window, cx);
        let items = vec![
            Item::Command("cm_NewTab"),
            Item::Command("cm_RenameTab"),
            Item::Command("cm_ToggleLockTab"),
            Item::Separator,
            Item::Command("cm_MoveTabLeft"),
            Item::Command("cm_MoveTabRight"),
            Item::Separator,
            Item::Command("cm_CloseTab"),
            Item::Command("cm_CloseAllTabs"),
            Item::Command("cm_CloseDuplicateTabs"),
        ];
        let at = MenuAt::below(window.mouse_position());
        self.show_items(tr("Tabs").to_owned(), items, Some(at), window, cx);
    }
}

/// What a command is called in these menus.
fn command_label(command: &str) -> String {
    match command {
        // Upstream's captions of these are for a menu of other commands.
        "cm_PasteFromClipboard" => tr("Paste").to_owned(),
        "cm_CopyToClipboard" => tr("Copy to the clipboard").to_owned(),
        "cm_CutToClipboard" => tr("Cut").to_owned(),
        "cm_Copy" => tr("Copy…").to_owned(),
        "cm_Rename" => tr("Move…").to_owned(),
        "cm_RenameOnly" => tr("Rename").to_owned(),
        "cm_Delete" => tr("Delete").to_owned(),
        "cm_EditNew" => tr("New file").to_owned(),
        "cm_View" => tr("View").to_owned(),
        "cm_Edit" => tr("Edit").to_owned(),
        "cm_Open" => tr("Open").to_owned(),
        "cm_ToggleLockTab" => tr("Lock or unlock").to_owned(),
        _ => crate::toolbar::command_caption(command)
            .map_or_else(|| command.to_owned(), |c| crate::dialog::mnemonic(c).0),
    }
}
