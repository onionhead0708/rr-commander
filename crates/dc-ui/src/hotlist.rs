// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The directory hotlist: the Ctrl+D popup (`cm_DirHotList`, upstream
//! `TDirectoryHotlist.PopulateMenuWithHotDir` and
//! `TfrmMain.HotDirActualSwitchToDir`, `doublecmd/src/uhotdir.pas`,
//! `doublecmd/src/fmain.pas`) and the editor window (`cm_ConfigDirHotList`,
//! `cm_WorkWithDirectoryHotlist`, upstream's options page
//! `doublecmd/src/frames/foptionsdirectoryhotlist.pas`).

use std::path::PathBuf;

use dc_config::{
    FilenameStyle, HotDir, HotSort, Hotlist, HotlistItem, SpecialKind, WhereToAdd,
    hotlist::{ItemPath, caption_with_path, expand_path},
};
use gpui::{
    App, AppContext as _, ClickEvent, Context, Entity, FocusHandle, KeyDownEvent, Render,
    SharedString, Subscription, UniformListScrollHandle, WeakEntity, Window, div, prelude::*, px,
    size, uniform_list,
};
use gpui_component::{
    ActiveTheme as _, IndexPath, Root, TitleBar,
    button::Button,
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
    menu::DropdownMenu as _,
    select::{Select, SelectEvent, SelectState},
};

use crate::{
    buttons::{ButtonIcon, ButtonRow, icon_button},
    config::Config,
    dialog::button,
    hotlist_tools::FileOp,
    i18n::{tr, trf},
    location::Location,
    model::{Sort, SortColumn},
    workspace::{SideId, Workspace},
};

/// What a row of the hotlist popup does.
#[derive(Clone)]
enum MenuAction {
    /// A directory or command entry.
    Item(ItemPath),
    /// Opens a sub-menu.
    Submenu(ItemPath),
    /// "Add selected dir(s)".
    AddSelected(Vec<PathBuf>),
    /// "Add current dir".
    AddCurrent(PathBuf),
    /// "Configuration of Directory Hotlist".
    Configure,
    /// "Special Dirs": its groups.
    SpecialDirs,
    /// One group of special dirs.
    SpecialGroup(SpecialKind),
    /// Go to a special dir: its variable, then its value.
    GoSpecial(String),
    /// A separator (never chosen).
    None,
}

/// A popup row: caption and key hint, and what it does.
type PopupRow = ((String, String), MenuAction);

/// Upstream's group captions in the popup (`rsMsgSpecialDirGoto*`).
fn special_group_title(kind: SpecialKind) -> &'static str {
    match kind {
        SpecialKind::Commander => tr("Go to Double Commander special path..."),
        SpecialKind::Environment => tr("Go to environment variable..."),
    }
}

/// Upstream `GetCaption`: a caption without a mnemonic gets one on its
/// first letter.
fn caption(text: &str) -> String {
    if text.replace("&&", "").contains('&') {
        text.to_owned()
    } else {
        format!("&{text}")
    }
}

/// `&` in a path shown in a caption stays literal.
fn literal(text: &str) -> String {
    text.replace('&', "&&")
}

/// Whether a menu shows anything: upstream drops sub-menus that end up
/// empty.
fn has_visible(items: &[HotlistItem]) -> bool {
    items.iter().any(|item| match item {
        HotlistItem::Dir(_) | HotlistItem::Command { .. } => true,
        HotlistItem::Menu { items, .. } => has_visible(items),
        HotlistItem::Separator => false,
    })
}

/// The rows of one menu level with upstream's separator rules: none
/// first, none twice, none last.
fn menu_rows(
    list: &Hotlist,
    menu: &[usize],
    show_path: bool,
) -> Vec<((String, String), MenuAction)> {
    let items: &[HotlistItem] = if menu.is_empty() {
        &list.items
    } else {
        match list.get(menu) {
            Some(HotlistItem::Menu { items, .. }) => items,
            _ => return Vec::new(),
        }
    };
    let mut rows: Vec<((String, String), MenuAction)> = Vec::new();
    let separator = || (("-".to_owned(), String::new()), MenuAction::None);
    for (index, item) in items.iter().enumerate() {
        let mut path = menu.to_vec();
        path.push(index);
        match item {
            HotlistItem::Dir(dir) => {
                let text = if show_path {
                    caption_with_path(&dir.name, &literal(&dir.path))
                } else {
                    dir.name.clone()
                };
                rows.push(((caption(&text), String::new()), MenuAction::Item(path)));
            }
            HotlistItem::Command { name, .. } => {
                rows.push(((caption(name), String::new()), MenuAction::Item(path)));
            }
            HotlistItem::Menu { name, items } if has_visible(items) => {
                rows.push(((caption(name), "▸".to_owned()), MenuAction::Submenu(path)));
            }
            HotlistItem::Menu { .. } => {}
            HotlistItem::Separator => {
                if rows
                    .last()
                    .is_some_and(|(_, a)| !matches!(a, MenuAction::None))
                {
                    rows.push(separator());
                }
            }
        }
    }
    if rows
        .last()
        .is_some_and(|(_, a)| matches!(a, MenuAction::None))
    {
        rows.pop();
    }
    rows
}

fn to_sort(sort: HotSort) -> Option<Sort> {
    let (column, descending) = match sort {
        HotSort::Keep => return None,
        HotSort::NameAscending => (SortColumn::Name, false),
        HotSort::NameDescending => (SortColumn::Name, true),
        HotSort::ExtAscending => (SortColumn::Ext, false),
        HotSort::ExtDescending => (SortColumn::Ext, true),
        HotSort::SizeDescending => (SortColumn::Size, true),
        HotSort::SizeAscending => (SortColumn::Size, false),
        HotSort::DateDescending => (SortColumn::Modified, true),
        HotSort::DateAscending => (SortColumn::Modified, false),
    };
    Some(Sort {
        column,
        descending,
        ..Sort::default()
    })
}

/// What the editor is opened for (upstream `SubmitToAddOrConfigToHotDirDlg`
/// actions).
pub(crate) enum EditorRequest {
    /// `config` / `show`: select the entry closest to this directory, or
    /// the first.
    Show(Option<PathBuf>),
    /// `add`, `addsel`: add these directories (with the other panel's as
    /// target when given).
    Add(Vec<PathBuf>, Option<PathBuf>),
    /// Shift+click in the popup: edit this entry.
    Edit(ItemPath),
}

impl Workspace {
    /// The directories of the selection, or the cursor's directory
    /// (upstream `CloneSelectedOrActiveDirectories`); local only.
    fn selected_dirs(&self, cx: &App) -> Vec<PathBuf> {
        let panel = self.active_panel().read(cx);
        let Location::Local(dir) = panel.location() else {
            return Vec::new();
        };
        panel
            .model()
            .targets()
            .into_iter()
            .filter(|row| row.entry.is_dir_like())
            .map(|row| dir.join(&row.entry.name))
            .collect()
    }

    /// `cm_DirHotList` (Ctrl+D): the hotlist as a popup at `at`, or over the
    /// active file list, then the add and configure entries.
    pub(crate) fn hotlist_menu(
        &mut self,
        at: Option<crate::dialog::MenuAt>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_hotlist_level(Vec::new(), at, window, cx);
    }

    /// A level below the first goes beside its row, not to `at`.
    fn open_hotlist_level(
        &mut self,
        menu: ItemPath,
        at: Option<crate::dialog::MenuAt>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let config = Config::get(cx);
        let list = &config.settings.hotlist;
        let mut rows = menu_rows(list, &menu, list.show_path);
        let title = if menu.is_empty() {
            tr("Directory hotlist").to_owned()
        } else {
            match list.get(&menu) {
                Some(HotlistItem::Menu { name, .. }) => name.clone(),
                _ => String::new(),
            }
        };
        if menu.is_empty() {
            let current = self.active_panel().read(cx).location().to_string();
            let selected = self.selected_dirs(cx);
            let (current_in, selected_in) = config.with_path_vars(|vars| {
                (
                    list.contains_dir(std::path::Path::new(&current), vars),
                    selected.len() == 1 && list.contains_dir(&selected[0], vars),
                )
            });
            if !rows.is_empty() {
                rows.push((("-".into(), String::new()), MenuAction::None));
            }
            // Upstream `PopulateMenuWithSpecialDir(mp_CHANGEDIR)`.
            rows.push((
                (caption(tr("Special Dirs")), "▸".into()),
                MenuAction::SpecialDirs,
            ));
            rows.push((("-".into(), String::new()), MenuAction::None));
            match selected.as_slice() {
                [] => {}
                [one] => {
                    let verb = if selected_in { tr("Re-Add") } else { tr("Add") };
                    rows.push((
                        (
                            caption(&format!(
                                "{verb} selected dir: {}",
                                literal(&one.display().to_string())
                            )),
                            String::new(),
                        ),
                        MenuAction::AddSelected(selected.clone()),
                    ));
                }
                many => rows.push((
                    (
                        caption(&trf!("Add {} selected dirs", many.len())),
                        String::new(),
                    ),
                    MenuAction::AddSelected(selected.clone()),
                )),
            }
            let verb = if current_in { tr("Re-Add") } else { tr("Add") };
            rows.push((
                (
                    caption(&format!("{verb} current dir: {}", literal(&current))),
                    String::new(),
                ),
                MenuAction::AddCurrent(PathBuf::from(current)),
            ));
            rows.push((
                (
                    caption(tr("Configuration of Directory Hotlist")),
                    "Ctrl+Shift+D".into(),
                ),
                MenuAction::Configure,
            ));
        }
        let (labels, actions): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
        let at = at.unwrap_or_else(|| self.hotlist_at());
        self.open_menu_with(
            title,
            labels,
            0,
            Some(at),
            true,
            Box::new(move |this, index, window, cx| {
                let Some(action) = actions.get(index).cloned() else {
                    return;
                };
                this.hotlist_chosen(action, window, cx);
            }),
            window,
            cx,
        );
    }

    /// The "Special Dirs" sub-menu: a group per kind that has entries, or
    /// the entries of one group.
    fn open_special_dirs(
        &mut self,
        group: Option<SpecialKind>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let config = Config::get(cx);
        let show_path = config.settings.hotlist.show_path;
        let dirs: Vec<_> = config
            .special_dirs()
            .into_iter()
            .filter(|d| d.in_menus())
            .collect();
        let (title, rows): (String, Vec<PopupRow>) = match group {
            None => (
                tr("Special Dirs").into(),
                [SpecialKind::Commander, SpecialKind::Environment]
                    .into_iter()
                    .filter(|kind| dirs.iter().any(|d| d.kind == *kind))
                    .map(|kind| {
                        (
                            (caption(special_group_title(kind)), "▸".into()),
                            MenuAction::SpecialGroup(kind),
                        )
                    })
                    .collect(),
            ),
            Some(kind) => (
                special_group_title(kind).trim_end_matches('.').to_owned(),
                dirs.into_iter()
                    .filter(|d| d.kind == kind)
                    .map(|d| {
                        let text = if show_path {
                            caption_with_path(&literal(&d.name), &literal(&d.path))
                        } else {
                            literal(&d.name)
                        };
                        ((text, String::new()), MenuAction::GoSpecial(d.name))
                    })
                    .collect(),
            ),
        };
        let (labels, actions): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
        let at = self.hotlist_at();
        self.open_menu_with(
            title,
            labels,
            0,
            Some(at),
            group.is_none(),
            Box::new(move |this, index, window, cx| {
                if let Some(action) = actions.get(index).cloned() {
                    this.hotlist_chosen(action, window, cx);
                }
            }),
            window,
            cx,
        );
    }

    fn hotlist_at(&self) -> crate::dialog::MenuAt {
        self.at_list(self.active)
    }

    fn hotlist_chosen(&mut self, action: MenuAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            MenuAction::None => {}
            MenuAction::Submenu(path) => self.open_hotlist_level(path, None, window, cx),
            MenuAction::Item(path) => {
                let modifiers = window.modifiers();
                if modifiers.shift {
                    self.open_hotlist_editor(EditorRequest::Edit(path), window, cx);
                } else {
                    self.go_to_hot_entry(&path, !modifiers.control, window, cx);
                }
            }
            MenuAction::AddSelected(dirs) => {
                self.open_hotlist_editor(EditorRequest::Add(dirs, None), window, cx)
            }
            MenuAction::AddCurrent(dir) => {
                let target = Config::get(cx)
                    .settings
                    .hotlist
                    .add_target
                    .then(|| PathBuf::from(self.other_panel().read(cx).location().to_string()));
                self.open_hotlist_editor(EditorRequest::Add(vec![dir], target), window, cx)
            }
            MenuAction::Configure => {
                let near = PathBuf::from(self.active_panel().read(cx).location().to_string());
                self.open_hotlist_editor(EditorRequest::Show(Some(near)), window, cx)
            }
            MenuAction::SpecialDirs => self.open_special_dirs(None, window, cx),
            MenuAction::SpecialGroup(kind) => self.open_special_dirs(Some(kind), window, cx),
            MenuAction::GoSpecial(var) => {
                // Upstream changes to the variable's value through the
                // normal path expansion (`HotDirActualSwitchToDir`).
                let path = Config::get(cx).with_path_vars(|vars| expand_path(&var, vars));
                let active = self.active;
                self.go_hot(active, &path, HotSort::Keep, cx);
            }
        }
    }

    /// Upstream `HotDirActualSwitchToDir`: the active panel goes to the
    /// entry's path, the other to its target unless Ctrl is held; each
    /// gets the entry's sort first. A command entry runs the command.
    fn go_to_hot_entry(
        &mut self,
        path: &[usize],
        with_target: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let config = Config::get(cx);
        match config.settings.hotlist.get(path).cloned() {
            Some(HotlistItem::Dir(dir)) => {
                let (source, target) = config.with_path_vars(|vars| {
                    (expand_path(&dir.path, vars), expand_path(&dir.target, vars))
                });
                let active = self.active;
                self.go_hot(active, &source, dir.path_sort, cx);
                if with_target && !dir.target.is_empty() {
                    self.go_hot(active.other(), &target, dir.target_sort, cx);
                }
            }
            Some(HotlistItem::Command { command, .. }) => {
                let mut words = command.split(' ').filter(|w| !w.is_empty());
                let Some(name) = words.next() else {
                    return;
                };
                let params: Vec<String> = words.map(str::to_owned).collect();
                let data = serde_json::json!({ "params": params });
                match cx.build_action(&format!("dc::{name}"), Some(data)) {
                    Ok(action) => window.dispatch_action(action, cx),
                    Err(_) => self.show_message(format!("{name}: unknown command"), cx),
                }
            }
            _ => {}
        }
    }

    fn go_hot(&mut self, side: SideId, path: &str, sort: HotSort, cx: &mut Context<Self>) {
        let panel = self.side_panel(side).clone();
        self.go_to_text(panel, path.to_owned(), to_sort(sort), cx);
    }

    /// `cm_WorkWithDirectoryHotlist` / `cm_ConfigDirHotList`: upstream's
    /// `action=` parameter (`add`, `addsrconly`, `addboth`, `addsel`,
    /// `config`, `show`) and `source=` / `target=` paths.
    pub(crate) fn work_with_hotlist(
        &mut self,
        params: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let param_path = |key| {
            crate::actions::param(params, key)
                .map(|v| v.trim_matches('"').to_owned())
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let source = param_path("source")
            .unwrap_or_else(|| PathBuf::from(self.active_panel().read(cx).location().to_string()));
        let target = param_path("target")
            .unwrap_or_else(|| PathBuf::from(self.other_panel().read(cx).location().to_string()));
        let add_target = Config::get(cx).settings.hotlist.add_target;
        let request = match crate::actions::param(params, "action") {
            Some("add") => EditorRequest::Add(vec![source], add_target.then_some(target)),
            Some("addsrconly") => EditorRequest::Add(vec![source], None),
            Some("addboth") => EditorRequest::Add(vec![source], Some(target)),
            Some("addsel") => EditorRequest::Add(self.selected_dirs(cx), None),
            Some("config") => EditorRequest::Show(Some(source)),
            _ => EditorRequest::Show(None),
        };
        self.open_hotlist_editor(request, window, cx);
    }

    /// Opens the editor (or brings the open one forward) for `request`.
    pub(crate) fn open_hotlist_editor(
        &mut self,
        request: EditorRequest,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((handle, editor)) = &self.hotlist_editor
            && let Some(editor) = editor.upgrade()
        {
            let handle = *handle;
            handle
                .update(cx, |_, window, cx| {
                    editor.update(cx, |editor, cx| editor.submit(request, window, cx));
                    window.activate_window();
                })
                .ok();
            return;
        }
        let workspace = cx.entity().downgrade();
        let list = Config::get(cx).settings.hotlist.clone();
        let bounds = gpui::Bounds::centered(None, size(px(900.0), px(680.0)), cx);
        let mut editor = None;
        let opened = cx.open_window(
            crate::chrome::window_options(bounds, size(px(640.0), px(460.0))),
            |window, cx| {
                window.set_window_title("Directory Hotlist — RR Commander");
                let view = cx.new(|cx| HotlistEditor::new(workspace, list, window, cx));
                view.update(cx, |editor, cx| editor.submit(request, window, cx));
                editor = Some(view.downgrade());
                cx.new(|cx| Root::new(view, window, cx))
            },
        );
        match (opened, editor) {
            (Ok(handle), Some(editor)) => self.hotlist_editor = Some((handle.into(), editor)),
            (Err(err), _) => tracing::error!("cannot open the Directory Hotlist window: {err:#}"),
            _ => {}
        }
    }
}

const SORTS: [&str; 9] = [
    "Keep the sort",
    "Name, a-z",
    "Name, z-a",
    "Extension, a-z",
    "Extension, z-a",
    "Size, largest first",
    "Size, smallest first",
    "Date, newest first",
    "Date, oldest first",
];

const PLACES: [&str; 3] = ["At the beginning", "At the end", "Next to the closest path"];

/// Upstream `cbDirectoryHotlistFilenameStyle` captions.
const STYLES: [&str; 3] = [
    "Absolute path",
    "Relative to %COMMANDER_PATH%",
    "Relative to:",
];

fn sort_index(sort: HotSort) -> usize {
    match sort {
        HotSort::Keep => 0,
        HotSort::NameAscending => 1,
        HotSort::NameDescending => 2,
        HotSort::ExtAscending => 3,
        HotSort::ExtDescending => 4,
        HotSort::SizeDescending => 5,
        HotSort::SizeAscending => 6,
        HotSort::DateDescending => 7,
        HotSort::DateAscending => 8,
    }
}

type Choice = Entity<SelectState<Vec<SharedString>>>;

/// The hotlist editor window: a working copy, saved with Save.
pub struct HotlistEditor {
    pub(crate) focus: FocusHandle,
    workspace: WeakEntity<Workspace>,
    pub(crate) list: Hotlist,
    /// The selected entry, if any.
    pub(crate) selected: Option<ItemPath>,
    name: Entity<InputState>,
    pub(crate) path: Entity<InputState>,
    pub(crate) target: Entity<InputState>,
    path_sort: Choice,
    target_sort: Choice,
    place: Choice,
    /// How added paths are written.
    style: Choice,
    /// The base of "relative to".
    relative_to: Entity<InputState>,
    /// The file operation waiting for a typed path (no file chooser).
    pub(crate) file_op: Option<FileOp>,
    pub(crate) file_path: Entity<InputState>,
    /// Set while the fields are filled from the selection, so their change
    /// events do not write back.
    loading: bool,
    pub(crate) changed: bool,
    /// An error, shown in red.
    pub(crate) status: Option<String>,
    /// A result, e.g. of an import.
    pub(crate) info: Option<String>,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl HotlistEditor {
    fn new(
        workspace: WeakEntity<Workspace>,
        list: Hotlist,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = Vec::new();
        let mut input = |cx: &mut Context<Self>| {
            let state = cx.new(|cx| InputState::new(window, cx));
            subscriptions.push(cx.subscribe_in(
                &state,
                window,
                |this: &mut Self, _, event: &InputEvent, _, cx| {
                    if let InputEvent::Change = event {
                        this.store_fields(cx);
                    }
                },
            ));
            state
        };
        let name = input(cx);
        let path = input(cx);
        let target = input(cx);
        let relative_to = input(cx);
        relative_to.update(cx, |i, cx| {
            i.set_value(list.relative_to.clone(), window, cx)
        });
        let file_path = cx.new(|cx| InputState::new(window, cx));
        subscriptions.push(cx.subscribe_in(
            &file_path,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.submit_file_path(window, cx);
                }
            },
        ));
        let mut choice = |items: &[&'static str], selected: usize, cx: &mut Context<Self>| {
            let items: Vec<SharedString> =
                items.iter().map(|s| SharedString::from(tr(s))).collect();
            let state =
                cx.new(|cx| SelectState::new(items, Some(IndexPath::new(selected)), window, cx));
            subscriptions.push(cx.subscribe(
                &state,
                |this: &mut Self, _, _: &SelectEvent<Vec<SharedString>>, cx| this.store_fields(cx),
            ));
            state
        };
        let path_sort = choice(&SORTS, 0, cx);
        let target_sort = choice(&SORTS, 0, cx);
        let place_index = match list.where_to_add {
            WhereToAdd::First => 0,
            WhereToAdd::Last => 1,
            WhereToAdd::Smart => 2,
        };
        let place = choice(&PLACES, place_index, cx);
        let style_index = match list.filename_style {
            FilenameStyle::Absolute => 0,
            FilenameStyle::RelativeToCommander => 1,
            FilenameStyle::RelativeTo => 2,
        };
        let style = choice(&STYLES, style_index, cx);
        Self {
            focus: cx.focus_handle(),
            workspace,
            list,
            selected: None,
            name,
            path,
            target,
            path_sort,
            target_sort,
            place,
            style,
            relative_to,
            file_op: None,
            file_path,
            loading: false,
            changed: false,
            status: None,
            info: None,
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    /// Handles a request from the main window.
    pub(crate) fn submit(
        &mut self,
        request: EditorRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let select = match request {
            EditorRequest::Show(near) => near
                .and_then(|dir| self.closest(&dir, cx))
                .or_else(|| (!self.list.items.is_empty()).then(|| vec![0])),
            EditorRequest::Edit(path) => Some(path),
            EditorRequest::Add(dirs, target) => {
                let mut last = None;
                let config = Config::get(cx);
                config.with_path_vars(|vars| {
                    for dir in &dirs {
                        last = Some(self.list.add_dir(dir, target.as_deref(), vars));
                    }
                });
                if last.is_some() {
                    self.changed = true;
                }
                last
            }
        };
        self.select(select, window, cx);
        self.name.update(cx, |input, cx| input.focus(window, cx));
    }

    /// The entry with the same directory (upstream's `config` action).
    fn closest(&self, dir: &std::path::Path, cx: &App) -> Option<ItemPath> {
        let wanted = dir.display().to_string();
        Config::get(cx).with_path_vars(|vars| {
            self.list
                .flatten()
                .into_iter()
                .find_map(|(path, item)| match item {
                    HotlistItem::Dir(d)
                        if expand_path(&d.path, vars).trim_end_matches('/')
                            == wanted.trim_end_matches('/') =>
                    {
                        Some(path)
                    }
                    _ => None,
                })
        })
    }

    fn rows(&self) -> Vec<(ItemPath, String, String)> {
        self.list
            .flatten()
            .into_iter()
            .map(|(path, item)| {
                let (label, detail) = match item {
                    HotlistItem::Dir(d) => (d.name.clone(), d.path.clone()),
                    HotlistItem::Command { name, command } => (name.clone(), command.clone()),
                    HotlistItem::Separator => ("────────".to_owned(), String::new()),
                    HotlistItem::Menu { name, .. } => (format!("▾ {name}"), String::new()),
                };
                (path, label, detail)
            })
            .collect()
    }

    pub(crate) fn select(
        &mut self,
        path: Option<ItemPath>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected = path.filter(|p| self.list.get(p).is_some());
        self.loading = true;
        let (name, value, target, path_sort, target_sort) =
            match self.selected.as_ref().and_then(|p| self.list.get(p)) {
                Some(HotlistItem::Dir(d)) => (
                    d.name.clone(),
                    d.path.clone(),
                    d.target.clone(),
                    sort_index(d.path_sort),
                    sort_index(d.target_sort),
                ),
                Some(HotlistItem::Command { name, command }) => {
                    (name.clone(), command.clone(), String::new(), 0, 0)
                }
                Some(HotlistItem::Menu { name, .. }) => {
                    (name.clone(), String::new(), String::new(), 0, 0)
                }
                _ => Default::default(),
            };
        self.name.update(cx, |i, cx| i.set_value(name, window, cx));
        self.path.update(cx, |i, cx| i.set_value(value, window, cx));
        self.target
            .update(cx, |i, cx| i.set_value(target, window, cx));
        self.path_sort.update(cx, |s, cx| {
            s.set_selected_index(Some(IndexPath::new(path_sort)), window, cx)
        });
        self.target_sort.update(cx, |s, cx| {
            s.set_selected_index(Some(IndexPath::new(target_sort)), window, cx)
        });
        self.loading = false;
        if let Some(index) = self
            .selected
            .as_ref()
            .and_then(|p| self.rows().iter().position(|(q, _, _)| q == p))
        {
            self.scroll
                .scroll_to_item(index, gpui::ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// Writes the fields back into the selected entry.
    pub(crate) fn store_fields(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let style = match self.style.read(cx).selected_index(cx).map(|i| i.row) {
            Some(1) => FilenameStyle::RelativeToCommander,
            Some(2) => FilenameStyle::RelativeTo,
            _ => FilenameStyle::Absolute,
        };
        let relative_to = self.relative_to.read(cx).value().to_string();
        if style != self.list.filename_style || relative_to != self.list.relative_to {
            self.list.filename_style = style;
            self.list.relative_to = relative_to;
            self.changed = true;
        }
        let place = match self.place.read(cx).selected_index(cx).map(|i| i.row) {
            Some(0) => WhereToAdd::First,
            Some(1) => WhereToAdd::Last,
            _ => WhereToAdd::Smart,
        };
        if place != self.list.where_to_add {
            self.list.where_to_add = place;
            self.changed = true;
        }
        let name = self.name.read(cx).value().to_string();
        let value = self.path.read(cx).value().to_string();
        let target = self.target.read(cx).value().to_string();
        let sort = |choice: &Choice, cx: &App| {
            HotSort::from_upstream(
                choice
                    .read(cx)
                    .selected_index(cx)
                    .map_or(0, |i| i.row as u32),
            )
        };
        let (path_sort, target_sort) = (sort(&self.path_sort, cx), sort(&self.target_sort, cx));
        let Some(item) = self.selected.as_ref().and_then(|p| self.list.get_mut(p)) else {
            return;
        };
        let new = match item {
            HotlistItem::Dir(_) => HotlistItem::Dir(HotDir {
                name,
                path: value,
                target,
                path_sort,
                target_sort,
            }),
            HotlistItem::Command { .. } => HotlistItem::Command {
                name,
                command: value,
            },
            HotlistItem::Menu { items, .. } => HotlistItem::Menu {
                name,
                items: std::mem::take(items),
            },
            HotlistItem::Separator => return,
        };
        if *item != new {
            *item = new;
            self.changed = true;
            cx.notify();
        }
    }

    /// Where a new entry goes: after the selected one, else at the end.
    fn insert_point(&self) -> ItemPath {
        match &self.selected {
            Some(path) => {
                let mut after = path.clone();
                *after.last_mut().expect("non-empty") += 1;
                after
            }
            None => vec![self.list.items.len()],
        }
    }

    fn insert(&mut self, item: HotlistItem, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.insert_point();
        let is_menu = matches!(item, HotlistItem::Menu { .. });
        self.list.insert(&at, item);
        self.changed = true;
        if is_menu {
            // Upstream starts a new sub-menu with one entry in it.
            let mut inside = at.clone();
            inside.push(0);
            self.list.insert(
                &inside,
                HotlistItem::Dir(HotDir {
                    name: "Hotdir name".into(),
                    path: "Hotdir path".into(),
                    ..HotDir::default()
                }),
            );
        }
        self.select(Some(at), window, cx);
        self.name.update(cx, |input, cx| input.focus(window, cx));
    }

    pub(crate) fn panel_dir(&self, other: bool, cx: &App) -> Option<PathBuf> {
        let workspace = self.workspace.upgrade()?;
        let workspace = workspace.read(cx);
        let panel = if other {
            workspace.other_panel()
        } else {
            workspace.active_panel()
        };
        Some(panel.read(cx).location().outermost().to_string().into())
    }

    fn add_panel_dir(&mut self, both: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.panel_dir(false, cx) else {
            return;
        };
        let target = if both { self.panel_dir(true, cx) } else { None };
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dir.display().to_string());
        self.insert(
            HotlistItem::Dir(HotDir {
                name,
                path: dir.display().to_string(),
                target: target.map(|t| t.display().to_string()).unwrap_or_default(),
                ..HotDir::default()
            }),
            window,
            cx,
        );
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        if self.list.remove(&path).is_none() {
            return;
        }
        self.changed = true;
        // The next entry, else the previous one, else the parent menu.
        let next = if self.list.get(&path).is_some() {
            Some(path)
        } else if path.last().is_some_and(|&i| i > 0) {
            let mut prev = path.clone();
            *prev.last_mut().expect("non-empty") -= 1;
            Some(prev)
        } else {
            Some(path[..path.len() - 1].to_vec()).filter(|p| !p.is_empty())
        };
        self.select(next, window, cx);
    }

    fn move_selected(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        if let Some(new) = self.list.move_item(&path, up) {
            self.changed = true;
            self.select(Some(new), window, cx);
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.store_fields(cx);
        let list = self.list.clone();
        let result = cx.update_global::<Config, _>(|config, _| {
            config.settings.hotlist = list;
            config.save()
        });
        match result {
            Ok(()) => window.remove_window(),
            Err(err) => {
                self.status = Some(trf!("Not saved: {err}", err));
                cx.notify();
            }
        }
    }

    fn toggle_option(&mut self, which: fn(&mut Hotlist) -> &mut bool, cx: &mut Context<Self>) {
        let flag = which(&mut self.list);
        *flag = !*flag;
        self.changed = true;
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let rows = self.rows();
        let current = self
            .selected
            .as_ref()
            .and_then(|p| rows.iter().position(|(q, _, _)| q == p));
        let go = |index: usize| rows.get(index).map(|(p, _, _)| p.clone());
        match (ks.key.as_str(), ks.modifiers.control, ks.modifiers.alt) {
            ("escape", _, _) if self.file_op.is_some() => self.cancel_file_path(window, cx),
            ("escape", _, _) => window.remove_window(),
            ("s", true, _) => self.save(window, cx),
            ("up", false, true) => self.move_selected(true, window, cx),
            ("down", false, true) => self.move_selected(false, window, cx),
            ("up", false, false) => {
                let index = current.map_or(0, |i| i.saturating_sub(1));
                self.select(go(index), window, cx);
            }
            ("down", false, false) => {
                let index = current.map_or(0, |i| (i + 1).min(rows.len().saturating_sub(1)));
                self.select(go(index), window, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Render for HotlistEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let rows = self.rows();
        let selected = self.selected.clone();
        let kind = selected.as_ref().and_then(|p| self.list.get(p)).cloned();
        let label = |text: &'static str| {
            div()
                .w(px(90.0))
                .flex_none()
                .text_color(theme.muted_foreground)
                .child(text)
        };
        let row = || div().flex().flex_row().items_center().gap_2();
        let field = |input: &Entity<InputState>| div().flex_1().child(Input::new(input));
        let count = rows.len();
        let list = uniform_list(
            "hotlist",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                let theme = cx.theme();
                let rows = this.rows();
                range
                    .filter_map(|index| {
                        let (path, label, detail) = rows.get(index)?.clone();
                        let current = this.selected.as_ref() == Some(&path);
                        let depth = path.len() - 1;
                        Some(
                            div()
                                .id(index)
                                .h(px(22.0))
                                .w_full()
                                .pl(px(8.0 + 18.0 * depth as f32))
                                .pr_2()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_3()
                                .cursor_pointer()
                                .when(current, |r| {
                                    r.bg(theme.list_active)
                                        .border_1()
                                        .border_color(theme.list_active_border)
                                })
                                .when(!current, |r| r.hover(|r| r.bg(theme.list_hover)))
                                .child(
                                    div()
                                        .w(px(220.0))
                                        .flex_none()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(label),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_color(theme.muted_foreground)
                                        .child(detail),
                                )
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.select(Some(path.clone()), window, cx);
                                    window.focus(&this.focus, cx);
                                })),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1();

        let is_dir = matches!(kind, Some(HotlistItem::Dir(_)));
        let is_command = matches!(kind, Some(HotlistItem::Command { .. }));
        let has_name = is_dir || is_command || matches!(kind, Some(HotlistItem::Menu { .. }));
        let mut fields = div().flex().flex_col().gap_2();
        if has_name {
            fields = fields.child(row().child(label("Name")).child(field(&self.name)));
        }
        let editor = cx.entity().downgrade();
        let helper = |id: &'static str, target: bool| {
            let editor = editor.clone();
            Button::new(id)
                .label("…")
                .compact()
                .outline()
                .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, window, cx| {
                    crate::hotlist_tools::path_helper_menu(menu, editor.clone(), target, window, cx)
                })
        };
        if is_command {
            fields = fields.child(row().child(label("Command")).child(field(&self.path)));
        }
        if is_dir {
            fields = fields.child(
                row()
                    .child(label("Path"))
                    .child(field(&self.path))
                    .child(helper("path-helper", false)),
            );
        }
        if is_dir {
            fields = fields
                .child(
                    row()
                        .child(label(""))
                        .child(div().w(px(220.0)).child(Select::new(&self.path_sort))),
                )
                .child(
                    row()
                        .child(label("Target"))
                        .child(field(&self.target))
                        .child(helper("target-helper", true)),
                )
                .child(
                    row()
                        .child(label(""))
                        .child(div().w(px(220.0)).child(Select::new(&self.target_sort))),
                );
        }
        let hint = match &kind {
            Some(HotlistItem::Dir(_)) => {
                "Paths may use ~, $VAR, %COMMANDER_PATH%, %DC_CONFIG_PATH%. The target opens in the other panel (Ctrl+click in the menu skips it)."
            }
            Some(HotlistItem::Command { .. }) => "A command and its parameters, e.g. cm_Search",
            Some(HotlistItem::Separator) => "Separator",
            Some(HotlistItem::Menu { .. }) => "Sub-menu: its entries are indented below it",
            None => "Empty hotlist: add a directory",
        };
        fields = fields.child(div().text_color(theme.muted_foreground).child(hint));

        let tool =
            |id: &'static str, text: &'static str| button(&theme, id.into(), text.into(), false);
        let tools =
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap_2()
                .child(tool("add-current", "Add current dir").on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| this.add_panel_dir(false, window, cx),
                )))
                .child(
                    tool("add-both", "Add current + other dir").on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| this.add_panel_dir(true, window, cx),
                    )),
                )
                .child(tool("add-command", "Add command").on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.insert(
                            HotlistItem::Command {
                                name: "Do command".into(),
                                command: "cm_".into(),
                            },
                            window,
                            cx,
                        )
                    },
                )))
                .child(tool("add-separator", "Add separator").on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.insert(HotlistItem::Separator, window, cx)
                    },
                )))
                .child(tool("add-menu", "Add sub-menu").on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.insert(
                            HotlistItem::Menu {
                                name: "Submenu name".into(),
                                items: Vec::new(),
                            },
                            window,
                            cx,
                        )
                    },
                )))
                .child(tool("up", "Move up (Alt+↑)").on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| this.move_selected(true, window, cx),
                )))
                .child(tool("down", "Move down (Alt+↓)").on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| this.move_selected(false, window, cx),
                )))
                .child(tool("delete", "Delete").on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.delete(window, cx)),
                ));
        let file_tools = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap_2()
            .child(tool("import", "Import…").on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| this.start_file_op(FileOp::Import, window, cx),
            )))
            .child(tool("export-all", "Export all…").on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| {
                    this.start_file_op(FileOp::Export(true), window, cx)
                },
            )))
            .child(
                tool("export-selected", "Export selected…").on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.start_file_op(FileOp::Export(false), window, cx)
                    },
                )),
            )
            .child(
                tool("backup", "Backup")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.backup(cx))),
            )
            .child(tool("restore", "Restore backup…").on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| this.start_file_op(FileOp::Restore, window, cx),
            )));
        let file_row = self.file_op.map(|op| {
            row()
                .px_3()
                .pb_2()
                .child(div().text_color(theme.muted_foreground).child(op.caption()))
                .child(div().flex_1().child(Input::new(&self.file_path)))
                .child(
                    ButtonRow::new()
                        .accept(
                            icon_button(&theme, "file-ok", ButtonIcon::Check, "OK", true).on_click(
                                cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.submit_file_path(window, cx)
                                }),
                            ),
                        )
                        .cancel(
                            icon_button(&theme, "file-cancel", ButtonIcon::Cross, "Cancel", false)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.cancel_file_path(window, cx)
                                })),
                        ),
                )
        });
        let style_options = row()
            .flex_wrap()
            .child(
                div()
                    .text_color(theme.muted_foreground)
                    .child("Added paths"),
            )
            .child(div().w(px(220.0)).child(Select::new(&self.style)))
            .child(div().w(px(180.0)).child(Input::new(&self.relative_to)))
            .child(
                Checkbox::new("relative-paths")
                    .label("for paths")
                    .checked(self.list.relative_paths)
                    .on_click(cx.listener(|this, _: &bool, _, cx| {
                        this.toggle_option(|l| &mut l.relative_paths, cx)
                    })),
            )
            .child(
                Checkbox::new("relative-targets")
                    .label("for targets")
                    .checked(self.list.relative_targets)
                    .on_click(cx.listener(|this, _: &bool, _, cx| {
                        this.toggle_option(|l| &mut l.relative_targets, cx)
                    })),
            )
            .child(tool("apply-style", "Apply to all entries").on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.apply_path_style(window, cx)),
            ))
            .child(
                Checkbox::new("valid-env")
                    .label("Special dirs: only variables holding a path")
                    .checked(self.list.show_only_valid_env)
                    .on_click(cx.listener(|this, _: &bool, _, cx| {
                        this.toggle_option(|l| &mut l.show_only_valid_env, cx)
                    })),
            );

        let options = row()
            .flex_wrap()
            .child(
                Checkbox::new("add-target")
                    .label("Add current dir also adds the other panel's as target")
                    .checked(self.list.add_target)
                    .on_click(cx.listener(|this, _: &bool, _, cx| {
                        this.toggle_option(|l| &mut l.add_target, cx)
                    })),
            )
            .child(
                Checkbox::new("show-path")
                    .label("Show paths in the menu")
                    .checked(self.list.show_path)
                    .on_click(cx.listener(|this, _: &bool, _, cx| {
                        this.toggle_option(|l| &mut l.show_path, cx)
                    })),
            )
            .child(
                row()
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .child("New entries go"),
                    )
                    .child(div().w(px(220.0)).child(Select::new(&self.place))),
            );

        let status = self
            .status
            .clone()
            .or_else(|| self.info.clone())
            .unwrap_or_else(|| {
                if self.changed {
                    "Changed: Save (Ctrl+S) keeps the changes, Esc drops them".into()
                } else {
                    String::new()
                }
            });

        div()
            .id("hotlist-editor")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.0))
            .when(crate::chrome::own_title_bar(window), |this| {
                this.child(
                    TitleBar::new().child(div().flex_1().text_center().child("Directory Hotlist")),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p_3()
                    .gap_3()
                    .flex()
                    .flex_row()
                    .child(
                        div()
                            .w_1_2()
                            .flex()
                            .flex_col()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.colors.list)
                            .child(list),
                    )
                    .child(
                        div()
                            .w_1_2()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(fields)
                            .child(tools)
                            .child(file_tools),
                    ),
            )
            .children(file_row)
            .child(
                div()
                    .px_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(options)
                    .child(style_options),
            )
            .child(
                row()
                    .p_3()
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(if self.status.is_some() {
                                theme.danger
                            } else {
                                theme.muted_foreground
                            })
                            .child(status),
                    )
                    .child(
                        ButtonRow::new()
                            .accept(
                                icon_button(&theme, "save", ButtonIcon::Save, "Save", true)
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.save(window, cx)
                                    })),
                            )
                            .cancel(
                                icon_button(&theme, "cancel", ButtonIcon::Cross, "Cancel", false)
                                    .on_click(cx.listener(|_, _: &ClickEvent, window, _| {
                                        window.remove_window()
                                    })),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> HotlistItem {
        HotlistItem::Dir(HotDir {
            name: name.into(),
            path: format!("/{name}"),
            ..HotDir::default()
        })
    }

    #[test]
    fn captions_get_a_mnemonic() {
        assert_eq!(caption("Home"), "&Home");
        assert_eq!(caption("Ho&me"), "Ho&me");
        assert_eq!(caption("A && B"), "&A && B");
    }

    #[test]
    fn menu_rows_follow_upstream_separator_rules() {
        let list = Hotlist {
            items: vec![
                HotlistItem::Separator,
                dir("a"),
                HotlistItem::Separator,
                HotlistItem::Separator,
                HotlistItem::Menu {
                    name: "Empty".into(),
                    items: vec![HotlistItem::Separator],
                },
                HotlistItem::Menu {
                    name: "Full".into(),
                    items: vec![dir("b")],
                },
                HotlistItem::Separator,
            ],
            ..Hotlist::default()
        };
        let labels: Vec<String> = menu_rows(&list, &[], false)
            .into_iter()
            .map(|((l, _), _)| l)
            .collect();
        assert_eq!(labels, ["&a", "-", "&Full"]);
        let sub: Vec<String> = menu_rows(&list, &[5], true)
            .into_iter()
            .map(|((l, _), _)| l)
            .collect();
        assert_eq!(sub, ["&b - [/b/]"]);
    }
}
