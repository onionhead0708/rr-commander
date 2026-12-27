// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The main window (upstream `TfrmMain`, `doublecmd/src/fmain.pas`): two
//! sides with tabs, path bars, the command line and the function-key bar.
//! Commands (`cm_*`) are handled here, like upstream's `TMainCommands`
//! (`doublecmd/src/umaincommands.pas`), and applied to the active panel.

use std::{cell::Cell, ffi::OsStr, path::PathBuf, rc::Rc};

use gpui::{
    Anchor, App, AppContext as _, Bounds, ClickEvent, Context, Entity, FocusHandle, Focusable,
    MouseButton, Pixels, Render, ScrollHandle, SharedString, Subscription, Window, canvas, div,
    prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, TitleBar,
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
};

use futures::StreamExt as _;
use gpui::Task;

use dc_platform::mounts::Drive;

use crate::{
    actions::{self, *},
    config::Config,
    dialog::{Dialog, MenuAt},
    drive_bar::DriveSpace,
    folder_tree::{FolderTree, TreeEvent},
    i18n::{tr, trf},
    keymap::WORKSPACE,
    location::{Location, home_dir},
    model::{Sort, SortColumn},
    operations::{Operations, Questions},
    ops::Transfer,
    panel::{FilePanel, OnEnter, PanelEvent},
};

/// Left or right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideId {
    /// Left side.
    Left = 0,
    /// Right side.
    Right = 1,
}

impl SideId {
    pub(crate) fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

pub(crate) struct Tab {
    pub(crate) panel: Entity<FilePanel>,
    /// Upstream `TTabLockState`.
    pub(crate) lock: dc_config::TabLock,
    /// The directory a locked tab belongs to (upstream `LockPath`).
    home: Option<Location>,
    /// A title kept instead of the directory name (upstream
    /// `PermanentTitle`).
    pub(crate) title: String,
}

pub(crate) struct Side {
    pub(crate) tabs: Vec<Tab>,
    pub(crate) active: usize,
    /// The path bar while it is being edited.
    path_edit: Option<Entity<InputState>>,
    /// The tab row's scrolling (arrows when the tabs do not fit).
    tab_scroll: ScrollHandle,
    /// The tab last scrolled into view, and whether the arrows were drawn
    /// (to redraw once the row's layout says otherwise).
    pub(crate) tab_shown: Option<usize>,
    tab_arrows: Rc<Cell<bool>>,
    /// A tab to bring into view once the row is laid out, and the tries
    /// left (a new or renamed tab has no size before its first layout).
    tab_reveal: Rc<Cell<Option<(usize, u8)>>>,
    /// The drive line's free space.
    pub(crate) space: DriveSpace,
}

impl Side {
    pub(crate) fn panel(&self) -> &Entity<FilePanel> {
        &self.tabs[self.active].panel
    }
}

/// The places of one saved tab.
#[derive(Debug, PartialEq)]
struct SavedPlace {
    /// `None` when the directory is missing.
    location: Option<Location>,
    history: Vec<Location>,
    home: Option<Location>,
}

/// A saved side with its paths looked up.
pub(crate) struct SavedPlaces {
    side: dc_config::SavedSide,
    tabs: Vec<SavedPlace>,
}

impl SavedPlaces {
    /// Looks up the directories of `side`. Blocks (see
    /// [`Location::parse_soon`]): call it off the UI thread.
    pub(crate) fn find(side: dc_config::SavedSide) -> Self {
        let base = Location::Local(home_dir().unwrap_or_else(|| "/".into()));
        let tabs = side
            .tabs
            .iter()
            .map(|tab| SavedPlace {
                location: Location::parse_soon(&tab.path, &base),
                // Only looked at when the user goes there.
                history: tab
                    .history
                    .iter()
                    .map(|path| Location::guess(path, &base))
                    .collect(),
                home: (!tab.lock_path.is_empty()).then(|| Location::guess(&tab.lock_path, &base)),
            })
            .collect();
        Self { side, tabs }
    }

    /// Takes the paths of `side` as they are, without looking at the disk.
    fn guess(side: dc_config::SavedSide) -> Self {
        let base = Location::Local(home_dir().unwrap_or_else(|| "/".into()));
        let guess = |path: &String| Location::guess(path, &base);
        let tabs = side
            .tabs
            .iter()
            .map(|tab| SavedPlace {
                location: (!tab.path.is_empty()).then(|| guess(&tab.path)),
                history: tab.history.iter().map(guess).collect(),
                home: (!tab.lock_path.is_empty()).then(|| guess(&tab.lock_path)),
            })
            .collect();
        Self { side, tabs }
    }
}

/// The main window's content.
pub struct Workspace {
    focus: FocusHandle,
    pub(crate) sides: [Side; 2],
    pub(crate) active: SideId,
    /// Where the two panels are drawn, and whether the divider between
    /// them is being dragged.
    panels_bounds: Rc<Cell<Bounds<Pixels>>>,
    splitting: bool,
    /// The folder tree, once shown, and whether its edge is being dragged.
    pub(crate) tree: Option<Entity<FolderTree>>,
    sizing_tree: bool,
    /// The preview window, once opened.
    pub(crate) quick_view: Option<crate::quick_view::QuickView>,
    pub(crate) panel_preview: Option<crate::panel_preview::PanelPreview>,
    /// The panel of the tab the left button went down on.
    dragged_tab: Option<gpui::EntityId>,
    /// `cm_SyncChangeDir` is on: the active panel's folder it follows.
    /// Edited copies are looked after ([`Self::watch_edited`]).
    pub(crate) watching_edited: bool,
    pub(crate) sync_dir: Option<PathBuf>,
    pub(crate) command_line: Entity<InputState>,
    pub(crate) dialog: Option<Dialog>,
    pub(crate) dialog_focus: FocusHandle,
    /// Of a list in a dialog.
    pub(crate) choose_scroll: gpui::ScrollHandle,
    /// The popup menus under the open one (cascading sub-menus).
    pub(crate) menu_parents: Vec<crate::dialog::ParentMenu>,
    /// Set while a sub-menu row runs its callback: where the sub-menu goes.
    pub(crate) submenu_at: Option<crate::dialog::MenuAt>,
    /// The menu row the pointer is on (level, row), and what waits to open
    /// or close a sub-menu because of it.
    pub(crate) menu_hover: Option<crate::dialog::MenuHover>,
    /// The next menu of files is ours: the system had none.
    pub(crate) no_shell_menu: bool,
    pub(crate) menu_geometry: crate::dialog::SharedGeometry,
    pub(crate) operations: Operations,
    pub(crate) questions: Questions,
    /// Questions of connections waiting to be shown, and the task that
    /// watches them (see `network`).
    pub(crate) server_questions: std::collections::VecDeque<dc_vfs_net::PendingPrompt>,
    pub(crate) server_watch: Option<Task<()>>,
    _server_pump: Task<()>,
    /// The same for plugins (see `plugin_prompts`).
    pub(crate) plugin_questions: std::collections::VecDeque<crate::plugin_prompts::Pending>,
    pub(crate) plugin_watch: Option<Task<()>>,
    _plugin_pump: Task<()>,
    _keyring_pump: Task<()>,
    /// The open "Connect to server" window.
    pub(crate) network_window: Option<gpui::AnyWindowHandle>,
    /// The Options window, while open.
    pub(crate) options_window: Option<gpui::AnyWindowHandle>,
    /// The Find Files windows; some may be closed already.
    pub(crate) find_windows: Vec<(
        gpui::AnyWindowHandle,
        gpui::WeakEntity<crate::find::FindWindow>,
    )>,
    message: Option<SharedString>,
    /// The panel whose listing error the message line shows; it goes when
    /// that panel moves on.
    message_from: Option<gpui::EntityId>,
    /// The title last given to the window.
    window_title: String,
    /// The main menu in the title bar (see `menubar`).
    pub(crate) menu_bar: Entity<crate::main_menu_bar::MainMenuBar>,
    pub(crate) drives: Vec<Drive>,
    /// The folder last shown on each drive (by mount point), for
    /// changing drives without `[misc] go-to-root`.
    pub(crate) drive_places: std::collections::HashMap<PathBuf, Location>,
    _subscriptions: Vec<Subscription>,
    _op_pump: Task<()>,
    _drive_poll: Task<()>,
    /// Writes the open tabs when they changed.
    _tabs_saver: Option<Task<()>>,
    /// Writes the remembered folder views when they changed.
    _folders_saver: Option<Task<()>>,
    /// The window's size and place, for the next start.
    window_place: Option<dc_config::WindowPlace>,
    /// Local directories visited, most recent first (`cm_DirHistory`).
    dir_history: Vec<PathBuf>,
    /// Commands run from the command line, most recent first.
    pub(crate) command_history: Vec<String>,
    /// Where each side's file list and the command line were last drawn
    /// (window coordinates), to place menus as upstream does.
    pub(crate) list_bounds: [Rc<Cell<Bounds<Pixels>>>; 2],
    /// Where the drive line's buttons are, for the menus under them.
    pub(crate) drive_button_bounds: [Rc<Cell<Bounds<Pixels>>>; 2],
    pub(crate) hotlist_button_bounds: [Rc<Cell<Bounds<Pixels>>>; 2],
    command_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// A running `cm_CalculateSpace`; Esc or the next one cancels it.
    space_job: Option<dc_core::Control>,
    /// The archive type Alt+F5 proposes: the last one used (upstream
    /// `gLastUsedPacker`), for this session.
    pub(crate) last_pack_ext: String,
    /// The open Directory Hotlist editor and its window.
    pub(crate) hotlist_editor: Option<(
        gpui::AnyWindowHandle,
        gpui::WeakEntity<crate::hotlist::HotlistEditor>,
    )>,
    /// The open Favorite Tabs editor and its window.
    pub(crate) favorites_editor: Option<(
        gpui::AnyWindowHandle,
        gpui::WeakEntity<crate::favorites_editor::FavoritesEditor>,
    )>,
    /// The open Toolbar editor and its window.
    pub(crate) toolbar_editor: Option<(
        gpui::AnyWindowHandle,
        gpui::WeakEntity<crate::toolbar_editor::ToolbarEditor>,
    )>,
    /// The open Plugins window.
    pub(crate) plugins_editor: Option<(
        gpui::AnyWindowHandle,
        gpui::WeakEntity<crate::plugins_editor::PluginsEditor>,
    )>,
    /// The open column set editor and its window.
    pub(crate) columns_editor: Option<(
        gpui::AnyWindowHandle,
        gpui::WeakEntity<crate::columns_editor::ColumnsEditor>,
    )>,
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// What a copy of a file that is not local is opened for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Purpose {
    /// Enter: archives are shown in the panel.
    Open,
    /// The desktop's application, for archives too.
    Launch,
    /// F3: the configured viewer.
    View,
    /// F4: the configured editor.
    Edit,
}

impl Workspace {
    /// Two panels on `left` and `right`.
    pub fn new(
        left: Location,
        right: Location,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let command_line = cx.new(|cx| InputState::new(window, cx));
        let mut subscriptions = vec![cx.subscribe_in(
            &command_line,
            window,
            |this: &mut Self, input, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    let text = input.read(cx).value().to_string();
                    input.update(cx, |input, cx| input.set_value("", window, cx));
                    this.run_command_line(&text, window, cx);
                }
            },
        )];
        let mut new_side = |location: Location, cx: &mut Context<Self>| {
            let (tab, subscription) = Self::make_tab(location, Sort::default(), window, cx);
            subscriptions.push(subscription);
            Side {
                tabs: vec![tab],
                active: 0,
                path_edit: None,
                tab_scroll: ScrollHandle::new(),
                tab_shown: None,
                tab_arrows: Rc::default(),
                tab_reveal: Rc::default(),
                space: DriveSpace::default(),
            }
        };
        let sides = [new_side(left, cx), new_side(right, cx)];
        // Auto refresh "only in the foreground" (upstream: the application
        // is active; here: the main window).
        subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            let active = window.is_window_active();
            tracing::debug!(active, "main window activation");
            for side in &this.sides {
                for tab in &side.tabs {
                    tab.panel
                        .update(cx, |panel, cx| panel.set_foreground(active, cx));
                }
                if active {
                    side.panel()
                        .update(cx, |panel, cx| panel.look_at_git_again(cx));
                }
            }
        }));
        let (operations, mut op_messages) = Operations::new();
        let op_pump = cx.spawn_in(window, async move |this, cx| {
            while let Some(message) = op_messages.next().await {
                if let Err(err) = this.update_in(cx, |this, window, cx| {
                    this.on_op_message(message, window, cx)
                }) {
                    tracing::warn!("operation pump stopped: {err:#}");
                    break;
                }
            }
        });
        let server_pump = Self::answer_servers(window, cx);
        let plugin_pump = Self::answer_plugins(window, cx);
        // Mounts come and go (USB sticks); poll them, off the UI thread.
        let drive_poll = cx.spawn(async move |this, cx| {
            loop {
                let drives = cx
                    .background_spawn(async { dc_platform::mounts::drives() })
                    .await;
                let alive = this.update(cx, |this, cx| {
                    let drives = crate::drive_bar::visible_drives(drives, cx);
                    if this.drives != drives {
                        this.drives = drives;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(3))
                    .await;
            }
        });
        let mut workspace = Self {
            focus: cx.focus_handle(),
            sides,
            active: SideId::Left,
            command_line,
            dialog: None,
            dialog_focus: cx.focus_handle(),
            choose_scroll: gpui::ScrollHandle::new(),
            menu_parents: Vec::new(),
            submenu_at: None,
            menu_hover: None,
            no_shell_menu: false,
            menu_geometry: Default::default(),
            operations,
            questions: Questions::new(),
            server_questions: Default::default(),
            server_watch: None,
            _server_pump: server_pump,
            plugin_questions: Default::default(),
            plugin_watch: None,
            _plugin_pump: plugin_pump,
            _keyring_pump: Self::serve_keyring(cx),
            network_window: None,
            options_window: None,
            find_windows: Vec::new(),
            message: None,
            message_from: None,
            window_title: String::new(),
            menu_bar: {
                let workspace = cx.entity().downgrade();
                cx.new(|cx| crate::main_menu_bar::MainMenuBar::new(workspace, cx))
            },
            drives: Vec::new(),
            drive_places: std::collections::HashMap::new(),
            _subscriptions: subscriptions,
            _op_pump: op_pump,
            _drive_poll: drive_poll,
            _tabs_saver: None,
            _folders_saver: None,
            window_place: None,
            dir_history: Vec::new(),
            command_history: Vec::new(),
            panels_bounds: Rc::default(),
            splitting: false,
            tree: None,
            sizing_tree: false,
            quick_view: None,
            panel_preview: None,
            dragged_tab: None,
            list_bounds: Default::default(),
            drive_button_bounds: Default::default(),
            hotlist_button_bounds: Default::default(),
            command_bounds: Default::default(),
            space_job: None,
            last_pack_ext: "zip".into(),
            hotlist_editor: None,
            toolbar_editor: None,
            plugins_editor: None,
            columns_editor: None,
            watching_edited: false,
            sync_dir: None,
            favorites_editor: None,
        };
        for id in [SideId::Right, SideId::Left] {
            if let Location::Local(dir) = workspace.sides[id as usize].panel().read(cx).location() {
                crate::history::remember(&mut workspace.dir_history, dir.clone());
            }
        }
        workspace
    }

    /// Shows the panels; call it after [`Self::keep_tabs`], which would
    /// replace them.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if cx.has_global::<crate::folder_views::FolderStore>() {
            self._folders_saver = Some(crate::folder_views::FolderStore::keep(cx));
            self._subscriptions
                .push(cx.on_app_quit(|_, cx| crate::folder_views::FolderStore::at_end(cx)));
        }
        self._subscriptions.push(cx.on_app_quit(|this, _| {
            this.end_quick_view();
            crate::location::file_task(|| {
                crate::log_file::ended();
                crate::toolbar::remove_temp_files()
            })
        }));
        let side = self.active;
        self.activate_side(side, window, cx);
    }

    fn make_tab(
        location: Location,
        sort: Sort,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Tab, Subscription) {
        let panel = cx.new(|cx| FilePanel::new(location, sort, cx));
        let subscription = Subscription::join(
            cx.subscribe_in(&panel, window, Self::on_panel_event),
            cx.observe(&panel, |this, _, cx| {
                this.follow_quick_view(cx);
                this.follow_panel_preview(cx);
            }),
        );
        (
            Tab {
                panel,
                lock: dc_config::TabLock::Normal,
                home: None,
                title: String::new(),
            },
            subscription,
        )
    }

    fn on_panel_event(
        &mut self,
        panel: &Entity<FilePanel>,
        event: &PanelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PanelEvent::Navigated => {
                if self.message_from == Some(panel.entity_id()) {
                    self.message = None;
                    self.message_from = None;
                }
                match panel.read(cx).location() {
                    Location::Local(dir) => {
                        crate::history::remember(&mut self.dir_history, dir.clone());
                        let location = Location::Local(dir.clone());
                        if let Some(drive) =
                            self.drive_index(&location).and_then(|i| self.drives.get(i))
                        {
                            self.drive_places.insert(drive.path.clone(), location);
                        }
                    }
                    // Kept as its URL.
                    remote @ (Location::Remote { .. }
                    | Location::Plugin { .. }
                    | Location::Git { .. }) => {
                        crate::history::remember(&mut self.dir_history, remote.to_string().into());
                    }
                    Location::Archive { .. } => {}
                }
                self.enforce_lock(panel, window, cx);
                self.follow_sync_dir(panel, cx);
                cx.notify();
            }
            PanelEvent::Listed => self.tell_tree(panel, cx),
            PanelEvent::Focused => {
                if let Some(side) = self.side_of(panel) {
                    self.set_active_side(side, cx);
                }
            }
            // Upstream: Tab does not leave the files whose preview is open.
            PanelEvent::SwitchPanel if self.panel_preview_open() => {}
            PanelEvent::SwitchPanel => {
                let other = self.active.other();
                self.activate_side(other, window, cx);
            }
            PanelEvent::OpenFile(path) => self.open_by_type(path.clone(), window, cx),
            PanelEvent::OpenChanged(what) => match *what {
                OnEnter::Resolve => self.git_resolve(window, cx),
                OnEnter::Compare(comparison) => self.git_compare(comparison, cx),
                OnEnter::Edit => self.view_or_edit(true, window, cx),
            },
            PanelEvent::OpenCopy(name) => self.open_copy(panel.clone(), name, Purpose::Open, cx),
            PanelEvent::OpenInPlugin(name, path) => {
                self.open_in_plugin(panel.clone(), name.clone(), path.clone(), cx)
            }
            PanelEvent::Message(message) => self.show_panel_message(panel, message.clone(), cx),
            PanelEvent::ColumnsMenu => {
                let at = window.mouse_position();
                self.columns_menu(panel.clone(), MenuAt::below(at), window, cx)
            }
            PanelEvent::ContextMenu => {
                let at = window.mouse_position();
                self.context_menu(Some(MenuAt::below(at)), window, cx)
            }
            PanelEvent::FolderMenu => {
                let at = window.mouse_position();
                self.folder_menu(Some(MenuAt::below(at)), window, cx)
            }
            PanelEvent::OpenInTab(location) => {
                if let Some(side) = self.side_of(panel) {
                    self.new_tab(side, location.clone(), false, window, cx);
                }
            }
            PanelEvent::Zoom(larger) => self.zoom_font(*larger, cx),
            PanelEvent::Rename { name, to, follow } => {
                self.rename_in_row(panel, name, to, *follow, cx)
            }
            PanelEvent::Dropped {
                target,
                dropped,
                modifiers,
            } => self.on_drop(target.clone(), dropped.clone(), *modifiers, window, cx),
        }
    }

    /// The tree hears of folders made, renamed and deleted from the panels.
    fn tell_tree(&mut self, panel: &Entity<FilePanel>, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else {
            return;
        };
        let panel = panel.read(cx);
        if panel.is_flat() {
            return;
        }
        if let Some(dir) = crate::folder_tree::place(panel.location()).map(PathBuf::from) {
            let folders = crate::folder_tree::folders_of(panel.model().entries());
            tree.update(cx, |tree, cx| tree.listed(&dir, folders, cx));
        }
    }

    fn on_tree_event(&mut self, event: &TreeEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            TreeEvent::Go(dir) => {
                let location = Location::Local(dir.clone());
                self.update_active(cx, |panel, cx| panel.navigate(location, None, cx));
            }
            TreeEvent::Leave => self.focus_active(window, cx),
            TreeEvent::Dropped {
                target,
                dropped,
                modifiers,
            } => {
                let target = Location::Local(target.clone());
                self.on_drop(target, dropped.clone(), *modifiers, window, cx)
            }
        }
    }

    fn side_of(&self, panel: &Entity<FilePanel>) -> Option<SideId> {
        [SideId::Left, SideId::Right].into_iter().find(|&id| {
            self.sides[id as usize]
                .tabs
                .iter()
                .any(|tab| &tab.panel == panel)
        })
    }

    // --- sides and tabs -------------------------------------------------------

    pub(crate) fn active_panel(&self) -> &Entity<FilePanel> {
        self.sides[self.active as usize].panel()
    }

    pub(crate) fn other_panel(&self) -> &Entity<FilePanel> {
        self.sides[self.active.other() as usize].panel()
    }

    /// The panel shown on `side`.
    pub(crate) fn side_panel(&self, side: SideId) -> &Entity<FilePanel> {
        self.sides[side as usize].panel()
    }

    fn set_active_side(&mut self, side: SideId, cx: &mut Context<Self>) {
        self.uncover_side(side);
        self.active = side;
        for id in [SideId::Left, SideId::Right] {
            let panel = self.sides[id as usize].panel().clone();
            panel.update(cx, |panel, cx| {
                panel.set_active(id == side, cx);
                panel.wake(cx);
            });
        }
        cx.notify();
    }

    /// Makes `side` active and focuses its panel.
    pub(crate) fn activate_side(
        &mut self,
        side: SideId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_active_side(side, cx);
        let focus = self.active_panel().read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }

    /// Every panel takes the ignore list from the settings again.
    pub(crate) fn refresh_ignore(&mut self, cx: &mut Context<Self>) {
        // Without git, its menu goes.
        self.refresh_main_menu(cx);
        for side in &self.sides {
            for tab in &side.tabs {
                tab.panel.update(cx, |panel, cx| panel.refresh_ignore(cx));
            }
        }
    }

    /// Focuses the active panel again (after a dialog or the command line).
    pub(crate) fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let side = self.active;
        self.activate_side(side, window, cx);
    }

    pub(crate) fn new_tab(
        &mut self,
        side: SideId,
        location: Location,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.sides[side as usize].panel().read(cx);
        let sort = current.model().sort();
        let (column_set, view) = current.own_columns();
        let column_set = column_set.to_owned();
        let (tab, subscription) = Self::make_tab(location, sort, window, cx);
        tab.panel.update(cx, |panel, cx| {
            panel.set_column_set(column_set, cx);
            panel.set_view(view, cx);
            panel.wake(cx);
        });
        self._subscriptions.push(subscription);
        let near = Config::get(cx).settings.folder_tabs.open_near_current;
        let s = &mut self.sides[side as usize];
        let at = if near { s.active + 1 } else { s.tabs.len() };
        s.tabs.insert(at, tab);
        if activate {
            s.active = at;
            self.activate_side(side, window, cx);
        }
        cx.notify();
    }

    /// The tabs of both sides as saved tabs (upstream `SaveTabsXml`);
    /// with `history` each tab keeps its directory history. An archive in
    /// another one is only there while the program runs, so the outer one
    /// is saved.
    pub(crate) fn saved_tabs(&self, history: bool, cx: &App) -> dc_config::SavedTabs {
        let side = |id: SideId| {
            let s = &self.sides[id as usize];
            dc_config::SavedSide {
                active: s.active,
                tabs: s
                    .tabs
                    .iter()
                    .map(|tab| {
                        let panel = tab.panel.read(cx);
                        let sort = panel.model().sort();
                        let (list, pos) = panel.history();
                        let keep = history && list.len() > 1;
                        dc_config::SavedTab {
                            path: panel.location().outermost().to_string(),
                            title: tab.title.clone(),
                            lock: tab.lock,
                            lock_path: match &tab.home {
                                Some(home) if home != panel.location() => {
                                    home.outermost().to_string()
                                }
                                _ => String::new(),
                            },
                            history: if keep {
                                list.iter().map(|l| l.outermost().to_string()).collect()
                            } else {
                                Vec::new()
                            },
                            history_pos: if keep { pos } else { 0 },
                            sort: sort.key(),
                            descending: sort.descending,
                            column_set: panel.own_columns().0.to_owned(),
                            view: panel.own_columns().1,
                        }
                    })
                    .collect(),
            }
        };
        dc_config::SavedTabs {
            left: side(SideId::Left),
            right: side(SideId::Right),
        }
    }

    /// Opens the tabs of the last run (upstream `TfrmMain.LoadTabs`) and
    /// from now on keeps `file` up to date: every few seconds after a
    /// change, so that a crash or a logout loses little, and at the end. A
    /// side with a directory from the command line (`given`) shows that in
    /// its active tab (upstream `LoadTabsCommandLine`).
    pub fn keep_tabs(
        &mut self,
        file: PathBuf,
        open: Option<dc_config::OpenTabs>,
        histories: dc_config::Histories,
        given: [bool; 2],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.window_place = open.as_ref().and_then(|open| open.window.clone());
        let lists = file.with_file_name("history.toml");
        self.keep_histories(histories, cx);
        self._subscriptions
            .push(cx.observe_window_bounds(window, |this, window, cx| {
                this.window_place = Some(crate::window_place::now(
                    this.window_place.take(),
                    window,
                    cx,
                ));
            }));
        // `[session] tabs` off: start with one tab a side.
        if let Some(open) = open.filter(|_| Config::get(cx).settings.session.tabs) {
            let active = if open.active_right {
                SideId::Right
            } else {
                SideId::Left
            };
            for (id, saved) in [
                (SideId::Left, open.tabs.left),
                (SideId::Right, open.tabs.right),
            ] {
                let wanted =
                    given[id as usize].then(|| self.side_panel(id).read(cx).location().clone());
                self.restore_tabs(id, &SavedPlaces::guess(saved), true, window, cx);
                for tab in &self.sides[id as usize].tabs {
                    // A locked tab stays where it is, missing or not.
                    if tab.home.is_none() {
                        tab.panel.update(cx, |panel, _| panel.set_restored());
                    }
                }
                if let Some(wanted) = wanted {
                    let panel = self.side_panel(id).clone();
                    if *panel.read(cx).location() != wanted {
                        panel.update(cx, |panel, cx| panel.navigate(wanted, None, cx));
                    }
                }
            }
            self.activate_side(active, window, cx);
        } else {
            // A first start: the folders are shown as remembered.
            for id in [SideId::Left, SideId::Right] {
                self.side_panel(id)
                    .update(cx, |panel, _| panel.show_remembered_at_start());
            }
        }
        let at_end = (file.clone(), lists.clone());
        self._subscriptions.push(cx.on_app_quit(move |this, cx| {
            let (open, typed) = (this.open_tabs(cx), this.histories(cx));
            let (file, lists) = at_end.clone();
            crate::location::file_task(move || {
                write_tabs(&open, &file);
                write_histories(&typed, &lists);
            })
        }));
        self._tabs_saver = Some(cx.spawn(async move |this, cx| {
            let mut written = None;
            let mut typed = None;
            loop {
                cx.background_executor().timer(SAVE_TABS_EVERY).await;
                let now = this.read_with(cx, |this, cx| (this.open_tabs(cx), this.histories(cx)));
                let Ok((open, histories)) = now else {
                    break;
                };
                if typed.as_ref() != Some(&histories) {
                    let (now, lists) = (histories.clone(), lists.clone());
                    crate::location::file_task(move || write_histories(&now, &lists)).await;
                    typed = Some(histories);
                }
                if written.as_ref() != Some(&open) {
                    let (tabs, file) = (open.clone(), file.clone());
                    crate::location::file_task(move || write_tabs(&tabs, &file)).await;
                    written = Some(open);
                }
            }
        }));
    }

    /// Takes over the lists of the last run; the folders shown now stay first.
    fn keep_histories(&mut self, lists: dc_config::Histories, cx: &mut Context<Self>) {
        for folder in lists.folders.iter().map(PathBuf::from) {
            if !self.dir_history.contains(&folder) {
                self.dir_history.push(folder);
            }
        }
        self.command_history = lists.commands.clone();
        cx.set_global(crate::history::Typed(lists));
    }

    /// What `history.toml` keeps now (`[session]`).
    fn histories(&self, cx: &App) -> dc_config::Histories {
        dc_config::Histories {
            folders: (self.dir_history.iter())
                .filter_map(|dir| dir.to_str().map(str::to_owned))
                .collect(),
            commands: self.command_history.clone(),
            ..crate::history::Typed::get(cx)
        }
        .kept(&Config::get(cx).settings.session)
    }

    /// What the session file keeps now (`[session]`).
    fn open_tabs(&self, cx: &App) -> dc_config::OpenTabs {
        let session = Config::get(cx).settings.session;
        let mut open = dc_config::OpenTabs {
            active_right: self.active == SideId::Right,
            window: self.window_place.clone().filter(|_| session.window),
            tabs: match session.tabs {
                true => self.saved_tabs(session.history, cx),
                false => dc_config::SavedTabs::default(),
            },
        };
        open.trim_history();
        open
    }

    /// Opens the tabs of `saved` on `side` (upstream `LoadTabsXml`), after
    /// the existing ones or, with `replace`, instead of them. Tabs whose
    /// directory is missing are skipped; a side keeps at least one tab.
    pub(crate) fn restore_tabs(
        &mut self,
        side: SideId,
        saved: &SavedPlaces,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let default_sort = self.side_panel(side).read(cx).model().sort();
        let mut tabs = Vec::new();
        let mut active = None;
        for (index, (saved_tab, places)) in saved.side.tabs.iter().zip(&saved.tabs).enumerate() {
            let Some(location) = places.location.clone() else {
                tracing::warn!("saved tabs: {}: not a directory", saved_tab.path);
                continue;
            };
            let sort =
                Sort::from_key(&saved_tab.sort, saved_tab.descending).unwrap_or(default_sort);
            let (mut tab, subscription) = Self::make_tab(location.clone(), sort, window, cx);
            self._subscriptions.push(subscription);
            if !places.history.is_empty() {
                let history = places.history.clone();
                tab.panel.update(cx, |panel, _| {
                    panel.set_history(history, saved_tab.history_pos)
                });
            }
            tab.title = saved_tab.title.clone();
            if !saved_tab.column_set.is_empty() {
                let name = saved_tab.column_set.clone();
                tab.panel
                    .update(cx, |panel, cx| panel.set_column_set(name, cx));
            }
            tab.panel
                .update(cx, |panel, cx| panel.set_view(saved_tab.view, cx));
            if saved_tab.lock != dc_config::TabLock::Normal {
                tab.lock = saved_tab.lock;
                tab.home = if saved_tab.lock_path.is_empty() {
                    Some(location)
                } else {
                    places.home.clone()
                };
            }
            if index == saved.side.active {
                active = Some(tabs.len());
            }
            tabs.push(tab);
        }
        if tabs.is_empty() {
            return;
        }
        let s = &mut self.sides[side as usize];
        let offset = if replace {
            s.tabs.clear();
            0
        } else {
            s.tabs.len()
        };
        s.tabs.extend(tabs);
        s.active = offset + active.unwrap_or(0);
        if side == self.active {
            self.activate_side(side, window, cx);
        } else {
            s.panel().clone().update(cx, |panel, cx| panel.wake(cx));
        }
        cx.notify();
    }

    fn close_tab(
        &mut self,
        side: SideId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let s = &mut self.sides[side as usize];
        if s.tabs.len() < 2 {
            return;
        }
        if s.tabs[index].lock != dc_config::TabLock::Normal {
            self.show_message(tr("The tab is locked").into(), cx);
            return;
        }
        s.tabs.remove(index);
        if s.active >= index && s.active > 0 {
            s.active -= 1;
        }
        self.activate_side(side, window, cx);
    }

    /// The dragged tab is over tab `over`, at `x`: past its middle they
    /// change places. Only within a side.
    fn drag_tab(&mut self, side: SideId, over: usize, x: Pixels, cx: &mut Context<Self>) {
        let side = &mut self.sides[side as usize];
        let Some(from) = side
            .tabs
            .iter()
            .position(|tab| Some(tab.panel.entity_id()) == self.dragged_tab)
        else {
            return;
        };
        let Some(bounds) = side.tab_scroll.bounds_for_item(over) else {
            return;
        };
        // Children are laid out unscrolled. The middle: tabs of unlike
        // widths would jump to and fro otherwise.
        let middle = bounds.center().x + side.tab_scroll.offset().x;
        if (from < over && x > middle) || (from > over && x < middle) {
            let active = side.tabs[side.active].panel.clone();
            let tab = side.tabs.remove(from);
            side.tabs.insert(over, tab);
            let at = side.tabs.iter().position(|tab| tab.panel == active);
            side.active = at.unwrap_or(0);
            cx.notify();
        }
    }

    pub(crate) fn select_tab(
        &mut self,
        side: SideId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let s = &mut self.sides[side as usize];
        if index < s.tabs.len() {
            s.active = index;
            // Upstream `nbPageChanged`: a tab locked with directory changes
            // allowed goes back to its directory when it is chosen.
            let tab = &s.tabs[index];
            if tab.lock == dc_config::TabLock::Resets
                && let Some(home) = tab.home.clone()
            {
                let panel = tab.panel.clone();
                if panel.read(cx).location() != &home {
                    panel.update(cx, |panel, cx| panel.navigate(home, None, cx));
                }
            }
            let panel = self.sides[side as usize].panel().clone();
            panel.update(cx, |panel, cx| panel.look_at_git_again(cx));
            self.activate_side(side, window, cx);
        }
    }

    /// Sets a tab's lock state (upstream `TFileViewPage.SetLockState`): a
    /// newly locked tab belongs to its current directory.
    fn set_tab_lock(&mut self, side: SideId, index: usize, lock: dc_config::TabLock, cx: &App) {
        let Some(tab) = self.sides[side as usize].tabs.get_mut(index) else {
            return;
        };
        if tab.lock == lock {
            return;
        }
        tab.home = (lock != dc_config::TabLock::Normal).then(|| match (&tab.home, tab.lock) {
            (Some(home), l) if l != dc_config::TabLock::Normal => home.clone(),
            _ => tab.panel.read(cx).location().clone(),
        });
        tab.lock = lock;
    }

    /// `cm_SetTabOption*` (the active tab) and `cm_SetAllTabsOption*`
    /// (`all`: every tab of the active side, or of `side=left|right|both`).
    pub(crate) fn set_tab_option(
        &mut self,
        lock: dc_config::TabLock,
        all: bool,
        params: &[String],
        cx: &mut Context<Self>,
    ) {
        if !all {
            let side = self.active;
            let index = self.sides[side as usize].active;
            self.set_tab_lock(side, index, lock, cx);
            return cx.notify();
        }
        // Upstream `GetAndSetMultitabsActionFromParams`: `side=` or the
        // legacy single words.
        let legacy = params.first().map(String::as_str);
        let sides = match (crate::actions::param(params, "side"), legacy) {
            (Some("both"), _) | (None, Some("BothTabs")) => vec![SideId::Left, SideId::Right],
            (None, Some("LeftTabs")) => vec![SideId::Left],
            (None, Some("RightTabs")) => vec![SideId::Right],
            (None, Some("InactiveTabs")) => vec![self.active.other()],
            _ => vec![self.side_param(params)],
        };
        for side in sides {
            for index in 0..self.sides[side as usize].tabs.len() {
                self.set_tab_lock(side, index, lock, cx);
            }
        }
        cx.notify();
    }

    /// Whether the main menu shows `command` checked (upstream sets
    /// `Checked` on these actions).
    pub(crate) fn menu_checked(&self, command: &str, cx: &App) -> bool {
        use dc_config::{PanelView, TabLock};
        let lock = self.active_tab_lock();
        let view = self.active_panel().read(cx).view();
        match command {
            "cm_ShowSysFiles" => Config::get(cx).show_hidden,
            "cm_FlatView" => self.active_panel().read(cx).is_flat(),
            "cm_GitShowChanged" => self.active_panel().read(cx).shows_changed(),
            "cm_HorizontalFilePanels" => Config::get(cx).settings.layout.horizontal_panels,
            "cm_QuickView" => self.panel_preview_open(),
            "cm_QuickView window" => self.quick_view_open(),
            "cm_TreeView" => Config::get(cx).settings.layout.folder_tree,
            "cm_SwitchIgnoreList" => Config::get(cx).settings.ignore_list.enabled,
            "cm_ColumnsView" => view == PanelView::Columns,
            "cm_BriefView" => view == PanelView::Brief,
            "cm_ThumbnailsView" => view == PanelView::Thumbnails,
            "cm_SetTabOptionNormal" => lock == TabLock::Normal,
            "cm_SetTabOptionPathLocked" => lock == TabLock::Locked,
            "cm_SetTabOptionPathResets" => lock == TabLock::Resets,
            "cm_SetTabOptionDirsInNewTab" => lock == TabLock::DirsInNewTab,
            _ => false,
        }
    }

    /// The active tab's lock state (main menu check marks).
    pub(crate) fn active_tab_lock(&self) -> dc_config::TabLock {
        let s = &self.sides[self.active as usize];
        s.tabs[s.active].lock
    }

    /// A locked tab that changed directory (upstream
    /// `FileViewBeforeChangePath`): "Locked" goes back and asks whether to
    /// open the directory in a new tab; "directories in new tabs" goes back
    /// and opens it in a new tab. Upstream asks before the change; here the
    /// panel has already listed it and is sent back.
    fn enforce_lock(
        &mut self,
        panel: &Entity<FilePanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(side) = self.side_of(panel) else {
            return;
        };
        let s = &self.sides[side as usize];
        let Some(index) = s.tabs.iter().position(|tab| &tab.panel == panel) else {
            return;
        };
        let tab = &s.tabs[index];
        let lock = tab.lock;
        let Some(home) = tab.home.clone() else {
            return;
        };
        if !matches!(
            lock,
            dc_config::TabLock::Locked | dc_config::TabLock::DirsInNewTab
        ) {
            return;
        }
        let location = panel.read(cx).location().clone();
        if location == home {
            return;
        }
        let title = if tab.title.is_empty() {
            home.to_string()
        } else {
            tab.title.clone()
        };
        // Back home, with the cursor on the folder that was entered.
        let entered = location
            .parent()
            .filter(|(parent, _)| parent == &home)
            .map(|(_, name)| name);
        panel.update(cx, |panel, cx| panel.navigate(home, entered, cx));
        if lock == dc_config::TabLock::DirsInNewTab {
            self.new_tab(side, location, true, window, cx);
        } else {
            self.open_confirm(
                trf!(
                    "This tab ({title}) is locked! Open directory in another tab?",
                    title
                ),
                move |this, window, cx| this.new_tab(side, location.clone(), true, window, cx),
                window,
                cx,
            );
        }
    }

    // --- commands ---------------------------------------------------------------

    /// Shows `message` in the message line until Esc or a click.
    pub fn show_message(&mut self, message: String, cx: &mut Context<Self>) {
        tracing::info!("{message}");
        self.message = Some(message.into());
        self.message_from = None;
        cx.notify();
    }

    pub(crate) fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    pub(crate) fn clear_message(&mut self) {
        self.message = None;
    }

    /// [`Self::show_message`] until `panel` goes elsewhere.
    pub(crate) fn show_panel_message(
        &mut self,
        panel: &Entity<FilePanel>,
        message: String,
        cx: &mut Context<Self>,
    ) {
        self.show_message(message, cx);
        self.message_from = Some(panel.entity_id());
    }

    /// Enter on a file: the user's own action for its type (upstream
    /// `ChooseFile`), else [`Self::open_file`].
    pub(crate) fn open_by_type(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tools = crate::toolbar::Tools::get(cx);
        match tools.action("open", &path).cloned() {
            Some(action) => self.run_file_action(&action, Some(path), window, cx),
            None => self.open_file(path, cx),
        }
    }

    /// Opens a file where there is no window at hand.
    pub(crate) fn open_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let what = path.display().to_string();
        let tools = crate::toolbar::Tools::get(cx);
        let start = move || {
            tools
                .act("open", &path)
                .unwrap_or_else(|| dc_platform::launch::execute(&path))
        };
        self.start_program(what, start, cx);
    }

    /// Opens the file `name` of a panel that is not in a local folder, by a
    /// copy of it: an archive in the panel, unless it is to be `viewed`, and
    /// anything else with its application. Programs are never run.
    pub(crate) fn open_copy(
        &mut self,
        panel: Entity<FilePanel>,
        name: &OsStr,
        purpose: Purpose,
        cx: &mut Context<Self>,
    ) {
        let state = panel.read(cx);
        let Some(row) = (state.model().entries().iter()).find(|row| row.entry.name == *name) else {
            return;
        };
        let (dir, own_name) = crate::operations::own_folder(state.location(), name);
        let file = crate::copies::Original {
            dir,
            name: own_name,
            size: row.entry.size,
            modified: row.entry.modified,
        };
        self.open_original(panel, file, purpose, cx);
    }

    /// [`Self::open_copy`] of a file that need not be in the panel.
    pub(crate) fn open_original(
        &mut self,
        panel: Entity<FilePanel>,
        file: crate::copies::Original,
        purpose: Purpose,
        cx: &mut Context<Self>,
    ) {
        let shown = file.name.to_string_lossy().into_owned();
        let name = file.name.as_os_str();
        let enter = purpose == Purpose::Open && crate::archives::opens_on_enter(name);
        let cancel = panel.update(cx, |panel, _| panel.start_opening());
        self.show_panel_message(&panel, trf!("Opening {shown}… (Esc to stop)", shown), cx);
        let worker = cancel.clone();
        let tools = crate::toolbar::Tools::get(cx);
        let made = crate::location::off_ui(move || {
            if purpose == Purpose::Edit {
                let copy = crate::copies::fetch_to_edit(&file, &worker)?;
                if !worker.is_cancelled() {
                    tools
                        .act("edit", &copy)
                        .unwrap_or_else(|| tools.view_or_edit(&copy, true))?;
                }
                return Ok(copy);
            }
            let copy = crate::copies::fetch(&file, &worker)?;
            if !enter && !worker.is_cancelled() {
                match purpose {
                    Purpose::View => tools
                        .act("view", &copy)
                        .unwrap_or_else(|| tools.view_or_edit(&copy, false))?,
                    _ => tools
                        .act("open", &copy)
                        .unwrap_or_else(|| dc_platform::launch::open(&copy))?,
                }
            }
            Ok::<_, std::io::Error>(copy)
        });
        cx.spawn(async move |this, cx| {
            let made = made.await;
            this.update(cx, |this, cx| {
                if cancel.is_cancelled() {
                    return;
                }
                panel.update(cx, |panel, _| panel.stop_opening());
                let message = match made {
                    Ok(Ok(copy)) if enter => {
                        let root = Location::archive_root(copy);
                        return panel.update(cx, |panel, cx| panel.navigate(root, None, cx));
                    }
                    Ok(Ok(_)) if purpose == Purpose::Edit => {
                        this.watch_edited(cx);
                        trf!("{shown}: saved changes will be copied back", shown)
                    }
                    Ok(Ok(_)) => format!("{shown}: opened a read-only copy"),
                    Ok(Err(err)) => format!("{shown}: {err}"),
                    Err(_) => format!("{shown}: cannot be opened"),
                };
                this.show_panel_message(&panel, message, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Runs `start` (which starts a program) off the UI thread: on a dead
    /// network mount even that can hang. `what` goes before an error.
    pub(crate) fn start_program(
        &mut self,
        what: String,
        start: impl FnOnce() -> std::io::Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let started = crate::location::off_ui(start);
        cx.spawn(async move |this, cx| {
            if let Ok(Err(err)) = started.await {
                this.update(cx, |this, cx| {
                    this.show_message(format!("{what}: {err}"), cx)
                })
                .ok();
            }
        })
        .detach();
    }

    fn run_command_line(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.trim();
        if text.is_empty() {
            self.focus_active(window, cx);
            return;
        }
        crate::history::remember(&mut self.command_history, text.to_owned());
        let panel = self.active_panel().clone();
        let location = panel.read(cx).location().clone();
        // `cd` is handled by us (upstream `ProcessCommandLine`).
        if text == "cd" || text.starts_with("cd ") {
            let target = text[2..].trim();
            let target = if target.is_empty() { "~" } else { target };
            self.go_to_text(panel, target.to_owned(), None, cx);
            self.focus_active(window, cx);
            return;
        }
        let Some(dir) = location.local_dir() else {
            self.show_message(tr("Commands run in local directories only").into(), cx);
            return;
        };
        let (line, dir) = (text.to_owned(), dir.to_owned());
        crate::log_file::program(&line);
        self.start_program(
            text.to_owned(),
            move || dc_platform::launch::run_shell(&line, &dir),
            cx,
        );
        self.focus_active(window, cx);
    }

    fn append_to_command_line(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.command_line.update(cx, |input, cx| {
            let mut value = input.value().to_string();
            if !value.is_empty() && !value.ends_with(' ') {
                value.push(' ');
            }
            value.push_str(text);
            value.push(' ');
            input.set_value(value, window, cx);
        });
    }

    /// Keeps a subscription alive as long as the workspace.
    pub(crate) fn keep(&mut self, subscription: Subscription) {
        self._subscriptions.push(subscription);
    }

    /// Every panel of both sides.
    pub(crate) fn all_panels(&self) -> Vec<Entity<FilePanel>> {
        self.sides
            .iter()
            .flat_map(|side| side.tabs.iter().map(|tab| tab.panel.clone()))
            .collect()
    }

    pub(crate) fn update_active(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut FilePanel, &mut Context<FilePanel>),
    ) {
        let panel = self.active_panel().clone();
        panel.update(cx, f);
    }

    fn transfer(&mut self, to: SideId, window: &mut Window, cx: &mut Context<Self>) {
        // Upstream `cm_TransferLeft/Right`: from the active side, show the
        // directory (or archive) under the cursor, else the current one,
        // in the other side; from that side itself, it acts like Alt+Z.
        let source = self.sides[to.other() as usize].panel().clone();
        let source = if self.active == to {
            self.other_panel().clone()
        } else {
            source
        };
        let (location, cursor_dir) = {
            let panel = source.read(cx);
            let location = panel.location().clone();
            let cursor_dir = panel.model().cursor_row().and_then(|row| {
                if row.entry.is_dir_like() {
                    Some(location.child(&row.entry.name))
                } else if let Location::Local(dir) = &location {
                    crate::archives::opens_on_enter(&row.entry.name)
                        .then(|| Location::archive_root(dir.join(&row.entry.name)))
                } else {
                    None
                }
            });
            (location, cursor_dir)
        };
        let target = self.sides[to as usize].panel().clone();
        target.update(cx, |panel, cx| {
            panel.navigate(cursor_dir.unwrap_or(location), None, cx)
        });
        let _ = window;
    }

    fn names_to_clipboard(&mut self, full: bool, cx: &mut Context<Self>) {
        let panel = self.active_panel().read(cx);
        let location = panel.location().clone();
        let names: Vec<String> = panel
            .model()
            .targets()
            .iter()
            .map(|row| {
                if full {
                    match &location {
                        Location::Local(dir) => dir.join(&row.entry.name).display().to_string(),
                        _ => location.child(&row.entry.name).to_string(),
                    }
                } else {
                    row.name.clone()
                }
            })
            .collect();
        if !names.is_empty() {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(names.join("\n")));
        }
    }

    /// `cm_CalculateSpace`: counts the selection (or the cursor's entry)
    /// on a worker thread and reports files, directories and size in the
    /// message line (upstream `rsSpaceMsg`, in a message box there).
    fn calculate_space(&mut self, cx: &mut Context<Self>) {
        let panel = self.active_panel().read(cx);
        let Some(source) = panel.source().cloned() else {
            return;
        };
        let entries: Vec<_> = panel
            .model()
            .targets()
            .into_iter()
            .map(|row| row.entry.clone())
            .collect();
        if entries.is_empty() {
            return;
        }
        let dir = panel.location().source_path().to_owned();
        if let Some(job) = self.space_job.take() {
            job.cancel();
        }
        let control = dc_core::Control::new();
        self.space_job = Some(control.clone());
        let job = control.clone();
        let task = crate::location::file_task(move || {
            dc_core::calc_statistics(&*source, &dir, &entries, &control)
        });
        self.show_message(tr("Calculating occupied space… (Esc cancels)").into(), cx);
        cx.spawn(async move |this, cx| {
            // Cancelled (Esc, or a newer count) means its result is stale.
            let Ok(stats) = task.await else {
                return;
            };
            if job.is_cancelled() {
                return;
            }
            this.update(cx, |this, cx| {
                this.space_job = None;
                let mut message = trf!(
                    "Files: {}, Dirs: {}, Size: {} ({} bytes)",
                    stats.files,
                    stats.dirs,
                    crate::format::size(stats.size),
                    crate::format::exact_size(stats.size)
                );
                if stats.links > 0 {
                    message.push_str(&format!(", links not followed: {}", stats.links));
                }
                if stats.errors > 0 {
                    message.push_str(&format!(", unreadable: {}", stats.errors));
                }
                this.show_message(message, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Which side a `side=left|right|inactive` parameter names; the
    /// active side without one.
    fn side_param(&self, params: &[String]) -> SideId {
        match actions::param(params, "side") {
            Some("left") => SideId::Left,
            Some("right") => SideId::Right,
            Some("inactive") => self.active.other(),
            _ => self.active,
        }
    }

    /// The top left corner of `side`'s file list: upstream pops its
    /// history and tab menus up there (`umaincommands.pas:3434`).
    pub(crate) fn at_list(&self, side: SideId) -> MenuAt {
        MenuAt::below(self.list_bounds[side as usize].get().origin)
    }

    /// `cm_DirHistory`: the directories visited, most recent first; the
    /// chosen one opens in the active panel.
    fn dir_history_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entries: Vec<PathBuf> = self
            .dir_history
            .iter()
            .take(crate::history::MENU_ENTRIES)
            .cloned()
            .collect();
        if entries.is_empty() {
            return;
        }
        let rows = entries
            .iter()
            .map(|dir| (dir.display().to_string(), String::new()))
            .collect();
        let at = self.at_list(self.active);
        self.open_menu(
            tr("Directory history"),
            rows,
            0,
            Some(at),
            move |this, index, _, cx| {
                let entry = &entries[index];
                let location = match Location::parse_url(&entry.to_string_lossy()) {
                    Ok(remote) => remote,
                    Err(_) => Location::Local(entry.clone()),
                };
                this.update_active(cx, |panel, cx| panel.navigate(location, None, cx));
            },
            window,
            cx,
        );
    }

    /// `cm_ShowTabsList`: the tabs of a side; the chosen one becomes active.
    fn tabs_menu(&mut self, params: &[String], window: &mut Window, cx: &mut Context<Self>) {
        let side = self.side_param(params);
        let s = &self.sides[side as usize];
        let rows = s
            .tabs
            .iter()
            .map(|tab| {
                let panel = tab.panel.read(cx);
                (panel.title(), panel.location().to_string())
            })
            .collect();
        let selected = s.active;
        let at = self.at_list(side);
        self.open_menu(
            tr("Tabs"),
            rows,
            selected,
            Some(at),
            move |this, index, window, cx| this.select_tab(side, index, window, cx),
            window,
            cx,
        );
    }

    /// `cm_ShowCmdLineHistory`: the commands run, most recent first, in a
    /// menu above the command line; the chosen one goes into the command
    /// line to be edited or run.
    fn command_history_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.command_history.is_empty() {
            return;
        }
        let rows = self
            .command_history
            .iter()
            .map(|command| (command.clone(), String::new()))
            .collect();
        let at = MenuAt {
            point: self.command_bounds.get().origin,
            corner: Anchor::BottomLeft,
        };
        self.open_menu(
            tr("Command line history"),
            rows,
            0,
            Some(at),
            move |this, index, window, cx| {
                let Some(command) = this.command_history.get(index).cloned() else {
                    return;
                };
                this.command_line.update(cx, |input, cx| {
                    input.set_value(command, window, cx);
                    input.focus(window, cx);
                });
            },
            window,
            cx,
        );
    }

    // --- drawing ----------------------------------------------------------------

    fn render_side(
        &mut self,
        id: SideId,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme().clone();
        let active_side = self.active == id;
        let side = &self.sides[id as usize];
        let panel = side.panel().clone();
        let location_value = panel.read(cx).location().clone();
        let status = panel.read(cx).status();
        let git = panel.read(cx).repository();
        let git = git.and_then(|repository| repository.read(cx).line());
        let has_own_view = panel.read(cx).has_folder_view(cx);
        self.update_drive_space(id, cx);
        let pane = self.pane_over(id, cx);
        let drive_line = self.render_drive_line(id, &location_value, scale, cx);
        let side = &mut self.sides[id as usize];
        if side.tab_shown != Some(side.active) {
            side.tab_shown = Some(side.active);
            side.tab_scroll.scroll_to_item(side.active);
            side.tab_reveal.set(Some((side.active, 3)));
        }
        let tab_scroll = side.tab_scroll.clone();
        let arrows = tab_scroll.max_offset().x > px(0.0);
        side.tab_arrows.set(arrows);
        let side = &self.sides[id as usize];
        let tab_options = Config::get(cx).settings.folder_tabs;
        let layout = Config::get(cx).settings.layout;

        let drop_bg = theme.list_active_border.opacity(0.25);
        let hovered = crate::style::hovered(&theme);
        let tab_list = div()
            .id(("tab-list", id as usize))
            .flex()
            .flex_row()
            .min_w_0()
            .gap_px()
            .overflow_x_scroll()
            .track_scroll(&tab_scroll)
            // Let go, wherever: files dragged here later must not move it.
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.dragged_tab = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.dragged_tab = None),
            )
            .children(side.tabs.iter().enumerate().map(|(index, tab)| {
                let selected = index == side.active;
                let title = if tab.title.is_empty() {
                    tab.panel.read(cx).title()
                } else {
                    tab.title.clone()
                };
                let title = tab_options.title(&title, tab.lock != dc_config::TabLock::Normal);
                div()
                    .id(("tab", id as usize * 1000 + index))
                    .flex_none()
                    .px_2()
                    .py_px()
                    .max_w(px(180.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .cursor_pointer()
                    .border_1()
                    .border_color(theme.border)
                    .when(selected, |tab| {
                        tab.bg(theme.background)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                    })
                    .when(!selected, |tab| {
                        tab.text_color(theme.muted_foreground)
                            .hover(move |tab| tab.bg(hovered))
                    })
                    .child(title)
                    // Dragged along the row, a tab changes places with the
                    // others.
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, _| {
                            let tab = this.sides[id as usize].tabs.get(index);
                            this.dragged_tab = tab.map(|tab| tab.panel.entity_id());
                        }),
                    )
                    .on_mouse_move(
                        cx.listener(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                            if event.pressed_button == Some(MouseButton::Left) {
                                this.drag_tab(id, index, event.position.x, cx);
                            }
                        }),
                    )
                    // Files dropped on a tab go to its folder.
                    .drag_over::<gpui::ExternalPaths>(move |style, _, _, _| style.bg(drop_bg))
                    .on_drop(
                        cx.listener(move |this, paths: &gpui::ExternalPaths, window, cx| {
                            cx.stop_propagation();
                            let Some(tab) = this.sides[id as usize].tabs.get(index) else {
                                return;
                            };
                            let target = tab.panel.read(cx).location().clone();
                            let dropped = crate::drag::read_drop(window, paths);
                            let modifiers = window.modifiers();
                            this.on_drop(target, dropped, modifiers, window, cx);
                        }),
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Middle,
                        cx.listener(move |this, _, window, cx| {
                            this.close_tab(id, index, window, cx)
                        }),
                    )
                    .on_mouse_up(
                        gpui::MouseButton::Right,
                        cx.listener(move |this, _, window, cx| {
                            this.tab_menu(id, index, window, cx)
                        }),
                    )
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() == 2
                            && tab_options.double_click == dc_config::TabDoubleClick::CloseTab
                        {
                            this.close_tab(id, index, window, cx);
                        } else {
                            this.select_tab(id, index, window, cx);
                        }
                    }))
            }));
        let arrow = |label: &'static str, left: bool, theme: &gpui_component::Theme| {
            let handle = tab_scroll.clone();
            div()
                .id(("tab-arrow", id as usize * 2 + left as usize))
                .flex_none()
                .px_1()
                .cursor_pointer()
                .hover(|b| b.bg(crate::style::hovered(theme)))
                .child(label)
                .on_click(move |_, window, _| {
                    if let Some(ix) = tab_to_reveal(&handle, left) {
                        handle.scroll_to_item(ix);
                        window.refresh();
                    }
                })
        };
        let arrows_cell = side.tab_arrows.clone();
        let reveal = side.tab_reveal.clone();
        let tab_row = div()
            .flex()
            .flex_row()
            .gap_px()
            .child(tab_list)
            // Upstream `TFileViewNotebook.DblClick`: a double click beside
            // the tabs opens a new tab on the current folder.
            .child(
                div()
                    .id(("tab-space", id as usize))
                    .flex_1()
                    .min_w(px(8.0))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() == 2 {
                            let location =
                                this.sides[id as usize].panel().read(cx).location().clone();
                            this.new_tab(id, location, true, window, cx);
                        }
                    })),
            )
            .when(arrows, |row| {
                row.child(arrow("<", true, &theme))
                    .child(arrow(">", false, &theme))
            })
            // After layout: the arrows follow whether the tabs fit.
            .child(
                canvas(
                    move |_, window, _| {
                        if (tab_scroll.max_offset().x > px(0.0)) != arrows_cell.get() {
                            window.refresh();
                        }
                        if let Some((ix, tries)) = reveal.get() {
                            if tries == 0 || tab_fully_shown(&tab_scroll, ix) {
                                reveal.set(None);
                            } else {
                                reveal.set(Some((ix, tries - 1)));
                                tab_scroll.scroll_to_item(ix);
                                window.refresh();
                            }
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_0(),
            );

        let path_font = crate::fonts::font(crate::fonts::Place::PathEdit, cx);
        let status_font = crate::fonts::font(crate::fonts::Place::StatusBar, cx);
        let path_bar = match &side.path_edit {
            Some(input) => path_font
                .apply(div())
                .bg(theme.colors.list)
                .child(Input::new(input).appearance(false))
                .into_any_element(),
            None => {
                let segments = location_value.segments();
                let last = segments.len().saturating_sub(1);
                let look =
                    crate::panel_colors::Look::new(&Config::get(cx).settings.panel_colors, &theme);
                let (path_bg, path_fg) = look.path(active_side);
                let hover = crate::style::hovered(&theme);
                path_font
                    .apply(div())
                    .id(("path", id as usize))
                    .flex()
                    .flex_row()
                    .px_2()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(path_fg.unwrap_or(theme.foreground))
                    .bg(path_bg.unwrap_or(crate::style::path(active_side, &theme)))
                    .children(segments.into_iter().enumerate().map(|(index, (label, target))| {
                        // Upstream `PathLabelClick`: a part of the path goes
                        // there, the cursor on the folder we came from.
                        let separator = index > 0 && !label.is_empty() && index > 1;
                        div()
                            .flex()
                            .flex_row()
                            .when(separator, |part| part.child(target.separator()))
                            .child(
                                div()
                                    .id(("path-part", id as usize * 1000 + index))
                                    .when(index < last, |part| {
                                        part.cursor_pointer().hover(move |part| part.bg(hover)).on_click(
                                            cx.listener(move |this, event: &ClickEvent, window, cx| {
                                                if event.click_count() == 1 {
                                                    this.go_to_segment(id, target.clone(), window, cx);
                                                }
                                            }),
                                        )
                                    })
                                    .child(label),
                            )
                    }))
                    .child(div().flex_1())
                    // The folder has a view of its own (ADR-000100).
                    .when(has_own_view, |bar| {
                        let panel = panel.clone();
                        bar.child(
                            div()
                                .id(("reset-view", id as usize))
                                .px_1()
                                .cursor_pointer()
                                .hover(move |button| button.bg(hover))
                                .child("\u{21ba}")
                                .tooltip(|window, cx| {
                                    Tooltip::new(
                                        tr("This folder has its own sorting and view. Click to reset."),
                                    )
                                    .build(window, cx)
                                })
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    panel.update(cx, |panel, cx| panel.reset_folder_view(false, cx));
                                }),
                        )
                    })
                    // Upstream: right click edits the path, double click
                    // shows the directory hotlist (`gDblClickEditPath`
                    // off, the default).
                    // On release: the input that replaces the bar would
                    // otherwise get the release and open its own menu.
                    .on_mouse_up(
                        MouseButton::Right,
                        cx.listener(move |this, _: &gpui::MouseUpEvent, window, cx| {
                            this.edit_path(id, window, cx)
                        }),
                    )
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() == 2 {
                            this.activate_side(id, window, cx);
                            this.hotlist_menu(None, window, cx);
                        } else {
                            this.activate_side(id, window, cx);
                        }
                    }))
                    .into_any_element()
            }
        };

        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .when(layout.drive_bar && layout.two_drive_bars, |side| {
                side.child(self.render_drive_bar(id, scale, cx))
            })
            .child(drive_line)
            .when(
                layout.tabs && (side.tabs.len() > 1 || tab_options.always_visible),
                |side| side.child(tab_row),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .border_1()
                    .border_color(crate::style::frame(&theme))
                    .when(layout.path_bar && pane.is_none(), |files| {
                        files.child(path_bar)
                    })
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .map(|place| match &pane {
                                Some(pane) => place.child(pane.clone()),
                                None => place.child(panel),
                            })
                            .child(bounds_probe(&self.list_bounds[id as usize])),
                    ),
            )
            .when(layout.status_bar && pane.is_none(), |side| {
                side.child(
                    status_font
                        .apply(div())
                        .px_2()
                        .text_color(theme.muted_foreground)
                        .flex()
                        .flex_row()
                        .gap_2()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(div().flex_1().min_w_0().overflow_hidden().child(status))
                        // The repository's branch, or what is wrong with it.
                        .children(git.map(|line| {
                            div()
                                .id(("git-line", id as usize))
                                .max_w(gpui::relative(0.5))
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(line)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.git_line_clicked(id, window, cx)
                                }))
                        })),
                )
            })
    }

    fn go_to_segment(
        &mut self,
        id: SideId,
        target: Location,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = self.sides[id as usize].panel().clone();
        let current = panel.read(cx).location().clone();
        // The child of `target` on the way to where we are.
        let mut focus = None;
        let mut walk = current;
        while let Some((parent, name)) = walk.parent() {
            if parent == target {
                focus = Some(name);
                break;
            }
            walk = parent;
        }
        panel.update(cx, |panel, cx| panel.navigate(target, focus, cx));
        self.activate_side(id, window, cx);
    }

    pub(crate) fn edit_path(&mut self, id: SideId, window: &mut Window, cx: &mut Context<Self>) {
        self.set_active_side(id, cx);
        let location = self.sides[id as usize]
            .panel()
            .read(cx)
            .location()
            .to_string();
        let input = cx.new(|cx| InputState::new(window, cx));
        input.update(cx, |input, cx| {
            input.set_value(location, window, cx);
            // Upstream selects the whole path, ready to be typed over.
            input.select_all(window, cx);
            input.focus(window, cx);
        });
        let subscription = cx.subscribe_in(
            &input,
            window,
            move |this: &mut Self, input, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let text = input.read(cx).value().to_string();
                    let panel = this.sides[id as usize].panel().clone();
                    this.sides[id as usize].path_edit = None;
                    this.go_to_text(panel, text, None, cx);
                    this.activate_side(id, window, cx);
                }
                InputEvent::Blur => {
                    this.sides[id as usize].path_edit = None;
                    cx.notify();
                }
                _ => {}
            },
        );
        self._subscriptions.push(subscription);
        self.sides[id as usize].path_edit = Some(input);
        cx.notify();
    }

    fn render_function_keys(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme().clone();
        let font = crate::fonts::font(crate::fonts::Place::FunctionButtons, cx);
        let button = |label: &'static str, action: Box<dyn gpui::Action>| {
            div()
                .id(label)
                .border_r_1()
                .border_color(crate::style::frame(&theme))
                .flex_1()
                .flex()
                .justify_center()
                .hover(|b| b.bg(crate::style::hovered(&theme)))
                .cursor_pointer()
                // Translations may be longer than the button.
                .overflow_hidden()
                .child(div().truncate().child(label))
                .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
        };
        font.apply(div())
            .flex()
            .flex_row()
            .border_t_1()
            .border_color(crate::style::frame(&theme))
            .child(button(tr("F3 View"), Box::<cm_View>::default()))
            .child(button(tr("F4 Edit"), Box::<cm_Edit>::default()))
            .child(button(tr("F5 Copy"), Box::<cm_Copy>::default()))
            .child(button(tr("F6 Move"), Box::<cm_Rename>::default()))
            .child(button(tr("F7 New folder"), Box::<cm_MakeDir>::default()))
            .child(button(tr("F8 Delete"), Box::<cm_Delete>::default()))
            .child(button(tr("F9 Terminal"), Box::<cm_RunTerm>::default()))
            .child(button(tr("Alt+X Exit"), Box::<cm_Exit>::default()))
    }
}

impl Workspace {
    /// The two panels with the divider between them (upstream
    /// `MainSplitter`): it can be dragged, and a double click puts it in the
    /// middle.
    fn render_panels(
        &self,
        left: gpui::AnyElement,
        right: gpui::AnyElement,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let layout = Config::get(cx).settings.layout;
        let across = layout.horizontal_panels;
        let first = f32::from(layout.splitter.min(1000)) / 1000.0;
        let part = |share: f32, panel: gpui::AnyElement| {
            div()
                .flex()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .flex_shrink(1.0)
                .flex_basis(gpui::relative(share))
                .child(panel)
        };
        let hover = cx.theme().border;
        let divider = div()
            .id("panel-divider")
            .flex_none()
            .map(|line| match across {
                true => line.h(px(5.0)).cursor_row_resize(),
                false => line.w(px(5.0)).cursor_col_resize(),
            })
            .hover(move |line| line.bg(hover))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if event.click_count == 2 {
                        this.splitting = false;
                        this.set_splitter(500, true, cx);
                    } else {
                        this.splitting = true;
                    }
                }),
            );
        let end = cx.listener(|this, _: &gpui::MouseUpEvent, _, cx| this.end_splitting(cx));
        let end_outside = cx.listener(|this, _: &gpui::MouseUpEvent, _, cx| this.end_splitting(cx));
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .map(|row| match across {
                true => row.flex_col(),
                false => row.flex_row(),
            })
            .p_1()
            .child(part(first, left))
            .child(divider)
            .child(part(1.0 - first, right))
            .child(bounds_probe(&self.panels_bounds))
            .when(self.splitting, |row| {
                row.on_mouse_move(
                    cx.listener(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                        if event.pressed_button != Some(MouseButton::Left) {
                            return this.end_splitting(cx);
                        }
                        let room = this.panels_bounds.get();
                        let share = match across {
                            true => (event.position.y - room.top()) / room.size.height,
                            false => (event.position.x - room.left()) / room.size.width,
                        };
                        // Both panels stay in sight.
                        let permille = (share.clamp(0.1, 0.9) * 1000.0) as u16;
                        this.set_splitter(permille, false, cx);
                    }),
                )
                .on_mouse_up(MouseButton::Left, end)
                .on_mouse_up_out(MouseButton::Left, end_outside)
            })
    }

    /// The panels, with the folder tree on their left when it is shown.
    fn render_with_tree(
        &mut self,
        left: gpui::AnyElement,
        right: gpui::AnyElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let layout = Config::get(cx).settings.layout;
        let panels = self.render_panels(left, right, cx);
        if !layout.folder_tree {
            return panels.into_any_element();
        }
        let tree = self.tree_view(window, cx);
        let location = self.active_panel().read(cx).location().clone();
        if let Some(dir) = crate::folder_tree::place(&location) {
            tree.update(cx, |tree, cx| tree.show(dir, cx));
        }
        let hover = cx.theme().border;
        let border = crate::style::frame(cx.theme());
        let edge = div()
            .id("tree-edge")
            .flex_none()
            .w(px(5.0))
            .cursor_col_resize()
            .hover(move |line| line.bg(hover))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.sizing_tree = true;
                    cx.notify();
                }),
            );
        let end = cx.listener(|this, _: &gpui::MouseUpEvent, _, cx| this.end_sizing_tree(cx));
        let end_outside =
            cx.listener(|this, _: &gpui::MouseUpEvent, _, cx| this.end_sizing_tree(cx));
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .child(
                div()
                    .flex_none()
                    .w(px(f32::from(layout.tree_width)))
                    .max_w(gpui::relative(0.5))
                    .py_1()
                    .pl_1()
                    .child(
                        div()
                            .relative()
                            .size_full()
                            .overflow_hidden()
                            .border_1()
                            .border_color(border)
                            .child(tree),
                    ),
            )
            .child(edge)
            .child(div().flex().flex_1().min_w_0().min_h_0().child(panels))
            .when(self.sizing_tree, |row| {
                row.on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                    if event.pressed_button != Some(MouseButton::Left) {
                        return this.end_sizing_tree(cx);
                    }
                    let width = f32::from(event.position.x).clamp(80.0, 2000.0) as u16;
                    cx.global_mut::<Config>().settings.layout.tree_width = width;
                    cx.notify();
                }))
                .on_mouse_up(MouseButton::Left, end)
                .on_mouse_up_out(MouseButton::Left, end_outside)
            })
            .into_any_element()
    }

    fn end_sizing_tree(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.sizing_tree) {
            self.save_settings(cx);
            cx.notify();
        }
    }

    /// The folder tree, made when it is first shown.
    fn tree_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<FolderTree> {
        if let Some(tree) = &self.tree {
            return tree.clone();
        }
        let tree = cx.new(FolderTree::new);
        self._subscriptions.push(
            cx.subscribe_in(&tree, window, |this, _, event, window, cx| {
                this.on_tree_event(event, window, cx)
            }),
        );
        self.tree = Some(tree.clone());
        tree
    }

    /// `cm_TreeView`: shows or hides the folder tree.
    pub(crate) fn toggle_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let layout = &mut cx.global_mut::<Config>().settings.layout;
        layout.folder_tree = !layout.folder_tree;
        if !layout.folder_tree && self.tree_focused(window, cx) {
            self.focus_active(window, cx);
        }
        self.save_settings(cx);
        cx.notify();
    }

    fn tree_focused(&self, window: &Window, cx: &App) -> bool {
        (self.tree.as_ref()).is_some_and(|tree| tree.focus_handle(cx).is_focused(window))
    }

    /// `cm_FocusTreeView`: between the panel and the tree, if it is shown.
    pub(crate) fn focus_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !Config::get(cx).settings.layout.folder_tree {
            return;
        }
        if self.tree_focused(window, cx) {
            return self.focus_active(window, cx);
        }
        let focus = self.tree_view(window, cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    fn end_splitting(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.splitting) {
            let place = Config::get(cx).settings.layout.splitter;
            self.set_splitter(place, true, cx);
        }
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let scale = window.scale_factor();
        let left = self.render_side(SideId::Left, scale, cx);
        let right = self.render_side(SideId::Right, scale, cx);
        let dir = self.active_panel().read(cx).location().to_string();
        let message = self.message.clone();
        let dialog = self.render_dialog(scale, cx);
        let operations = self.render_operations(cx);
        // The system title bar (or ours) shows the active directory
        // (upstream `gShowCurDirTitleBar`).
        let title = match Config::get(cx).settings.misc.path_in_title {
            true => format!("{dir} — RR Commander"),
            false => crate::APP_NAME.to_owned(),
        };
        if self.window_title != title {
            window.set_window_title(&title);
            self.window_title = title.clone();
        }
        let own_title_bar = crate::chrome::own_title_bar(window);
        let toolbar = self.render_toolbar(window, cx);
        let git_bar = self.render_git_bar(window, cx);
        let layout = Config::get(cx).settings.layout;
        // The strip stays where it is the only progress shown.
        let operations = operations.filter(|_| {
            layout.operations_panel
                || Config::get(cx).settings.file_operations.progress_kind
                    == dc_config::ProgressKind::OperationsPanel
        });
        let root = div()
            .id("workspace")
            .when(self.panel_preview_open(), |root| {
                root.capture_any_mouse_down(cx.listener(|this, _, _, cx| {
                    this.preview_loses_focus(cx);
                }))
            })
            .key_context(WORKSPACE)
            .track_focus(&self.focus)
            .on_action(cx.listener(
                |this, action: &crate::main_menu_bar::OpenMainMenu, window, cx| {
                    // The menu reads the workspace for its check marks:
                    // open it once this update is over.
                    let key = action.key.clone();
                    let bar = this.menu_bar.clone();
                    window.defer(cx, move |window, cx| {
                        bar.update(cx, |bar, cx| bar.open_by_key(&key, window, cx));
                    });
                },
            ))
            // The menu titles underline their mnemonics while Alt is held.
            .on_modifiers_changed(cx.listener(|this, _: &gpui::ModifiersChangedEvent, _, cx| {
                this.menu_bar.update(cx, |_, cx| cx.notify());
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(crate::style::bar(&theme))
            .text_color(theme.foreground)
            .text_size(px(13.0))
            // Navigation
            .on_action(cx.listener(|this, action: &cm_PackFiles, window, cx| {
                this.pack_dialog(&action.params, window, cx)
            }))
            .on_action(cx.listener(|this, action: &cm_ExtractFiles, window, cx| {
                this.extract_dialog(&action.params, window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_TestArchive, window, cx| {
                this.test_archives(true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_Wipe, window, cx| this.wipe_dialog(window, cx)))
            .on_action(cx.listener(|this, action: &cm_SymLink, window, cx| {
                this.link_dialog(dc_vfs_local::LinkKind::Symbolic, &action.params, window, cx)
            }))
            .on_action(cx.listener(|this, action: &cm_HardLink, window, cx| {
                this.link_dialog(dc_vfs_local::LinkKind::Hard, &action.params, window, cx)
            }))
            .on_action(
                cx.listener(|this, a: &cm_Search, window, cx| {
                    this.open_find(&a.params, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &cm_Options, window, cx| this.open_options(window, cx)),
            )
            .on_action(cx.listener(|this, _: &cm_NetworkConnect, window, cx| {
                this.open_network_window(window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_NetworkQuickConnect, window, cx| {
                this.quick_connect(window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_NetworkDisconnect, _, cx| this.disconnect(cx)))
            .on_action(
                cx.listener(|this, action: &cm_OpenVirtualFileSystemList, _, cx| {
                    this.open_plugin_list(&action.params, cx)
                }),
            )
            .on_action(
                cx.listener(|this, action: &cm_LoadFavoriteTabs, window, cx| {
                    this.load_favorite_tabs(&action.params, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &cm_SaveFavoriteTabs, window, cx| {
                this.save_favorite_tabs(window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_ResaveFavoriteTabs, window, cx| {
                this.resave_last_favorite(window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_ReloadFavoriteTabs, window, cx| {
                this.reload_favorite_tabs(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &cm_PreviousFavoriteTabs, window, cx| {
                    this.step_favorite_tabs(true, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &cm_NextFavoriteTabs, window, cx| {
                this.step_favorite_tabs(false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_ConfigFavoriteTabs, window, cx| {
                this.open_favorites_editor(None, window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_ConfigToolbars, window, cx| {
                this.open_toolbar_editor(None, window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_ConfigPlugins, window, cx| {
                this.open_plugins_editor(window, cx);
            }))
            .on_action(cx.listener(|this, action: &cm_AddPlugin, window, cx| {
                this.add_plugin(&action.params, window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_MultiRename, window, cx| {
                this.open_multi_rename(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &cm_EditComment, window, cx| this.edit_comment(window, cx)),
            )
            .on_action(cx.listener(|this, _: &cm_FileProperties, window, cx| {
                this.open_properties(window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_FlatView, _, cx| {
                this.update_active(cx, |panel, cx| panel.toggle_flat(cx))
            }))
            .on_action(cx.listener(|this, _: &cm_ResetFolderView, _, cx| {
                this.update_active(cx, |panel, cx| panel.reset_folder_view(false, cx))
            }))
            .on_action(cx.listener(|this, _: &cm_ResetFolderViewTree, _, cx| {
                this.update_active(cx, |panel, cx| panel.reset_folder_view(true, cx))
            }))
            .on_action(cx.listener(|this, _: &cm_CountDirContent, _, cx| {
                this.update_active(cx, |panel, cx| panel.count_dir_content(cx))
            }))
            .on_action(cx.listener(|this, _: &cm_CalculateSpace, _, cx| this.calculate_space(cx)))
            .on_action(cx.listener(|this, _: &cm_ChangeDirToParent, _, cx| {
                this.update_active(cx, |panel, cx| panel.go_parent(cx))
            }))
            .on_action(cx.listener(|this, _: &cm_ChangeDirToRoot, _, cx| {
                this.update_active(cx, |panel, cx| panel.go_root(cx))
            }))
            .on_action(cx.listener(|this, _: &cm_ChangeDirToHome, _, cx| {
                if let Some(home) = home_dir() {
                    this.update_active(cx, |panel, cx| {
                        panel.navigate(Location::Local(home), None, cx)
                    })
                }
            }))
            .on_action(cx.listener(|this, _: &cm_Refresh, _, cx| {
                this.update_active(cx, |panel, cx| panel.refresh(cx))
            }))
            .on_action(cx.listener(|this, _: &cm_ViewHistoryPrev, _, cx| {
                this.update_active(cx, |panel, cx| panel.history_back(cx))
            }))
            .on_action(cx.listener(|this, _: &cm_ViewHistoryNext, _, cx| {
                this.update_active(cx, |panel, cx| panel.history_forward(cx))
            }))
            .on_action(cx.listener(|this, _: &cm_OpenArchive, _, cx| {
                this.update_active(cx, |panel, cx| panel.open_archive(cx))
            }))
            .on_action(cx.listener(|this, _: &cm_Open, _, cx| {
                this.update_active(cx, |panel, cx| panel.activate(cx))
            }))
            .on_action(cx.listener(|this, _: &cm_TargetEqualSource, _, cx| {
                let location = this.active_panel().read(cx).location().clone();
                let other = this.other_panel().clone();
                other.update(cx, |panel, cx| panel.navigate(location, None, cx));
            }))
            .on_action(cx.listener(|this, _: &cm_Exchange, window, cx| {
                let [left, right] = &mut this.sides;
                std::mem::swap(left, right);
                let side = this.active.other();
                this.activate_side(side, window, cx);
            }))
            .on_action(cx.listener(|this, _: &cm_TransferLeft, window, cx| {
                this.transfer(SideId::Left, window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_TransferRight, window, cx| {
                this.transfer(SideId::Right, window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_QuickSearch, _, cx| {
                this.update_active(cx, |panel, cx| panel.start_quick(false, cx))
            }))
            .on_action(cx.listener(|this, _: &cm_QuickFilter, _, cx| {
                this.update_active(cx, |panel, cx| panel.start_quick(true, cx))
            }))
            .on_action(cx.listener(|this, _: &cm_ShowSysFiles, _, cx| {
                let show = !Config::get(cx).show_hidden;
                cx.global_mut::<Config>().show_hidden = show;
                for side in &this.sides {
                    for tab in &side.tabs {
                        tab.panel.update(cx, |panel, cx| {
                            panel.update_model(cx, |model| model.set_show_hidden(show))
                        });
                    }
                }
                cx.notify();
            }))
            // Tabs
            .on_action(cx.listener(|this, _: &cm_NewTab, window, cx| {
                let location = this.active_panel().read(cx).location().clone();
                let side = this.active;
                this.new_tab(side, location, true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &cm_CloseTab, window, cx| {
                let side = this.active;
                let index = this.sides[side as usize].active;
                this.close_tab(side, index, window, cx);
            }))
            .on_action(cx.listener(|this, _: &cm_NextTab, window, cx| {
                let side = this.active;
                let s = &this.sides[side as usize];
                let next = (s.active + 1) % s.tabs.len();
                this.select_tab(side, next, window, cx);
            }))
            .on_action(cx.listener(|this, _: &cm_PrevTab, window, cx| {
                let side = this.active;
                let s = &this.sides[side as usize];
                let prev = (s.active + s.tabs.len() - 1) % s.tabs.len();
                this.select_tab(side, prev, window, cx);
            }))
            .on_action(
                cx.listener(|this, action: &cm_ActivateTabByIndex, window, cx| {
                    let side = this.side_param(&action.params);
                    let count = this.sides[side as usize].tabs.len();
                    let index = actions::param(&action.params, "index")
                        .and_then(|i| i.parse::<isize>().ok())
                        .unwrap_or(1);
                    let index = if index < 0 {
                        count - 1
                    } else {
                        (index as usize).saturating_sub(1)
                    };
                    this.select_tab(side, index, window, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &cm_OpenDirInNewTab, window, cx| {
                let panel = this.active_panel().read(cx);
                let location = panel.location().clone();
                let target = match panel.model().cursor_row() {
                    Some(row) if row.entry.is_dir_like() => location.child(&row.entry.name),
                    _ => location,
                };
                let side = this.active;
                // Upstream opens it in the background by default.
                this.new_tab(side, target, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &cm_ToggleLockTab, _, cx| {
                // Upstream: Normal ↔ Locked.
                let lock = if this.active_tab_lock() == dc_config::TabLock::Normal {
                    dc_config::TabLock::Locked
                } else {
                    dc_config::TabLock::Normal
                };
                this.set_tab_option(lock, false, &[], cx);
            }))
            .on_action(cx.listener(|this, _: &cm_SetTabOptionNormal, _, cx| {
                this.set_tab_option(dc_config::TabLock::Normal, false, &[], cx)
            }))
            .on_action(cx.listener(|this, _: &cm_SetTabOptionPathLocked, _, cx| {
                this.set_tab_option(dc_config::TabLock::Locked, false, &[], cx)
            }))
            .on_action(cx.listener(|this, _: &cm_SetTabOptionPathResets, _, cx| {
                this.set_tab_option(dc_config::TabLock::Resets, false, &[], cx)
            }))
            .on_action(cx.listener(|this, _: &cm_SetTabOptionDirsInNewTab, _, cx| {
                this.set_tab_option(dc_config::TabLock::DirsInNewTab, false, &[], cx)
            }))
            .on_action(cx.listener(|this, a: &cm_SetAllTabsOptionNormal, _, cx| {
                this.set_tab_option(dc_config::TabLock::Normal, true, &a.params, cx)
            }))
            .on_action(
                cx.listener(|this, a: &cm_SetAllTabsOptionPathLocked, _, cx| {
                    this.set_tab_option(dc_config::TabLock::Locked, true, &a.params, cx)
                }),
            )
            .on_action(
                cx.listener(|this, a: &cm_SetAllTabsOptionPathResets, _, cx| {
                    this.set_tab_option(dc_config::TabLock::Resets, true, &a.params, cx)
                }),
            )
            .on_action(
                cx.listener(|this, a: &cm_SetAllTabsOptionDirsInNewTab, _, cx| {
                    this.set_tab_option(dc_config::TabLock::DirsInNewTab, true, &a.params, cx)
                }),
            )
            // Sorting
            .on_action(cx.listener(|this, _: &cm_SortByName, _, cx| {
                this.update_active(cx, |panel, cx| panel.sort_by(SortColumn::Name, cx))
            }))
            .on_action(cx.listener(|this, _: &cm_SortByExt, _, cx| {
                this.update_active(cx, |panel, cx| panel.sort_by(SortColumn::Ext, cx))
            }))
            .on_action(cx.listener(|this, _: &cm_SortBySize, _, cx| {
                this.update_active(cx, |panel, cx| panel.sort_by(SortColumn::Size, cx))
            }))
            .on_action(cx.listener(|this, _: &cm_SortByDate, _, cx| {
                this.update_active(cx, |panel, cx| panel.sort_by(SortColumn::Modified, cx))
            }))
            .on_action(cx.listener(|this, _: &cm_SortByAttr, _, cx| {
                this.update_active(cx, |panel, cx| panel.sort_by(SortColumn::Attributes, cx))
            }))
            .on_action(cx.listener(|this, _: &cm_ReverseOrder, _, cx| {
                this.update_active(cx, |panel, cx| {
                    let mut sort = panel.model().sort();
                    sort.descending = !sort.descending;
                    panel.choose_sort(sort, cx)
                })
            }))
            // Selection
            .on_action(cx.listener(|this, action: &cm_MarkPlus, window, cx| {
                this.mark(true, &action.params, window, cx)
            }))
            .on_action(cx.listener(|this, action: &cm_MarkMinus, window, cx| {
                this.mark(false, &action.params, window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_MarkMarkAll, _, cx| {
                this.update_active(cx, |panel, cx| panel.update_model(cx, |m| m.select_all()))
            }))
            .on_action(cx.listener(|this, _: &cm_MarkUnmarkAll, _, cx| {
                this.update_active(cx, |panel, cx| {
                    panel.update_model(cx, |m| m.clear_selection())
                })
            }))
            .on_action(cx.listener(|this, _: &cm_MarkInvert, _, cx| {
                this.update_active(cx, |panel, cx| {
                    panel.update_model(cx, |m| m.invert_selection())
                })
            }))
            .on_action(cx.listener(|this, _: &cm_MarkCurrentExtension, _, cx| {
                this.update_active(cx, |panel, cx| {
                    panel.update_model(cx, |m| m.select_cursor_extension(true))
                })
            }))
            .on_action(cx.listener(|this, _: &cm_UnmarkCurrentExtension, _, cx| {
                this.update_active(cx, |panel, cx| {
                    panel.update_model(cx, |m| m.select_cursor_extension(false))
                })
            }))
            // Command line
            .on_action(cx.listener(|this, _: &cm_FocusCmdLine, window, cx| {
                this.command_line
                    .update(cx, |input, cx| input.focus(window, cx));
            }))
            .on_action(
                cx.listener(|this, _: &cm_AddFilenameToCmdLine, window, cx| {
                    let name = this
                        .active_panel()
                        .read(cx)
                        .model()
                        .cursor_row()
                        .map(|r| quote(&r.name));
                    if let Some(name) = name {
                        this.append_to_command_line(&name, window, cx);
                    }
                }),
            )
            .on_action(cx.listener(|this, _: &cm_AddPathToCmdLine, window, cx| {
                let dir = this.active_panel().read(cx).location().to_string();
                this.append_to_command_line(&quote(&dir), window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &cm_AddPathAndFilenameToCmdLine, window, cx| {
                    let panel = this.active_panel().read(cx);
                    let full = panel.model().cursor_row().map(|row| {
                        quote(
                            &panel
                                .location()
                                .entry_path(&row.entry.name)
                                .display()
                                .to_string(),
                        )
                    });
                    if let Some(full) = full {
                        this.append_to_command_line(&full, window, cx);
                    }
                }),
            )
            .on_action(
                cx.listener(|this, _: &cm_CopyNamesToClip, _, cx| {
                    this.names_to_clipboard(false, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &cm_CopyFullNamesToClip, _, cx| {
                this.names_to_clipboard(true, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_CopyFileDetailsToClip, _, cx| {
                match this.active_panel().read(cx).column_texts(cx) {
                    Some(lines) if !lines.is_empty() => {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(lines.join("\n")));
                    }
                    Some(_) => {}
                    // Never half of them without a word.
                    None => {
                        this.active_panel()
                            .update(cx, |panel, cx| panel.want_selected_values(cx));
                        let message = tr("Still reading plugin columns: try again in a moment");
                        this.show_message(message.into(), cx);
                    }
                }
            }))
            .on_action(cx.listener(|this, action: &cm_ColumnsView, _, cx| {
                this.columns_view(this.active, &action.params, cx)
            }))
            .on_action(cx.listener(|this, action: &cm_LeftColumnsView, _, cx| {
                this.columns_view(SideId::Left, &action.params, cx)
            }))
            .on_action(cx.listener(|this, action: &cm_RightColumnsView, _, cx| {
                this.columns_view(SideId::Right, &action.params, cx)
            }))
            .on_action(
                cx.listener(|this, _: &cm_BriefView, _, cx| this.brief_view(this.active, cx)),
            )
            .on_action(
                cx.listener(|this, _: &cm_LeftBriefView, _, cx| this.brief_view(SideId::Left, cx)),
            )
            .on_action(
                cx.listener(|this, _: &cm_RightBriefView, _, cx| {
                    this.brief_view(SideId::Right, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &cm_ThumbnailsView, _, cx| {
                this.thumbnails_view(this.active, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_LeftThumbView, _, cx| {
                this.thumbnails_view(SideId::Left, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_RightThumbView, _, cx| {
                this.thumbnails_view(SideId::Right, cx)
            }))
            .on_action(cx.listener(|this, action: &cm_CompareContents, _, cx| {
                this.compare_contents(&action.params, cx)
            }))
            .on_action(cx.listener(|this, action: &cm_CompareDirectories, _, cx| {
                this.compare_directories(&action.params, cx)
            }))
            .on_action(
                cx.listener(|this, _: &cm_SyncDirs, window, cx| this.open_sync_dirs(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &cm_SyncChangeDir, _, cx| this.toggle_sync_change_dir(cx)),
            )
            .on_action(cx.listener(|this, action: &cm_ExecuteScript, window, cx| {
                this.execute_script(&action.params, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &cm_RunTerm, window, cx| this.run_terminal(window, cx)),
            )
            .on_action(cx.listener(|this, _: &cm_Exit, window, cx| {
                if this.may_exit(window, cx) {
                    cx.quit();
                }
            }))
            // Files
            .on_action(
                cx.listener(|this, _: &cm_View, window, cx| this.view_or_edit(false, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &cm_Edit, window, cx| this.view_or_edit(true, window, cx)),
            )
            .on_action(cx.listener(|this, _: &cm_Copy, window, cx| {
                this.transfer_dialog(Transfer::Copy, window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_Rename, window, cx| {
                this.transfer_dialog(Transfer::Move, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &cm_CopySamePanel, window, cx| {
                    this.copy_in_place(window, cx)
                }),
            )
            .on_action(cx.listener(|this, action: &cm_RenameOnly, window, cx| {
                if this.refuses_changes(cx) {
                    return;
                }
                let with_ext = !matches!(
                    crate::actions::param(&action.params, "extension"),
                    Some("0" | "false" | "off" | "no")
                );
                let panel = this.active_panel().clone();
                panel.update(cx, |panel, cx| panel.rename_cursor(with_ext, window, cx))
            }))
            .on_action(
                cx.listener(|this, _: &cm_MakeDir, window, cx| this.make_dir_dialog(window, cx)),
            )
            .on_action(cx.listener(|this, action: &cm_Delete, window, cx| {
                this.delete_dialog(&action.params, window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_LeftOpenDrives, window, cx| {
                this.drive_list(SideId::Left, window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_RightOpenDrives, window, cx| {
                this.drive_list(SideId::Right, window, cx)
            }))
            .on_action(
                cx.listener(|this, action: &cm_OpenDriveByIndex, window, cx| {
                    let index = actions::param(&action.params, "index")
                        .and_then(|i| i.parse::<usize>().ok())
                        .unwrap_or(1);
                    let side = this.active;
                    this.open_drive(side, index.saturating_sub(1), window, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &cm_DirHotList, window, cx| {
                this.hotlist_menu(None, window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_ConfigDirHotList, window, cx| {
                this.work_with_hotlist(&["action=config".to_owned()], window, cx)
            }))
            .on_action(
                cx.listener(|this, action: &cm_WorkWithDirectoryHotlist, window, cx| {
                    this.work_with_hotlist(&action.params, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &cm_DirHistory, window, cx| {
                    this.dir_history_menu(window, cx)
                }),
            )
            .on_action(cx.listener(|this, action: &cm_ShowTabsList, window, cx| {
                this.tabs_menu(&action.params, window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_ShowCmdLineHistory, window, cx| {
                this.command_history_menu(window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_ContextMenu, window, cx| {
                this.context_menu(None, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &cm_CopyToClipboard, _, cx| {
                    this.files_to_clipboard(false, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &cm_CutToClipboard, _, cx| this.files_to_clipboard(true, cx)),
            )
            .on_action(cx.listener(|this, _: &cm_PasteFromClipboard, window, cx| {
                this.paste_files(window, cx)
            }))
            .on_action(cx.listener(|this, _: &cm_OperationsViewer, _, cx| {
                this.operations.show_queue = !this.operations.show_queue;
                cx.notify();
            }))
            .on_action(
                cx.listener(|this, _: &crate::actions::panel::Cancel, _, cx| {
                    if let Some(job) = this.space_job.take() {
                        job.cancel();
                    }
                    this.message = None;
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                // Esc anywhere outside a panel (command line, path bar) goes
                // back to the panel.
                if event.keystroke.key == "escape" {
                    if this.dialog.is_some() {
                        this.cancel_dialog(window, cx);
                    } else {
                        for id in [SideId::Left, SideId::Right] {
                            this.sides[id as usize].path_edit = None;
                        }
                        this.focus_active(window, cx);
                    }
                }
            }))
            // GNOME on Wayland draws no frames: our own title bar, with
            // move, maximize (double click), the window menu (right click)
            // and the buttons. The close button goes through `cm_Exit`.
            .when(own_title_bar, |ws| {
                ws.child(
                    TitleBar::new()
                        .bg(crate::style::bar(&theme))
                        .on_close_window(|_, window, cx| {
                            window.dispatch_action(Box::new(cm_Exit::default()), cx)
                        })
                        .child(
                            div()
                                .flex_1()
                                .text_center()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(title),
                        ),
                )
            })
            // The main menu on its own row under the title bar, as on a
            // usual Linux/Windows window.
            .when(crate::chrome::MENU_IN_WINDOW && layout.main_menu, |ws| {
                ws.child(
                    div()
                        .h(px(28.0))
                        .px_1()
                        .flex_none()
                        .child(self.menu_bar.clone()),
                )
            })
            .children(toolbar)
            .children(git_bar)
            // Upstream without `DriveBar2`: one bar, for the active panel.
            .when(layout.drive_bar && !layout.two_drive_bars, |ws| {
                ws.child(self.render_drive_bar(self.active, scale, cx))
            })
            .child(self.render_with_tree(
                left.into_any_element(),
                right.into_any_element(),
                window,
                cx,
            ))
            .when_some(message, |ws, message| {
                ws.child(
                    div()
                        .id("message")
                        .px_2()
                        .bg(theme.warning)
                        // On yellow in both styles.
                        .text_color(gpui::black())
                        .child(message)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.message = None;
                            cx.notify();
                        })),
                )
            })
            .when(layout.command_line, |ws| {
                ws.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .px_1()
                        .map(|line| {
                            crate::fonts::font(crate::fonts::Place::PathEdit, cx).apply(line)
                        })
                        .child(
                            div()
                                .max_w(px(400.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(format!("{dir}{}", if cfg!(windows) { ">" } else { "$" })),
                        )
                        .child(
                            div()
                                .relative()
                                .flex_1()
                                .rounded_sm()
                                .border_1()
                                .border_color(crate::style::frame(&theme))
                                .bg(theme.colors.list)
                                .child(Input::new(&self.command_line).appearance(false))
                                .child(bounds_probe(&self.command_bounds)),
                        ),
                )
            })
            .children(operations)
            .when(layout.function_keys, |ws| {
                ws.child(self.render_function_keys(cx))
            })
            .children(dialog);
        Self::more_commands(root, cx)
    }
}

/// How often the open tabs are compared with the saved ones.
const SAVE_TABS_EVERY: std::time::Duration = std::time::Duration::from_secs(5);

/// Writes the open tabs; one writer at a time.
fn write_tabs(open: &dc_config::OpenTabs, file: &std::path::Path) {
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(err) = open.save(file) {
        tracing::warn!("open tabs not saved: {err}");
    }
}

fn write_histories(lists: &dc_config::Histories, file: &std::path::Path) {
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(err) = lists.save(file) {
        tracing::warn!("histories not saved: {err}");
    }
}

/// An invisible element covering its parent that stores the parent's
/// bounds in `cell` each frame.
/// Whether tab `ix` of the tab row is wholly visible (or not laid out).
fn tab_fully_shown(handle: &ScrollHandle, ix: usize) -> bool {
    let view = handle.bounds();
    let offset = handle.offset().x;
    let slack = px(1.0);
    handle.bounds_for_item(ix).is_none_or(|b| {
        b.left() + offset >= view.left() - slack && b.right() + offset <= view.right() + slack
    })
}

/// The tab an arrow of the tab row brings into view: the last one cut
/// off on the left, or the first one cut off on the right.
fn tab_to_reveal(handle: &ScrollHandle, left: bool) -> Option<usize> {
    let view = handle.bounds();
    // Child bounds are laid out unscrolled; the offset moves them.
    let offset = handle.offset().x;
    let slack = px(1.0);
    let mut tabs =
        (0..handle.children_count()).filter_map(|ix| Some((ix, handle.bounds_for_item(ix)?)));
    if left {
        tabs.rfind(|(_, b)| b.left() + offset < view.left() - slack)
            .map(|(ix, _)| ix)
    } else {
        tabs.find(|(_, b)| b.right() + offset > view.right() + slack)
            .map(|(ix, _)| ix)
    }
}

pub(crate) fn bounds_probe(cell: &Rc<Cell<Bounds<Pixels>>>) -> impl IntoElement + use<> {
    let cell = cell.clone();
    canvas(move |bounds, _, _| cell.set(bounds), |_, _, _, _| {})
        .absolute()
        .top_0()
        .left_0()
        .size_full()
}

/// Quotes `text` for the shell when it has spaces or quotes.
fn quote(text: &str) -> String {
    if text
        .chars()
        .any(|c| c.is_whitespace() || "'\"$`\\!*?;&|<>()[]{}#~".contains(c))
    {
        format!("'{}'", text.replace('\'', "'\\''"))
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn shell_quoting() {
        assert_eq!(super::quote("plain.txt"), "plain.txt");
        assert_eq!(super::quote("my file"), "'my file'");
        assert_eq!(super::quote("it's"), "'it'\\''s'");
    }
}
