// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! One file panel (upstream `TColumnsFileView`,
//! `doublecmd/src/fileviews/ucolumnsfileview.pas`): lists a location in
//! batches on a worker thread, follows changes through the source's
//! watcher, and draws the columns.

use std::{
    cell::Cell,
    collections::HashSet,
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use dc_config::PanelView;
use dc_config::QuickSearch as QuickSearchOptions;
use dc_core::{Control, EntryKind, FileEntry, FileSource, Watch, WatchEvent, WatchFilter};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    App, ClickEvent, Context, ElementId, EventEmitter, ExternalPaths, FocusHandle, Focusable,
    KeyDownEvent, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, Render, ScrollHandle, ScrollStrategy, SharedString, Size, Stateful, Task,
    UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};
use gpui_component::{
    ActiveTheme as _,
    scroll::{Scrollbar, ScrollbarMode},
};

use crate::{
    actions::panel as act,
    config::Config,
    content::{self, Job, PluginField},
    format,
    i18n::{tr, trf},
    icons::RowIcon,
    keymap::FILE_PANEL,
    location::Location,
    model::{PanelModel, RowRef, Sort, SortColumn},
    panel_colors::{Look, RowState},
};

mod folder_view;
mod git;
pub(crate) use git::OnEnter;
pub(crate) use git::{actions, comparisons};
mod plugin;
mod rename;
mod views;

use views::Step;

/// Height of one row (logical pixels).
/// The height of a row at the default font; see [`FilePanel::row_height`].
pub const ROW_HEIGHT: f32 = 20.0;
/// Entries per listing batch.
const BATCH: usize = 500;
/// How often a listing in progress shows its new rows.
const SHOW_EVERY: Duration = Duration::from_millis(250);

/// What the panel tells the workspace.
#[derive(Clone, Debug)]
pub enum PanelEvent {
    /// The location changed (path bar, tab title).
    Navigated,
    /// The listing is complete, or changed.
    Listed,
    /// The user clicked into the panel: make it the active one.
    Focused,
    /// Tab pressed: go to the other panel.
    SwitchPanel,
    /// Enter on a file that is not an archive: open it.
    OpenFile(PathBuf),
    /// Enter on a file with changes in git, which is under the cursor.
    OpenChanged(OnEnter),
    /// Enter on a file that is in an archive, on a server or an archive in a
    /// plugin: its name.
    OpenCopy(OsString),
    /// Enter on a file of a file system plugin: its name and the path there.
    OpenInPlugin(String, PathBuf),
    /// Something to tell the user.
    Message(String),
    /// Right click: the context menu for the cursor's entry.
    ContextMenu,
    /// Right click beside the files.
    FolderMenu,
    /// A folder for a new tab (middle click).
    OpenInTab(Location),
    /// Ctrl+wheel: the font larger, or smaller.
    Zoom(bool),
    /// Right click on the column header: the column sets.
    ColumnsMenu,
    /// A name typed in the row: the entry, its new file name, and whether
    /// the cursor follows it.
    Rename {
        name: OsString,
        to: String,
        follow: bool,
    },
    /// Something was dropped on the panel or one of its folders.
    Dropped {
        target: Location,
        dropped: crate::drag::Dropped,
        modifiers: Modifiers,
    },
}

/// A button press that may become a drag.
struct Press {
    row: usize,
    position: Point<Pixels>,
    button: MouseButton,
}

/// Quick search (typing) or quick filter (`cm_QuickFilter`).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Quick {
    text: String,
    filter: bool,
}

enum Loaded {
    Source(Arc<dyn FileSource>),
    /// The login directory of a server.
    Home(PathBuf),
    Batch(Vec<FileEntry>),
    Done,
    Failed(String),
    Watching(Box<dyn Watch>),
    Changes {
        upserts: Vec<FileEntry>,
        removed: Vec<OsString>,
    },
    Reload,
    Gone,
}

/// A file panel.
pub struct FilePanel {
    focus: FocusHandle,
    location: Location,
    /// Not listed yet (see [`Self::wake`]).
    asleep: bool,
    /// See [`Self::set_restored`].
    restored: bool,
    source: Option<Arc<dyn FileSource>>,
    model: PanelModel,
    /// Until the mouse moves again: a context menu was opened.
    no_tips: bool,
    /// The right button went down beside the files.
    pressed_beside: bool,
    /// Turns of the wheel with Ctrl held, not used yet.
    zoomed: f32,
    /// What `cm_SaveSelection` keeps.
    saved_selection: HashSet<OsString>,
    loading: bool,
    /// When a listing in progress last showed its new rows.
    shown_at: Instant,
    error: Option<String>,
    scroll: UniformListScrollHandle,
    /// Bumped per load; messages of older loads are ignored.
    generation: u64,
    /// Bumped when a listing ends or the watcher reports changes (the
    /// drive line reads the free space again).
    changes: u64,
    /// The main window is the active one (auto refresh "only in the
    /// foreground"), and a change came while it was not.
    foreground: bool,
    reload_needed: bool,
    /// Name to put the cursor on when it shows up in the listing.
    focus_name: Option<OsString>,
    /// Watcher changes that came before the listing finished.
    early_changes: Vec<(Vec<FileEntry>, Vec<OsString>)>,
    history: Vec<Location>,
    history_pos: usize,
    quick: Option<Quick>,
    renaming: Option<rename::Renaming>,
    /// Waits for a second click, else opens the rename field.
    rename_click: Option<Task<()>>,
    /// Row of the last plain click or cursor move, for Shift ranges.
    anchor: usize,
    /// The workspace's active panel (drawn with the filled cursor).
    active: bool,
    press: Option<Press>,
    _loader: Option<Task<()>>,
    /// Stops the listing thread, also while it waits for a server.
    listing: Control,
    /// Where the panel was before it went to a server that has not
    /// answered yet: where it goes back when that fails.
    came_from: Option<Location>,
    _watch: Option<Box<dyn Watch>>,
    /// Directory sizes being calculated for this location; cancelled when
    /// the panel goes elsewhere.
    sizing: Option<Control>,
    /// `cm_FlatView`: the files of all subdirectories, named by their
    /// relative paths; off again on any change of directory.
    flat: bool,
    /// Find Files results shown in the flat view instead of the walk
    /// (upstream "Feed to listbox"): paths relative to the location.
    results: Option<Arc<Vec<PathBuf>>>,
    /// [`Self::results`] are the stash.
    stash: bool,
    /// [`Self::results`] are git's changed files: the folder shown before,
    /// and the file under the cursor there.
    before_changed: Option<(Location, Option<OsString>)>,
    /// The column set's name (upstream `ActiveColm`); unknown names show
    /// the first set.
    column_set: String,
    /// The file system plugin the panel is in, once it has answered.
    in_plugin: Option<plugin::InPlugin>,
    /// Stops making a copy of a file to open.
    opening: Option<dc_dnd::Cancel>,
    resize: Option<Resize>,
    /// The next listing of a new place shows what is remembered for it
    /// (ADR-000100).
    apply_view: bool,
    /// A sort a command asked for, which the remembered one does not
    /// replace.
    one_off_sort: Option<Sort>,
    view: PanelView,
    /// The view `cm_ThumbnailsView` goes back to.
    before_thumbnails: PanelView,
    /// Size of the file list as last drawn.
    viewport: Size<Pixels>,
    /// The layout last drawn, in the views that have one.
    grid: Option<views::Grid>,
    /// Scroll to the cursor when a grid is drawn next: where it is depends
    /// on the layout.
    reveal: Cell<bool>,
    /// The main font as last drawn, and the row height it gives.
    font: crate::fonts::UiFont,
    brief_scroll: ScrollHandle,
    /// The model's revision, its number of rows then, and the width of the
    /// longest name.
    longest_name: Option<(u64, usize, f32)>,
    /// Previews of visible files still to be made, and being made.
    wanted: Vec<crate::thumbs::Key>,
    making: HashSet<crate::thumbs::Key>,
    /// Fetches the values of plugin columns.
    values: content::Loader,
    /// The sort and the model's revision that the loader knows of.
    values_for: Option<(Sort, u64)>,
    /// When the rows were last sorted because of new values, and how long
    /// that took.
    values_sorted: (Instant, Duration),
    /// The next time.
    values_sort: Option<Task<()>>,
    /// The repository the panel is in, and the folders shown that are one.
    git: Option<git::InRepository>,
    repositories: HashSet<OsString>,
}

/// What the user hears who does something with a deleted file.
pub(crate) const IS_GONE: &str =
    "This is deleted. Git brings it back: Unstage if it is staged, then Discard changes.";

/// What a flat view lists.
enum Flat {
    /// Every file below the directory.
    Walk,
    /// A fixed list of paths relative to it.
    Results(Arc<Vec<PathBuf>>),
}

impl EventEmitter<PanelEvent> for FilePanel {}

impl Focusable for FilePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl FilePanel {
    /// A panel for `location`. It lists nothing before [`Self::wake`]
    /// (upstream `gDelayLoadingTabs`).
    pub fn new(location: Location, sort: Sort, cx: &mut Context<Self>) -> Self {
        let show_hidden = Config::get(cx).show_hidden;
        Self {
            focus: cx.focus_handle(),
            location: location.clone(),
            asleep: true,
            restored: false,
            source: None,
            model: {
                let mut model = PanelModel::new(sort, show_hidden);
                model.set_rules(crate::model::SortRules::new(
                    &Config::get(cx).settings.files_view,
                ));
                model
            },
            saved_selection: HashSet::new(),
            no_tips: false,
            pressed_beside: false,
            zoomed: 0.0,
            loading: false,
            shown_at: Instant::now(),
            error: None,
            scroll: UniformListScrollHandle::new(),
            generation: 0,
            changes: 0,
            foreground: true,
            reload_needed: false,
            focus_name: None,
            early_changes: Vec::new(),
            history: vec![location.clone()],
            history_pos: 0,
            quick: None,
            renaming: None,
            rename_click: None,
            anchor: 0,
            active: false,
            press: None,
            _loader: None,
            listing: Control::new(),
            came_from: None,
            _watch: None,
            sizing: None,
            flat: false,
            results: None,
            stash: false,
            before_changed: None,
            column_set: String::new(),
            in_plugin: None,
            opening: None,
            resize: None,
            apply_view: false,
            one_off_sort: None,
            view: PanelView::default(),
            before_thumbnails: PanelView::default(),
            viewport: Size::default(),
            grid: None,
            reveal: Cell::new(true),
            font: crate::fonts::UiFont::new(&Default::default(), crate::fonts::Place::Main),
            brief_scroll: ScrollHandle::new(),
            longest_name: None,
            wanted: Vec::new(),
            making: HashSet::new(),
            values: content::Loader::default(),
            values_for: None,
            values_sorted: (Instant::now(), Duration::ZERO),
            values_sort: None,
            git: None,
            repositories: HashSet::new(),
        }
    }

    /// Lists a new panel's place, once it is shown.
    pub fn wake(&mut self, cx: &mut Context<Self>) {
        if self.asleep {
            let location = self.location.clone();
            self.load(location, None, cx);
        }
    }

    /// The place comes from an earlier run and may be gone: the first
    /// listing then goes to the nearest one that is there.
    pub fn set_restored(&mut self) {
        self.restored = true;
    }

    /// Whether a watcher follows changes (else refresh after operations).
    pub fn is_watched(&self) -> bool {
        self._watch.is_some()
    }

    /// Marks the panel as the active one (or not).
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active != active {
            self.active = active;
            cx.notify();
        }
    }

    /// Where the panel is.
    pub fn location(&self) -> &Location {
        &self.location
    }

    /// Hands the ignore list to the model (absolute masks need the
    /// directory, so only local folders get one).
    fn apply_ignore(&mut self, cx: &App) {
        let list = Config::get(cx).ignore.clone();
        let dir = match &self.location {
            Location::Local(dir) => Some(dir.to_string_lossy().into_owned()),
            _ => None,
        };
        self.model.set_ignore(list, dir);
    }

    /// The main window became active or inactive; changes held back while
    /// it was inactive are read now.
    pub fn set_foreground(&mut self, foreground: bool, cx: &mut Context<Self>) {
        self.foreground = foreground;
        if foreground && std::mem::take(&mut self.reload_needed) {
            self.refresh(cx);
        }
    }

    /// After the ignore list or the order of files changed in the settings.
    pub fn refresh_ignore(&mut self, cx: &mut Context<Self>) {
        self.apply_ignore(cx);
        let rules = crate::model::SortRules::new(&Config::get(cx).settings.files_view);
        self.model.set_rules(rules);
        // Its settings may have changed too.
        if !self.asleep {
            self.find_repository(true, cx);
            self.find_inner_repositories(None, cx);
        }
        cx.notify();
    }

    /// Grows whenever the listed files may have changed.
    pub fn changes(&self) -> u64 {
        self.changes
    }

    /// The model (rows, cursor, selection).
    pub fn model(&self) -> &PanelModel {
        &self.model
    }

    /// The current file source, once opened.
    pub fn source(&self) -> Option<&Arc<dyn FileSource>> {
        self.source.as_ref()
    }

    /// Title for the tab: the directory's name.
    pub fn title(&self) -> String {
        let path = match &self.location {
            Location::Local(path) => path.as_path(),
            Location::Archive { archive, inner } => {
                if inner.file_name().is_some() {
                    inner.as_path()
                } else {
                    archive.as_path()
                }
            }
            Location::Remote { server, path } => {
                if path.file_name().is_none() {
                    return server.host.clone();
                }
                path.as_path()
            }
            Location::Plugin { name, path } => {
                if path.file_name().is_none() {
                    return match name.as_str() {
                        "" => tr("Plugins").into(),
                        name => name.into(),
                    };
                }
                path.as_path()
            }
            Location::Git { version, path } => {
                if path.file_name().is_none() {
                    let name = version.root.file_name().unwrap_or_default();
                    return format!("{}@{}", name.to_string_lossy(), version.title());
                }
                path.as_path()
            }
        };
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
    }

    // --- loading ------------------------------------------------------------

    /// The directory history and the position of the current directory.
    pub fn history(&self) -> (&[Location], usize) {
        (&self.history, self.history_pos)
    }

    /// Replaces the history (a restored tab); `history[pos]` must be the
    /// current location, else the history is left alone.
    pub fn set_history(&mut self, history: Vec<Location>, pos: usize) {
        if history.get(pos) == Some(&self.location) {
            self.history = history;
            self.history_pos = pos;
        }
    }

    /// Shows `location`, recording it in the history.
    pub fn navigate(
        &mut self,
        location: Location,
        focus_name: Option<OsString>,
        cx: &mut Context<Self>,
    ) {
        let waiting = self.came_from.take();
        if location.is_remote() && !location.same_source(&self.location) {
            // Still waiting for another server: go back past that one too.
            self.came_from = waiting.or_else(|| Some(self.location.clone()));
        }
        if location != self.location {
            self.history.truncate(self.history_pos + 1);
            self.history.push(location.clone());
            self.history_pos = self.history.len() - 1;
        }
        self.apply_view = true;
        self.load(location, focus_name, cx);
    }

    /// Calculates the sizes of the directories among `entries` (of the
    /// current location) on a worker thread; each shows in the Size column
    /// when done (upstream `TFileView.CalculateSpace`). Links to
    /// directories are left out, as upstream.
    pub fn calc_dir_sizes(&mut self, entries: Vec<FileEntry>, cx: &mut Context<Self>) {
        let dirs: Vec<FileEntry> = entries
            .into_iter()
            .filter(|entry| entry.kind == EntryKind::Dir)
            .collect();
        let Some(source) = self.source.clone() else {
            return;
        };
        if dirs.is_empty() {
            return;
        }
        let control = self.sizing.get_or_insert_with(Control::new).clone();
        let location = self.location.clone();
        let dir = location.source_path().to_owned();
        let (sender, mut receiver) = mpsc::unbounded::<(OsString, u64)>();
        std::thread::Builder::new()
            .name("dir-size".into())
            .spawn(move || {
                for entry in dirs {
                    let one = std::slice::from_ref(&entry);
                    let Ok(stats) = dc_core::calc_statistics(&*source, &dir, one, &control) else {
                        return;
                    };
                    if sender.unbounded_send((entry.name, stats.size)).is_err() {
                        return;
                    }
                }
            })
            .ok();
        cx.spawn(async move |this, cx| {
            while let Some((name, size)) = receiver.next().await {
                let alive = this.update(cx, |this, cx| {
                    if this.location == location && this.model.set_dir_size(&name, size) {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Shows Find Files results: `results` are paths relative to
    /// `start`, listed as a flat view (with its Path column).
    pub fn show_results(
        &mut self,
        location: Location,
        results: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if location != self.location {
            self.navigate(location.clone(), None, cx);
        }
        self.flat = true;
        self.stash = false;
        self.before_changed = None;
        self.results = Some(Arc::new(results));
        self.load_inner(location, None, false, cx);
    }

    /// Shows git's changed files, `listed` from the repository's `root`.
    pub(crate) fn show_changed(
        &mut self,
        root: Location,
        listed: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let name = self.model.cursor_row().map(|row| row.entry.name.clone());
        let before = self.before_changed.take();
        let before = before.unwrap_or_else(|| (self.location.clone(), name));
        self.show_results(root, listed, cx);
        self.before_changed = Some(before);
    }

    /// Whether the panel shows git's changed files.
    pub(crate) fn shows_changed(&self) -> bool {
        self.before_changed.is_some()
    }

    /// From git's changed files back to the folder shown before; `false` if
    /// they are not shown.
    pub(crate) fn leave_changed(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((location, name)) = self.before_changed.take() else {
            return false;
        };
        // Rather a step back than one more in the history.
        let last = self.history_pos.checked_sub(1);
        if location != self.location && last.is_some_and(|at| self.history[at] == location) {
            self.history_pos -= 1;
        } else if location != self.location {
            self.navigate(location, name, cx);
            return true;
        }
        self.apply_view = true;
        self.load(location, name, cx);
        true
    }

    /// Shows the stash, whose paths are `listed`.
    pub(crate) fn show_stash(&mut self, listed: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.show_results(crate::stash::root(), listed, cx);
        self.stash = true;
    }

    /// Whether the panel shows the stash.
    pub(crate) fn shows_stash(&self) -> bool {
        self.stash && self.results.is_some()
    }

    /// Whether the panel shows a flat view.
    pub fn is_flat(&self) -> bool {
        self.flat
    }

    /// `cm_FlatView`: toggles the flat view. Switched off, the panel goes
    /// to the directory of the cursor's file (upstream
    /// `umaincommands.pas:1208`).
    pub fn toggle_flat(&mut self, cx: &mut Context<Self>) {
        if !self.flat {
            self.flat = true;
            let location = self.location.clone();
            self.load_inner(location, None, false, cx);
            return;
        }
        let rel = self
            .model
            .cursor_row()
            .map(|row| PathBuf::from(&row.entry.name));
        match rel {
            Some(rel) => {
                let name = rel.file_name().map(std::ffi::OsStr::to_owned);
                let location = match rel.parent().filter(|p| !p.as_os_str().is_empty()) {
                    Some(parent) => self.location.child(parent.as_os_str()),
                    None => self.location.clone(),
                };
                if location == self.location {
                    self.end_flat();
                    self.apply_view = true;
                    self.load_inner(location, name, false, cx);
                } else {
                    self.navigate(location, name, cx);
                }
            }
            None => {
                self.end_flat();
                self.apply_view = true;
                let location = self.location.clone();
                self.load_inner(location, None, false, cx);
            }
        }
    }

    /// `cm_CountDirContent`: the sizes of all directories shown.
    pub fn count_dir_content(&mut self, cx: &mut Context<Self>) {
        let entries = self
            .model
            .entries()
            .iter()
            .filter(|row| !row.gone)
            .map(|row| row.entry.clone())
            .collect();
        self.calc_dir_sizes(entries, cx);
    }

    /// Lists the current location again, keeping cursor and selection.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.asleep {
            return;
        }
        let location = self.location.clone();
        self.load_inner(location, None, true, cx);
    }

    /// Asks content plugins about everything again: other ones are used.
    pub fn reload_values(&mut self, cx: &mut Context<Self>) {
        self.model.forget_values();
        self.refresh(cx);
    }

    fn load(&mut self, location: Location, focus_name: Option<OsString>, cx: &mut Context<Self>) {
        // Upstream: changing the path ends flat view (`ufileview.pas:3113`).
        self.end_flat();
        self.load_inner(location, focus_name, false, cx);
    }

    /// Shows the rows a listing in progress brought since the last time.
    fn show_appended(&mut self) {
        self.model.merge_appended();
        self.shown_at = Instant::now();
        self.place_focus_name();
    }

    /// Changes whenever the panel goes somewhere or lists again.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether a listing is still coming in.
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// Esc while listing: stops the listing and keeps what came so far.
    /// Dropping the loader drops the receiver, so the listing thread's next
    /// send fails and it returns. A refresh just keeps the old rows.
    pub fn stop_loading(&mut self, cx: &mut Context<Self>) {
        if self.stop_opening() {
            cx.emit(PanelEvent::Message(tr("Opening stopped").into()));
            cx.notify();
            return;
        }
        if !self.loading {
            return;
        }
        self.listing.cancel();
        self._loader = None;
        if self.came_from.is_some() {
            let message = format!("{}: connecting stopped", self.location);
            self.loading = false;
            self.go_back_from_server(message, cx);
            return;
        }
        self.generation += 1;
        self.loading = false;
        self.model.merge_appended();
        self.early_changes.clear();
        self.place_focus_name();
        self.focus_name = None;
        let count = self.model.entries().len();
        cx.emit(PanelEvent::Message(trf!(
            "Listing stopped after {count} entries",
            count
        )));
        cx.notify();
    }

    /// A server could not be reached: back to where the panel was, with
    /// `message` telling why.
    fn go_back_from_server(&mut self, message: String, cx: &mut Context<Self>) {
        let Some(previous) = self.came_from.take() else {
            return;
        };
        // The history gets no entry for a place never seen.
        if self.history_pos > 0 && self.history[self.history_pos] == self.location {
            self.history.remove(self.history_pos);
            self.history_pos -= 1;
            if self.history[self.history_pos] != previous {
                self.history_pos = self
                    .history
                    .iter()
                    .position(|l| *l == previous)
                    .unwrap_or(self.history_pos);
            }
        }
        self.load(previous, None, cx);
        cx.emit(PanelEvent::Message(message));
    }

    /// Leaves the flat view; a sort by its Path column goes back to Name.
    fn end_flat(&mut self) {
        self.flat = false;
        self.stash = false;
        self.before_changed = None;
        self.results = None;
        if self.model.sort().place(SortColumn::Path).is_some() {
            self.model.set_sort(Default::default());
        }
    }

    fn load_inner(
        &mut self,
        location: Location,
        focus_name: Option<OsString>,
        refresh: bool,
        cx: &mut Context<Self>,
    ) {
        self.asleep = false;
        if !location.same_source(&self.location) {
            self.source = None;
        }
        // The old listing may wait for a server or a slow disk.
        self.listing.cancel();
        self.listing = Control::new();
        let control = self.listing.clone();
        self.generation += 1;
        let generation = self.generation;
        self.location = location.clone();
        self.loading = true;
        self.error = None;
        self._watch = None;
        self.early_changes.clear();
        if !refresh {
            if let Some(sizing) = self.sizing.take() {
                sizing.cancel();
            }
            self.model.reset(location.parent().is_some());
            self.apply_ignore(cx);
            self.quick = None;
            // A dead mount may hold on to the old ones forever.
            self.wanted.clear();
            self.making.clear();
            self.longest_name = None;
            self.values = content::Loader::default();
            self.values_for = None;
            self.focus_name = focus_name;
            self.anchor = 0;
        }
        self.leave_plugin(&location, cx);
        if !refresh {
            self.stop_opening();
            self.show_remembered_view(cx);
        }
        if location.plugin().is_some() {
            // Entries of a plugin often have no time to tell a change by.
            self.values = content::Loader::default();
            self.values_for = None;
            self.refresh_plugin_icons();
        }
        let mut refreshed: Option<Vec<FileEntry>> = refresh.then(Vec::new);
        let source = self.source.clone();
        let flat = self.flat.then(|| match &self.results {
            Some(results) => Flat::Results(results.clone()),
            None => Flat::Walk,
        });
        let local = match &location {
            Location::Local(dir) => Some(dir.as_path()),
            _ => None,
        };
        let watch = Config::get(cx).settings.auto_refresh.watch_filter(local);
        self.reload_needed = false;
        let (sender, mut receiver) = mpsc::unbounded::<Loaded>();
        std::thread::Builder::new()
            .name("list".into())
            .spawn(move || list_location(location, source, flat, watch, &control, sender))
            .ok();
        self.shown_at = Instant::now();
        self._loader = Some(cx.spawn(async move |this, cx| {
            let mut waiting = false;
            loop {
                // Rows held back are shown after a while even when the
                // listing stalls (a slow directory).
                let first = if waiting {
                    let timer = cx.background_executor().timer(SHOW_EVERY);
                    match futures::future::select(receiver.next(), timer).await {
                        futures::future::Either::Left((message, _)) => message,
                        futures::future::Either::Right(_) => {
                            waiting = false;
                            let alive = this.update(cx, |this, cx| {
                                if this.generation == generation {
                                    this.show_appended();
                                    cx.notify();
                                }
                            });
                            if alive.is_err() {
                                break;
                            }
                            continue;
                        }
                    }
                } else {
                    receiver.next().await
                };
                let Some(first) = first else { break };
                // Everything already waiting goes in one update.
                let mut messages = vec![first];
                while messages.len() < 256
                    && let Ok(message) = receiver.try_recv()
                {
                    messages.push(message);
                }
                let alive = this.update(cx, |this, cx| {
                    for message in messages {
                        if this.generation != generation {
                            return false;
                        }
                        this.on_loaded(message, &mut refreshed, cx);
                    }
                    if this.generation == generation
                        && this.model.has_appended()
                        && this.shown_at.elapsed() >= SHOW_EVERY
                    {
                        this.show_appended();
                    }
                    this.generation == generation && this.model.has_appended()
                });
                match alive {
                    Ok(held) => waiting = held,
                    Err(_) => break,
                }
            }
        }));
        self.find_repository(refresh, cx);
        cx.emit(PanelEvent::Navigated);
        cx.notify();
    }

    fn on_loaded(
        &mut self,
        message: Loaded,
        refreshed: &mut Option<Vec<FileEntry>>,
        cx: &mut Context<Self>,
    ) {
        match message {
            Loaded::Source(source) => self.source = Some(source),
            Loaded::Home(home) => {
                if let Location::Remote { path, .. } = &mut self.location {
                    *path = home;
                }
                self.history[self.history_pos] = self.location.clone();
                self.model.reset(self.location.parent().is_some());
            }
            Loaded::Batch(batch) => {
                self.came_from = None;
                self.enter_plugin(cx);
                match refreshed {
                    Some(all) => all.extend(batch),
                    None => self.model.append(batch),
                }
            }
            Loaded::Done => {
                self.changes += 1;
                self.loading = false;
                self.restored = false;
                self.came_from = None;
                self.enter_plugin(cx);
                self.model.merge_appended();
                if let Some(all) = refreshed.take() {
                    if self.location.plugin().is_some() {
                        self.model.forget_values();
                    }
                    self.model.replace(all);
                }
                for (upserts, removed) in std::mem::take(&mut self.early_changes) {
                    self.model.apply_changes(upserts, &removed);
                }
                self.place_focus_name();
                self.focus_name = None;
                self.scroll_to_cursor();
                self.load_comments(cx);
                self.find_inner_repositories(None, cx);
                cx.emit(PanelEvent::Listed);
            }
            Loaded::Failed(message) => {
                self.loading = false;
                if self.came_from.is_some() {
                    self.go_back_from_server(message, cx);
                    return;
                }
                self.error = Some(message.clone());
                cx.emit(PanelEvent::Message(message));
                if std::mem::take(&mut self.restored) && !self.location.is_remote() {
                    self.go_to_existing(cx);
                }
            }
            Loaded::Watching(watch) => self._watch = Some(watch),
            Loaded::Changes { upserts, removed } => {
                if !self.foreground
                    && !self.loading
                    && Config::get(cx).settings.auto_refresh.only_foreground
                {
                    // Upstream `CheckIfDelayReload`: once, on coming back.
                    self.reload_needed = true;
                    return;
                }
                self.changes += 1;
                let descript = std::ffi::OsStr::new(dc_vfs_local::descript::DESCRIPT_ION);
                if upserts.iter().any(|e| e.name == descript)
                    || removed.iter().any(|n| n == descript)
                {
                    self.load_comments(cx);
                }
                if self.loading {
                    self.early_changes.push((upserts, removed));
                } else {
                    let names = upserts.iter().map(|e| &e.name).chain(&removed);
                    let names = names.cloned().collect();
                    self.model.apply_changes(upserts, &removed);
                    self.files_changed(names, cx);
                    // A name an operation just made may come in only now.
                    self.place_focus_name();
                    cx.emit(PanelEvent::Listed);
                }
            }
            Loaded::Reload => self.refresh(cx),
            Loaded::Gone => {
                // The directory went away: go to the nearest existing parent
                // (upstream `fswSelfDeleted`).
                let gone = self.location.clone();
                let generation = self.generation;
                let nearest = crate::location::off_ui(move || {
                    let mut location = gone;
                    while let Some((parent, _)) = location.parent() {
                        location = parent;
                        if location.local_dir().is_none_or(Path::is_dir) {
                            break;
                        }
                    }
                    location
                });
                cx.spawn(async move |this, cx| {
                    if let Ok(location) = nearest.await {
                        this.update(cx, |this, cx| {
                            if this.generation == generation {
                                this.navigate(location, None, cx);
                            }
                        })
                        .ok();
                    }
                })
                .detach();
            }
        }
        cx.notify();
    }

    /// Goes to the nearest place that exists, unless the current one does
    /// and only cannot be read.
    fn go_to_existing(&mut self, cx: &mut Context<Self>) {
        let gone = self.location.clone();
        let generation = self.generation;
        let nearest = crate::location::off_ui(move || gone.existing());
        cx.spawn(async move |this, cx| {
            if let Ok(Some(location)) = nearest.await {
                this.update(cx, |this, cx| {
                    if this.generation == generation && location != this.location {
                        this.navigate(location, None, cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    /// Reads the comments of a local directory's files on a worker and
    /// hands them to the model (Comment column, ADR-000064).
    fn load_comments(&mut self, cx: &mut Context<Self>) {
        let Location::Local(dir) = self.location.clone() else {
            return;
        };
        let read =
            crate::location::file_task(move || (dc_vfs_local::descript::read_all(&dir), dir));
        cx.spawn(async move |this, cx| {
            let (comments, dir) = read.await;
            let comments = match comments {
                Ok(comments) => comments,
                Err(err) => {
                    tracing::debug!(dir = %dir.display(), "comments not read: {err}");
                    return;
                }
            };
            let _ = this.update(cx, |this, cx| {
                // Still the same folder.
                if this.location.local_dir() != Some(dir.as_path()) {
                    return;
                }
                this.model.set_comments(
                    comments
                        .into_iter()
                        .map(|(name, comment)| (name.into(), comment.into()))
                        .collect(),
                );
                cx.notify();
            });
        })
        .detach();
    }

    fn place_focus_name(&mut self) {
        if let Some(name) = &self.focus_name
            && self.model.set_cursor_name(name)
        {
            self.anchor = self.model.cursor();
            self.focus_name = None;
            self.scroll_to_cursor();
        }
    }

    // --- navigation ---------------------------------------------------------

    /// Up one level, cursor on the directory we came from.
    pub fn go_parent(&mut self, cx: &mut Context<Self>) {
        // The folder above the repository would be a surprise.
        if self.leave_changed(cx) {
            return;
        }
        if let Some((parent, name)) = self.location.parent() {
            self.navigate(parent, Some(name), cx);
        }
    }

    /// The root of the file system or archive.
    pub fn go_root(&mut self, cx: &mut Context<Self>) {
        let root = self.location.root();
        self.navigate(root, None, cx);
    }

    /// Back in the history (`cm_ViewHistoryPrev`).
    pub fn history_back(&mut self, cx: &mut Context<Self>) {
        if self.history_pos > 0 {
            self.history_pos -= 1;
            let location = self.history[self.history_pos].clone();
            self.came_from = None;
            self.apply_view = true;
            self.load(location, None, cx);
        }
    }

    /// Forward in the history (`cm_ViewHistoryNext`).
    pub fn history_forward(&mut self, cx: &mut Context<Self>) {
        if self.history_pos + 1 < self.history.len() {
            self.history_pos += 1;
            let location = self.history[self.history_pos].clone();
            self.came_from = None;
            self.apply_view = true;
            self.load(location, None, cx);
        }
    }

    /// Enter on the cursor: into directories and archives, files with
    /// changes in git to the diff tool, else open.
    pub fn activate(&mut self, cx: &mut Context<Self>) {
        if self.model.cursor_on_parent() {
            self.go_parent(cx);
            return;
        }
        if let Some(what) = self.on_enter(cx) {
            return cx.emit(PanelEvent::OpenChanged(what));
        }
        let Some(row) = self.model.cursor_row() else {
            if self.model.cursor_or_gone().is_some() {
                cx.emit(PanelEvent::Message(tr(IS_GONE).into()));
            }
            return;
        };
        let name = row.entry.name.clone();
        if row.entry.is_dir_like() {
            let child = self.location.child(&name);
            self.navigate(child, None, cx);
            return;
        }
        if let Location::Local(dir) = &self.location {
            let path = dir.join(&name);
            if crate::archives::opens_on_enter(&name) {
                self.navigate(Location::archive_root(path), None, cx);
            } else {
                cx.emit(PanelEvent::OpenFile(path));
            }
        } else if let Location::Plugin {
            name: plugin,
            path: dir,
        } = &self.location
            && !crate::archives::opens_on_enter(&name)
        {
            cx.emit(PanelEvent::OpenInPlugin(plugin.clone(), dir.join(&name)));
        } else {
            cx.emit(PanelEvent::OpenCopy(name));
        }
    }

    /// A copy of a file here is being made to open it, instead of the one
    /// before.
    pub fn start_opening(&mut self) -> dc_dnd::Cancel {
        self.stop_opening();
        let cancel = dc_dnd::Cancel::new();
        self.opening = Some(cancel.clone());
        cancel
    }

    /// Stops making it. Returns whether there was one.
    pub fn stop_opening(&mut self) -> bool {
        let opening = self.opening.take();
        if let Some(cancel) = &opening {
            cancel.cancel();
        }
        opening.is_some()
    }

    /// Opens the cursor's file as an archive even if its name says
    /// otherwise (`cm_OpenArchive`).
    pub fn open_archive(&mut self, cx: &mut Context<Self>) {
        if let (Location::Local(dir), Some(row)) = (&self.location, self.model.cursor_row())
            && !row.entry.is_dir_like()
        {
            let path = dir.join(&row.entry.name);
            self.navigate(Location::archive_root(path), None, cx);
        }
    }

    // --- columns ---------------------------------------------------------------

    /// Shows the column set `name` (upstream `SetColumnSet`).
    pub fn set_column_set(&mut self, name: String, cx: &mut Context<Self>) {
        self.column_set = name;
        // A sort the new set has no column for stays, as upstream's does.
        cx.notify();
    }

    /// The name of the set shown (the first one for an unknown name).
    pub fn shown_column_set(&self, cx: &App) -> String {
        self.layout(cx).0.name.clone()
    }

    /// The columns to draw: the set's, plus a Path column in a flat view
    /// when the set has none (ADR-000044), and one for git's state.
    fn shown_columns(&self, cx: &App) -> Vec<Shown> {
        let (layout, stretch) = self.layout(cx);
        let mut shown: Vec<Shown> = layout
            .columns
            .iter()
            .enumerate()
            .map(|(i, column)| Shown {
                width: match &self.resize {
                    Some(r) if r.column == Sizing::Set(i) => r.width,
                    _ => (column.width * stretch).floor(),
                },
                column: column.clone(),
                sizing: Sizing::Set(i),
            })
            .collect();
        let git = &Config::get(cx).settings.git;
        if git.enabled && git.column && self.has_git_status(cx) {
            // Beside the name, or in a narrow panel it would be out of sight.
            let after = layout
                .columns
                .iter()
                .rposition(|c| c.shows_name() || c.shows_ext());
            let column = crate::columns::state_column(git.column_width);
            shown.insert(
                after.map_or(0, |at| at + 1),
                Shown {
                    width: match &self.resize {
                        Some(r) if r.column == Sizing::State => r.width,
                        _ => column.width,
                    },
                    column,
                    sizing: Sizing::State,
                },
            );
        }
        if self.flat && !layout.columns.iter().any(|c| c.shows_path()) {
            let column = crate::columns::flat_path_column(Config::get(cx).settings.flat_path_width);
            shown.insert(
                1.min(shown.len()),
                Shown {
                    width: match &self.resize {
                        Some(r) if r.column == Sizing::FlatPath => r.width,
                        _ => column.width,
                    },
                    column,
                    sizing: Sizing::FlatPath,
                },
            );
        }
        shown
    }

    /// The texts of the shown columns for the selected rows (or the
    /// cursor's), tab-separated (upstream `CopyFileDetails`).
    /// `None` if a plugin has not told all of them yet.
    pub fn column_texts(&self, cx: &App) -> Option<Vec<String>> {
        let shown = self.shown_columns(cx);
        let targets = self.model.targets();
        if !self
            .missing_values(&targets, &plugin_fields(&shown))
            .is_empty()
        {
            return None;
        }
        let line = |row: &crate::model::Row| {
            shown
                .iter()
                .map(|c| self.cell_text(c, RowRef::Entry(row), cx))
                .collect::<Vec<_>>()
                .join("\t")
        };
        Some(targets.into_iter().map(line).collect())
    }

    fn cell_text(&self, shown: &Shown, row: RowRef, cx: &App) -> String {
        match (shown.sizing, row) {
            (Sizing::State, RowRef::Entry(row)) => self.state_text(row, cx).to_owned(),
            _ => shown.column.text(row),
        }
    }

    // --- plugin columns (ADR-000071) --------------------------------------

    /// What to ask for `rows` (with their places in the model unknown).
    fn missing_values(&self, rows: &[&crate::model::Row], fields: &[PluginField]) -> Vec<Job> {
        if fields.is_empty() || self.location.values_place().is_none() {
            return Vec::new();
        }
        rows.iter().filter_map(|row| job(0, row, fields)).collect()
    }

    /// Fetches what is missing of the selected files.
    pub fn want_selected_values(&mut self, cx: &mut Context<Self>) {
        let fields = plugin_fields(&self.shown_columns(cx));
        let jobs = self.missing_values(&self.model.targets(), &fields);
        self.values_for = None;
        self.want_values(Vec::new(), Some(jobs), cx);
    }

    /// Fetches the values of the visible rows `range`, and those to sort by.
    /// Called for every drawing, so it must be quick when nothing changed.
    fn want_shown_values(
        &mut self,
        range: std::ops::Range<usize>,
        fields: &[PluginField],
        cx: &mut Context<Self>,
    ) {
        if self.location.local_dir().is_none() && self.in_plugin.is_none() {
            return;
        }
        let visible: Vec<Job> = match fields {
            [] => Vec::new(),
            fields => range
                .filter_map(|index| {
                    let index = self.model.entry_index(index)?;
                    job(index, &self.model.entries()[index], fields)
                })
                .collect(),
        };
        let sort = self.model.sort();
        let now = (sort, self.model.revision());
        let fields: Vec<_> = sort
            .columns()
            .filter_map(|(by, _)| match by {
                SortColumn::Plugin(field) => Some(field),
                _ => None,
            })
            .collect();
        let rest = (!fields.is_empty() && self.values_for != Some(now)).then(|| {
            self.values_for = Some(now);
            let rows = self.model.entries().iter().enumerate();
            rows.filter_map(|(i, row)| job(i, row, &fields)).collect()
        });
        if !visible.is_empty() || rest.is_some() {
            self.want_values(visible, rest, cx);
        }
    }

    fn want_values(&mut self, visible: Vec<Job>, rest: Option<Vec<Job>>, cx: &mut Context<Self>) {
        let Some(place) = self.location.values_place() else {
            return;
        };
        let Some(mut receiver) = self.values.want(&place, visible, rest) else {
            return;
        };
        let loader = self.values.id();
        cx.spawn(async move |this, cx| {
            while let Some(first) = receiver.next().await {
                let mut all = vec![first];
                while all.len() < 256
                    && let Ok(more) = receiver.try_recv()
                {
                    all.push(more);
                }
                let go_on = this.update(cx, |this, cx| {
                    let go_on = !loader.is_over();
                    if go_on {
                        this.on_values(all, cx);
                    }
                    go_on
                });
                if !go_on.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    fn on_values(&mut self, all: Vec<content::Loaded>, cx: &mut Context<Self>) {
        for loaded in all {
            match loaded {
                content::Loaded::Values {
                    index,
                    name,
                    stamp,
                    values,
                } => {
                    self.model.set_values(index, &name, &stamp, values);
                    self.values.arrived(&name);
                }
                content::Loaded::Problem(text) => cx.emit(PanelEvent::Message(text)),
            }
        }
        if self.model.sort().by_plugin() && self.values_sort.is_none() {
            // Sorting a big folder takes time itself. Not only when the next
            // values arrive: that can take long.
            let (last, took) = self.values_sorted;
            let wait = SHOW_EVERY.max(10 * took).saturating_sub(last.elapsed());
            self.values_sort = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                this.update(cx, |this, cx| {
                    this.values_sort = None;
                    if this.model.sort().by_plugin() {
                        this.sort_by_values();
                        cx.notify();
                    }
                })
                .ok();
            }));
        }
        cx.notify();
    }

    fn sort_by_values(&mut self) {
        let start = Instant::now();
        let known = self.values_for == Some((self.model.sort(), self.model.revision()));
        self.model.sort_again();
        // The files are the same, so the loader has nothing to learn.
        if known {
            self.values_for = Some((self.model.sort(), self.model.revision()));
        }
        self.values_sorted = (Instant::now(), start.elapsed());
    }

    fn start_resize(&mut self, column: Sizing, at: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(width) = self
            .shown_columns(cx)
            .iter()
            .find(|c| c.sizing == column)
            .map(|c| c.width)
        else {
            return;
        };
        self.press = None;
        self.resize = Some(Resize {
            column,
            start_x: at.x,
            start_width: width,
            width,
        });
    }

    /// Ends a border drag: the width goes into the set, for every panel
    /// showing it (upstream `gColumnsAutoSaveWidth`).
    fn finish_resize(&mut self, cx: &mut Context<Self>) {
        let Some(resize) = self.resize.take() else {
            return;
        };
        if resize.width == resize.start_width {
            return;
        }
        let name = self.shown_column_set(cx);
        let unsaved = self.unsaved_column_set(cx);
        cx.update_global::<Config, _>(|config, _| {
            let Sizing::Set(index) = resize.column else {
                let width = match resize.column {
                    Sizing::State => &mut config.settings.git.column_width,
                    _ => &mut config.settings.flat_path_width,
                };
                *width = resize.width as u32;
                if let Err(err) = config.save() {
                    tracing::warn!("saving column width: {err}");
                }
                return;
            };
            let mut sets = config.settings.column_sets.clone();
            if sets.is_empty() {
                sets.push(crate::columns::default_set());
            }
            sets.extend(unsaved);
            if let Some(column) = sets
                .iter_mut()
                .find(|s| s.name == name)
                .and_then(|s| s.columns.get_mut(index))
            {
                column.width = resize.width as u32;
            }
            config.set_column_sets(sets);
            if let Err(err) = config.save() {
                tracing::warn!("saving column width: {err}");
            }
        });
        cx.refresh_windows();
    }

    // --- model operations for commands -------------------------------------

    /// `cm_SaveSelection`: remembers the selected names, in this tab.
    pub fn save_selection(&mut self) {
        self.saved_selection = self.model.selected_names().cloned().collect();
    }

    /// `cm_RestoreSelection`: selects those that are here.
    pub fn restore_selection(&mut self, cx: &mut Context<Self>) {
        let names = std::mem::take(&mut self.saved_selection);
        self.update_model(cx, |model| model.select_names(&names));
        self.saved_selection = names;
    }

    /// Selects `names` and remembers them (upstream
    /// `LoadSelectionFromClipboard`).
    pub fn select_names(&mut self, names: Vec<OsString>, cx: &mut Context<Self>) {
        self.saved_selection = names.into_iter().collect();
        self.restore_selection(cx);
    }

    /// `cm_GoTo…Entry`, `cm_GoTo…File`.
    pub(crate) fn jump(&mut self, to: crate::more_commands::Jump, cx: &mut Context<Self>) {
        use crate::more_commands::Jump;
        let last = self.model.len().saturating_sub(1);
        let here = self.model.cursor();
        let row = match to {
            Jump::FirstEntry => 0,
            Jump::LastEntry => last,
            Jump::NextEntry => (here + 1).min(last),
            Jump::PrevEntry => here.saturating_sub(1),
            Jump::FirstFile | Jump::LastFile => match (self.model.file_rows(), to) {
                (Some((first, _)), Jump::FirstFile) => first,
                (Some((_, last)), _) => last,
                (None, _) => return,
            },
        };
        self.move_to(row, false, cx);
    }

    /// Changes the model and redraws.
    pub fn update_model(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut PanelModel)) {
        f(&mut self.model);
        self.scroll_to_cursor();
        cx.notify();
    }

    /// Sorts by `column` (same column again flips the direction).
    pub fn sort_by(&mut self, column: SortColumn, cx: &mut Context<Self>) {
        let sort = self.model.sort().toggled(column);
        self.update_model(cx, |model| model.set_sort(sort));
        self.remember_folder_view(cx);
    }

    /// A click on the header of `column`; with Shift or Ctrl (macOS: Cmd) it
    /// is one more column to sort by.
    fn click_header(&mut self, column: SortColumn, event: &ClickEvent, cx: &mut Context<Self>) {
        let modifiers = event.modifiers();
        if modifiers.shift || modifiers.secondary() {
            self.choose_sort(self.model.sort().also(column), cx);
        } else {
            self.sort_by(column, cx);
        }
    }

    /// Puts the cursor on `name` (after creating it, for example).
    pub fn focus_name(&mut self, name: OsString, cx: &mut Context<Self>) {
        if !self.model.set_cursor_name(&name) {
            self.focus_name = Some(name);
        }
        self.scroll_to_cursor();
        cx.notify();
    }

    /// Starts quick search, or quick filter when `filter`.
    pub fn start_quick(&mut self, filter: bool, cx: &mut Context<Self>) {
        if self.quick.as_ref().is_some_and(|q| q.filter == filter) {
            return;
        }
        let text = self.model.filter().unwrap_or_default().to_owned();
        self.quick = Some(Quick { text, filter });
        cx.notify();
    }

    fn quick_type(&mut self, text: &str, cx: &mut Context<Self>) {
        let quick = self.quick.get_or_insert(Quick {
            text: String::new(),
            filter: false,
        });
        quick.text.push_str(text);
        let quick = quick.clone();
        self.apply_quick(&quick, true, cx);
    }

    fn apply_quick(&mut self, quick: &Quick, from_cursor: bool, cx: &mut Context<Self>) {
        if quick.filter {
            let options = Config::get(cx).settings.quick_search;
            self.model.set_filter(Some(&quick.text), &options);
        } else if let Some(row) = self.model.find(
            &quick.text,
            self.model.cursor(),
            true,
            &Config::get(cx).settings.quick_search,
        ) {
            let _ = from_cursor;
            self.model.set_cursor(row);
        }
        self.scroll_to_cursor();
        cx.notify();
    }

    fn quick_backspace(&mut self, cx: &mut Context<Self>) {
        if let Some(quick) = &mut self.quick {
            quick.text.pop();
            let quick = quick.clone();
            self.apply_quick(&quick, true, cx);
        }
    }

    fn quick_next(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let Some(quick) = self.quick.as_ref().filter(|q| !q.filter) else {
            return false;
        };
        let len = self.model.len().max(1);
        let start = if forward {
            (self.model.cursor() + 1) % len
        } else {
            (self.model.cursor() + len - 1) % len
        };
        let options = Config::get(cx).settings.quick_search;
        if let Some(row) = self.model.find(&quick.text, start, forward, &options) {
            self.model.set_cursor(row);
            self.scroll_to_cursor();
            cx.notify();
        }
        true
    }

    /// Closes quick search; Escape also clears a quick filter.
    fn close_quick(&mut self, clear_filter: bool, cx: &mut Context<Self>) -> bool {
        let had = self.quick.take().is_some();
        if clear_filter && self.model.filter().is_some() {
            self.model.set_filter(None, &QuickSearchOptions::default());
            self.scroll_to_cursor();
            cx.notify();
            return true;
        }
        if had {
            cx.notify();
        }
        had
    }

    // --- keys and mouse ------------------------------------------------------

    fn scroll_to_cursor(&self) {
        if self.view != PanelView::Columns {
            self.reveal.set(true);
            return;
        }
        self.scroll
            .scroll_to_item(self.model.cursor(), ScrollStrategy::Nearest);
    }

    fn page_rows(&self) -> isize {
        let height = self.scroll.0.borrow().base_handle.bounds().size.height;
        ((f32::from(height) / self.row_height()) as isize - 1).max(1)
    }

    /// The height of a list row in the main font.
    pub(crate) fn row_height(&self) -> f32 {
        self.font.row_height()
    }

    fn move_to(&mut self, row: usize, select: bool, cx: &mut Context<Self>) {
        let from = self.model.cursor();
        self.quick = self.quick.take().filter(|q| q.filter);
        self.model.set_cursor(row);
        let to = self.model.cursor();
        if select {
            // Upstream Shift+arrows: the rows passed over take the
            // opposite of the start row's state.
            let on = !self.model.is_selected(from);
            if from != to {
                let end = if to > from { to - 1 } else { to + 1 };
                self.model.select_range(from, end, on);
            }
        } else {
            self.anchor = to;
        }
        self.scroll_to_cursor();
        cx.notify();
    }

    fn move_by(&mut self, delta: isize, select: bool, cx: &mut Context<Self>) {
        let row = self.model.cursor().saturating_add_signed(delta);
        self.move_to(row, select, cx);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.is_some() {
            // Typed into the field.
            return;
        }
        let keystroke = &event.keystroke;
        let m = keystroke.modifiers;
        if m.control || m.platform || m.function {
            return;
        }
        // Typing goes to quick search (upstream default for unmodified
        // keys); Ctrl+Alt+letters would be the filter, but AltGr on many
        // layouts is Ctrl+Alt, so filter is only via Ctrl+F here.
        if m.alt {
            return;
        }
        if keystroke.key == "backspace" && self.quick.is_some() {
            self.quick_backspace(cx);
            cx.stop_propagation();
            return;
        }
        if let Some(text) = keystroke.key_char.as_deref()
            && !text.is_empty()
            && text.chars().all(|c| !c.is_control())
            && !(text == " " && self.quick.is_none())
        {
            self.quick_type(text, cx);
            cx.stop_propagation();
        }
    }

    fn take_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) {
            window.focus(&self.focus, cx);
        }
        if !self.active {
            cx.emit(PanelEvent::Focused);
        }
    }

    fn on_row_mouse_down(
        &mut self,
        row: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mouse_ends_rename(cx);
        let was_here = self.active && self.focus.is_focused(window) && self.model.cursor() == row;
        window.focus(&self.focus, cx);
        cx.emit(PanelEvent::Focused);
        self.quick = None;
        self.press = Some(Press {
            row,
            position: event.position,
            button: MouseButton::Left,
        });
        // Upstream `MainControlMouseDown` with mouse selection on the left
        // button (`gMouseSelectionButton` = 0).
        if event.modifiers.secondary() {
            // With nothing selected, the file under the cursor joins in.
            let previous = self.model.cursor();
            if self.model.selected_count() == 0 && previous != row {
                self.model.set_selected(previous, true);
            }
            self.model.toggle_selected(row);
            self.model.set_cursor(row);
            self.anchor = row;
        } else if event.modifiers.shift {
            self.model.clear_selection();
            self.model.select_range(self.anchor, row, true);
            self.model.set_cursor(row);
        } else {
            // A plain click on an unselected file clears the selection; on
            // a selected one it stays, so the group can be dragged.
            if !self.model.is_selected(row) {
                self.model.clear_selection();
            }
            self.model.set_cursor(row);
            self.anchor = row;
            if event.click_count == 2 {
                self.activate(cx);
            } else if was_here && event.click_count == 1 && self.model.cursor_row().is_some() {
                self.click_may_rename(event.position, window, cx);
            }
        }
        cx.notify();
    }

    fn on_row_right_down(
        &mut self,
        row: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Upstream default (`gMouseSelectionButton` = left): the right
        // button moves the cursor; released without a drag it opens the
        // context menu, dragged it asks what to do on drop.
        self.mouse_ends_rename(cx);
        window.focus(&self.focus, cx);
        cx.emit(PanelEvent::Focused);
        self.model.set_cursor(row);
        self.anchor = row;
        self.press = Some(Press {
            row,
            position: event.position,
            button: MouseButton::Right,
        });
        cx.notify();
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if self.resize.is_some() {
            self.finish_resize(cx);
            return;
        }
        let beside = std::mem::take(&mut self.pressed_beside);
        if let Some(press) = self.press.take() {
            if press.button == MouseButton::Right && event.button == MouseButton::Right {
                // The file's tooltip would lie over the menu.
                self.no_tips = true;
                cx.notify();
                cx.emit(PanelEvent::ContextMenu);
            }
        } else if beside && event.button == MouseButton::Right {
            cx.emit(PanelEvent::FolderMenu);
        }
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if std::mem::take(&mut self.no_tips) {
            cx.notify();
        }
        if let Some(resize) = self.resize.as_mut() {
            if event.pressed_button != Some(MouseButton::Left) {
                self.finish_resize(cx);
                return;
            }
            let dx = f32::from(event.position.x - resize.start_x);
            resize.width = (resize.start_width + dx).max(MIN_COLUMN).round();
            cx.notify();
            return;
        }
        let Some(press) = self.press.as_ref() else {
            return;
        };
        if event.pressed_button != Some(press.button) {
            self.press = None;
            return;
        }
        let delta = event.position - press.position;
        let distance = (f32::from(delta.x).powi(2) + f32::from(delta.y).powi(2)).sqrt();
        if distance < crate::drag::DRAG_THRESHOLD {
            return;
        }
        let (row, button) = (press.row, press.button);
        self.press = None;
        self.rename_click = None;
        // The selection when the pressed row is part of it, else that row.
        let rows: Vec<&crate::model::Row> = if self.model.is_selected(row) {
            self.model.targets()
        } else {
            let row = self.model.entry_row(row).filter(|row| !row.gone);
            row.into_iter().collect()
        };
        let entries: Vec<crate::drag::DragEntry> = rows
            .iter()
            .map(|row| crate::drag::DragEntry {
                name: row.entry.name.clone(),
                is_dir: row.entry.is_dir_like(),
                size: row.entry.size,
            })
            .collect();
        if entries.is_empty() {
            return;
        }
        // Still inside the handler that crossed the threshold (PLAN.md §5).
        if let Err(err) = crate::drag::start(window, &self.location, &entries, button) {
            cx.emit(PanelEvent::Message(trf!("Drag not started: {err}", err)));
        }
    }

    /// A drop on the panel (`row` None) or on one of its rows.
    fn on_drop(
        &mut self,
        row: Option<usize>,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = match row.and_then(|row| self.model.row(row)) {
            Some(RowRef::Parent) => self.location.parent().map(|(parent, _)| parent),
            Some(RowRef::Entry(row)) if row.entry.is_dir_like() && !row.gone => {
                Some(self.location.child(&row.entry.name))
            }
            _ => None,
        }
        .unwrap_or_else(|| self.location.clone());
        let dropped = crate::drag::read_drop(window, paths);
        cx.emit(PanelEvent::Dropped {
            target,
            dropped,
            modifiers: window.modifiers(),
        });
    }

    // --- drawing -------------------------------------------------------------

    /// The icon of row `index` (size in logical pixels, scale).
    fn row_icon(&self, index: usize, size: (u32, u32), cx: &mut Context<Self>) -> Option<RowIcon> {
        match self.model.row(index) {
            Some(RowRef::Entry(row)) => {
                let pixels = plugin::icon_pixels(size);
                let dir_like = row.entry.is_dir_like();
                if let Some(icon) = self.plugin_icon(&row.entry.name, dir_like, pixels, cx) {
                    return Some(RowIcon::Picture(icon));
                }
                let content = || {
                    if row.gone {
                        return None;
                    }
                    Some(crate::icons::Content {
                        path: self.location.local_dir()?.join(&row.entry.name),
                        size: row.entry.size,
                        modified: row.entry.modified,
                    })
                };
                let is_dir = row.entry.is_dir_like();
                crate::icons::icon(&row.name, row.ext(), is_dir, size, content, cx)
            }
            Some(RowRef::Parent) => crate::icons::icon("..", "", true, size, || None, cx),
            None => None,
        }
    }

    /// What a file looks and acts like in every view: colours, cursor,
    /// clicks and drops.
    fn row_shell(&self, index: usize, active: bool, cx: &mut Context<Self>) -> Stateful<gpui::Div> {
        let theme = cx.theme();
        let drop_bg = theme.list_active_border.opacity(0.25);
        let drop_target = match self.model.row(index) {
            Some(RowRef::Parent) => true,
            Some(RowRef::Entry(row)) => row.entry.is_dir_like() && !row.gone,
            None => false,
        };
        let config = Config::get(cx);
        let cursor = index == self.model.cursor();
        let selected = self.model.is_selected(index);
        let dark = theme.is_dark();
        let color = match self.model.row(index) {
            Some(RowRef::Entry(row)) => config.file_colors.color(row, dark),
            _ => None,
        };
        let look = Look::new(&config.settings.panel_colors, theme).row(RowState {
            cursor,
            selected,
            active,
            odd: match (self.view, self.grid) {
                (PanelView::Columns, _) | (_, None) => index % 2 == 1,
                (_, Some(grid)) => grid.is_odd(index),
            },
            color,
        });
        // Upstream `MainControlShowHint` with the default hint
        // (`uinfotooltip.pas` `GetDefaultToolTip`): name, date, size.
        let tip: Option<SharedString> = match self.model.row(index) {
            Some(RowRef::Entry(row))
                if config.settings.tooltips.files && !self.no_tips && self.renaming.is_none() =>
            {
                let entry = &row.entry;
                let mut tip = entry.name.to_string_lossy().into_owned();
                if entry.modified.is_some() {
                    tip.push_str("\nModified: ");
                    tip.push_str(&crate::format::time(entry.modified));
                }
                if !entry.is_dir_like() && !row.gone {
                    tip.push_str("\nSize: ");
                    tip.push_str(&crate::format::size(entry.size));
                }
                if let Some(sign) = self.sign(index, cx) {
                    tip.push_str("\nGit: ");
                    tip.push_str(sign.text(entry.is_dir_like()));
                } else if self.is_ignored(index, cx) {
                    tip.push_str("\nGit: ");
                    tip.push_str(tr("ignored"));
                }
                Some(tip.into())
            }
            _ => None,
        };
        let row = div()
            .id(ElementId::Integer(index as u64))
            .text_color(match self.is_pale(index, cx) && !cursor && !selected {
                true => look.text.opacity(PALE),
                false => look.text,
            })
            .when_some(look.background, |row, color| row.bg(color))
            .border_1()
            .border_color(look.border.unwrap_or(gpui::transparent_black()))
            .when_some(tip, |row, tip| {
                row.tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                })
            });
        row.on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                this.on_row_mouse_down(index, event, window, cx)
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                this.on_row_right_down(index, event, window, cx)
            }),
        )
        // Upstream `dgPanelMouseUp`, `mbMiddle`: a folder in a new tab.
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                let folder = this.model.entry_row(index);
                if let Some(row) = folder.filter(|row| row.entry.is_dir_like() && !row.gone) {
                    let location = this.location.child(&row.entry.name);
                    cx.emit(PanelEvent::OpenInTab(location));
                }
            }),
        )
        .when(drop_target, |row| {
            row.drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(drop_bg))
                .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                    cx.stop_propagation();
                    this.on_drop(Some(index), paths, window, cx)
                }))
        })
    }

    fn render_row(
        &self,
        index: usize,
        active: bool,
        scale: u32,
        shown: &[Shown],
        width: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let icon = self.row_icon(index, (crate::icons::ICON_SIZE, scale), cx);
        let texts: Vec<String> = match self.model.row(index) {
            Some(row) => shown.iter().map(|c| self.cell_text(c, row, cx)).collect(),
            None => Vec::new(),
        };
        let field = self.rename_field(index, cx);
        let (covered, field_width) = match &field {
            Some(_) => rename::field_columns(shown),
            None => (0..0, 0.0),
        };
        let mut field = field.map(|field| div().flex_none().w(px(field_width)).child(field));
        self.row_shell(index, active, cx)
            .w(px(width))
            .h(px(self.row_height()))
            .flex()
            .flex_row()
            .items_center()
            .px_1()
            .child(self.icon_place(index, icon, scale, cx))
            .children(texts.into_iter().zip(shown).enumerate().filter_map(
                |(at, (text, column))| match covered.contains(&at) {
                    true => field.take(),
                    false => Some(column.place(cell(text))),
                },
            ))
    }

    fn render_header(
        &self,
        shown: &[Shown],
        width: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let sort = self.model.sort();
        let border = theme.border;
        // The header follows the list's horizontal scrolling.
        let scrolled = self.scroll.0.borrow().base_handle.offset().x;
        let cells = shown.iter().enumerate().map(|(i, column)| {
            let label = crate::i18n::tr_title(&column.column.title);
            let sort_by = column.column.sort;
            let sizing = column.sizing;
            let arrow = match sort_by {
                Some(by) => sort.mark(by),
                None => String::new(),
            };
            let head = div()
                .id(("column", i))
                .relative()
                .h_full()
                .flex()
                .items_center()
                .overflow_hidden()
                .whitespace_nowrap()
                .when(sort_by.is_some(), |d| d.cursor_pointer())
                .child(format!("{label}{arrow}"))
                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                    if let Some(by) = sort_by {
                        this.click_header(by, event, cx)
                    }
                }));
            // The border on a column's right edge resizes it (upstream
            // grid behaviour, ADR-000058).
            column.place(head).child(
                div()
                    .id(("resize", i))
                    .absolute()
                    .right_0()
                    .top_0()
                    .h_full()
                    .w(px(6.0))
                    .cursor_col_resize()
                    .border_r_1()
                    .border_color(border)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.start_resize(sizing, e.position, cx)
                        }),
                    ),
            )
        });
        div()
            .id("panel-header")
            .h(px(self.row_height() + 2.0))
            .w_full()
            .flex_none()
            .overflow_hidden()
            .bg(theme.list_head)
            .border_b_1()
            .border_color(theme.border)
            .text_color(theme.muted_foreground)
            .child(
                div()
                    .h_full()
                    .w(px(width))
                    .ml(scrolled.min(px(0.0)))
                    .flex()
                    .flex_row()
                    .items_center()
                    .px_1()
                    // The icon's place, as in the rows.
                    .child(div().w(px(ICON_COLUMN)).flex_none())
                    .children(cells),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.take_focus(window, cx);
                    cx.emit(PanelEvent::ColumnsMenu);
                }),
            )
    }

    /// The status line under the panel (upstream `lblFileInfo`-style
    /// totals).
    pub fn status(&self) -> String {
        if self.loading && self.came_from.is_some() {
            return trf!("Connecting to {}… (Esc to stop)", self.location);
        }
        if self.loading {
            return trf!(
                "Loading… {} entries (Esc to stop)",
                self.model.entries().len()
            );
        }
        if let Some(error) = &self.error {
            return error.clone();
        }
        let (files, bytes) = self.model.totals();
        let selected = self.model.selected_there();
        // Upstream shows the cursor file's relative path in a flat view.
        if self.flat
            && selected == 0
            && let Some(row) = self.model.cursor_or_gone()
        {
            let tag = if self.shows_stash() {
                tr("Stash")
            } else if self.results.is_some() {
                "search results"
            } else {
                "flat"
            };
            return format!("[{tag}] {}", row.entry.name.to_string_lossy());
        }
        let (selected_size, size) = (
            format::size(self.model.selected_bytes()),
            format::size(bytes),
        );
        // Upstream's text, for which there are translations.
        const INFO: &str = "Selected: {} of {}, files: {} of {}, folders: {} of {}";
        if crate::i18n::has(INFO) {
            let dirs = self.model.selected_dirs();
            let all_dirs = self.model.visible_dirs();
            return crate::i18n::fill(
                INFO,
                &[
                    &selected_size,
                    &size,
                    &(selected - dirs),
                    &files,
                    &dirs,
                    &all_dirs,
                ],
            );
        }
        format!("{selected_size} of {size} in {selected} of {files} file(s)")
    }
}

/// Narrowest a column gets by dragging its border.
const MIN_COLUMN: f32 = 20.0;

/// Which column a border drag resizes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sizing {
    /// A column of the set, by index.
    Set(usize),
    /// The Path column the flat view adds.
    FlatPath,
    /// The State column in a git repository.
    State,
}

/// A column as the panel draws it.
pub(crate) struct Shown {
    column: crate::columns::ColumnLayout,
    sizing: Sizing,
    width: f32,
}

/// How strong a file is drawn that git ignores.
const PALE: f32 = 0.5;
/// Room for the icon in front of the first column.
const ICON_COLUMN: f32 = crate::icons::ICON_SIZE as f32 + 4.0;
/// The rows' horizontal padding (`px_1` on both sides).
const ROW_PADDING: f32 = 8.0;

/// How the rows and their scrollbars share the place of the list.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Room {
    /// The width of a row.
    row: f32,
    /// The columns are wider than the panel: a scrollbar has a strip of its
    /// own below the rows, or it would cover the last one.
    sideways: bool,
}

impl Room {
    /// For columns `columns` wide and rows `rows` high together.
    fn new(columns: f32, rows: f32, viewport: Size<Pixels>) -> Self {
        let (width, height) = (f32::from(viewport.width), f32::from(viewport.height));
        let columns = ICON_COLUMN + ROW_PADDING + columns;
        // Columns stretched to the panel may be a rounding error wider.
        let sideways = columns > width + 0.5;
        let tall = rows > height - views::SCROLLBAR;
        Self {
            row: match sideways {
                // Scrolled to the end, the last column is clear of the
                // other scrollbar.
                true if tall => columns + views::SCROLLBAR,
                true => columns,
                false => width,
            },
            sideways,
        }
    }
}

impl Shown {
    /// Sizes and aligns a cell.
    fn place<E: Styled>(&self, cell: E) -> E {
        let cell = cell.flex_none().w(px(self.width));
        match self.column.align {
            dc_config::Align::Left => cell.px_1(),
            dc_config::Align::Right => cell.flex().justify_end().pl_1().pr_2(),
            dc_config::Align::Center => cell.flex().justify_center().px_1(),
        }
    }
}

/// The plugin fields that `shown` needs, each once.
fn plugin_fields(shown: &[Shown]) -> Vec<PluginField> {
    let mut fields = Vec::new();
    for field in shown.iter().flat_map(|c| c.column.plugin_fields()) {
        if !fields.contains(&field) {
            fields.push(field);
        }
    }
    fields
}

/// What to ask for `row`, if something is missing.
fn job(index: usize, row: &crate::model::Row, fields: &[PluginField]) -> Option<Job> {
    let missing = |field: &&PluginField| row.value(**field).is_none() && !row.gone;
    let fields: Vec<PluginField> = fields.iter().filter(missing).copied().collect();
    (!fields.is_empty()).then(|| Job {
        index,
        entry: row.entry.clone(),
        fields,
    })
}

/// Dragging a column border.
struct Resize {
    column: Sizing,
    start_x: Pixels,
    start_width: f32,
    width: f32,
}

fn cell(text: String) -> gpui::Div {
    div()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .child(SharedString::from(text))
}

impl Render for FilePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let font = crate::fonts::font(crate::fonts::Place::Main, cx);
        if font != self.font {
            self.font = font;
        }
        self.check_rename(window, cx);
        self.show_gone(cx);
        self.sort_by_state(cx);
        let active = self.active;
        let scale = window.scale_factor().ceil().max(1.0) as u32;
        let count = self.model.len();
        let theme = cx.theme().clone();
        // Upstream `gQuickFilterAutoHide` off: the bar of an active filter
        // stays when the cursor moves on.
        let quick = self.quick.clone().or_else(|| {
            (!Config::get(cx).settings.quick_search.filter_auto_hide)
                .then(|| self.model.filter())
                .flatten()
                .map(|text| Quick {
                    text: text.to_owned(),
                    filter: true,
                })
        });
        let drop_border = theme.list_active_border;
        let shown = std::rc::Rc::new(self.shown_columns(cx));
        let shown_rows = shown.clone();
        let fields = plugin_fields(&shown);
        if self.model.sort().by_plugin() {
            self.want_shown_values(0..0, &[], cx);
        }
        let room = Room::new(
            shown.iter().map(|c| c.width).sum(),
            count as f32 * self.row_height(),
            self.viewport,
        );
        let width = room.row;
        let list = match self.view {
            PanelView::Brief => self.render_brief(active, scale, window, cx),
            PanelView::Thumbnails => self.render_thumbnails(active, scale, cx),
            PanelView::Columns => div()
                .size_full()
                .flex()
                .flex_col()
                .child(
                    uniform_list(
                        "rows",
                        count,
                        cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                            if !fields.is_empty() {
                                this.want_shown_values(range.clone(), &fields, cx);
                            }
                            range
                                .map(|index| {
                                    this.render_row(index, active, scale, &shown_rows, width, cx)
                                })
                                .collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(&self.scroll)
                    .with_horizontal_sizing_behavior(
                        gpui::ListHorizontalSizingBehavior::Unconstrained,
                    )
                    .w_full()
                    .flex_1()
                    .min_h_0(),
                )
                .child(Scrollbar::vertical(&self.scroll).mode(ScrollbarMode::Always))
                .when(room.sideways, |list| {
                    list.child(
                        div()
                            .relative()
                            .flex_none()
                            .w_full()
                            .h(px(views::SCROLLBAR))
                            .child(
                                Scrollbar::horizontal(&self.scroll)
                                    .viewport_from_layout()
                                    .mode(ScrollbarMode::Always),
                            ),
                    )
                })
                .into_any_element(),
        };
        div()
            .id("file-panel")
            // The panel's own keys are not for a name being typed.
            .key_context(match self.renaming {
                Some(_) => crate::keymap::RENAMING,
                None => FILE_PANEL,
            })
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(Look::new(&Config::get(cx).settings.panel_colors, &theme).background(active))
            .map(|panel| self.font.apply(panel))
            .on_key_down(cx.listener(Self::on_key_down))
            // A click anywhere in the panel (also below the rows) makes it
            // the active one.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    if this.press.is_none() {
                        this.mouse_ends_rename(cx);
                    }
                    this.take_focus(window, cx)
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    // A row under the pointer has had the event already.
                    this.pressed_beside = this.press.is_none();
                    this.take_focus(window, cx)
                }),
            )
            // The side buttons (upstream `MainControlMouseDown`,
            // `mbExtra1`, `mbExtra2`).
            .on_mouse_down(
                MouseButton::Navigate(gpui::NavigationDirection::Back),
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    this.take_focus(window, cx);
                    this.history_back(cx)
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(gpui::NavigationDirection::Forward),
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    this.take_focus(window, cx);
                    this.history_forward(cx)
                }),
            )
            // Ctrl+wheel (upstream `DoMouseWheelUp`, `gFonts[dcfMain]`).
            .on_scroll_wheel(
                cx.listener(|this, event: &gpui::ScrollWheelEvent, window, cx| {
                    this.cancel_rename(window, cx);
                    if !event.modifiers.secondary() {
                        return;
                    }
                    let lines = f32::from(event.delta.pixel_delta(px(20.0)).y) / 20.0;
                    this.zoomed += lines;
                    if this.zoomed.abs() >= 1.0 {
                        cx.emit(PanelEvent::Zoom(this.zoomed > 0.0));
                        this.zoomed = 0.0;
                    }
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, e: &MouseUpEvent, _, cx| this.on_mouse_up(e, cx)),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, e: &MouseUpEvent, _, cx| this.on_mouse_up(e, cx)),
            )
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.border_1().border_color(drop_border)
            })
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.on_drop(None, paths, window, cx)
            }))
            .on_action(cx.listener(|this, _: &act::RenamePrevious, window, cx| {
                this.rename_neighbour(false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &act::RenameNext, window, cx| {
                this.rename_neighbour(true, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &act::RenameCancel, window, cx| {
                    this.cancel_rename(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &act::CursorUp, _, cx| {
                if !this.quick_next(false, cx) {
                    this.step(Step::Up, false, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &act::CursorDown, _, cx| {
                if !this.quick_next(true, cx) {
                    this.step(Step::Down, false, cx)
                }
            }))
            .on_action(
                cx.listener(|this, _: &act::PageUp, _, cx| this.step(Step::PageUp, false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &act::PageDown, _, cx| this.step(Step::PageDown, false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &act::CursorLeft, _, cx| this.step(Step::Left, false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &act::CursorRight, _, cx| this.step(Step::Right, false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &act::SelectLeft, _, cx| this.step(Step::Left, true, cx)),
            )
            .on_action(
                cx.listener(|this, _: &act::SelectRight, _, cx| this.step(Step::Right, true, cx)),
            )
            .on_action(cx.listener(|this, _: &act::Home, _, cx| this.move_to(0, false, cx)))
            .on_action(cx.listener(|this, _: &act::End, _, cx| this.move_to(usize::MAX, false, cx)))
            .on_action(cx.listener(|this, _: &act::SelectUp, _, cx| this.step(Step::Up, true, cx)))
            .on_action(
                cx.listener(|this, _: &act::SelectDown, _, cx| this.step(Step::Down, true, cx)),
            )
            .on_action(
                cx.listener(|this, _: &act::SelectPageUp, _, cx| this.step(Step::PageUp, true, cx)),
            )
            .on_action(cx.listener(|this, _: &act::SelectPageDown, _, cx| {
                this.step(Step::PageDown, true, cx)
            }))
            .on_action(cx.listener(|this, _: &act::SelectHome, _, cx| this.move_to(0, true, cx)))
            .on_action(
                cx.listener(|this, _: &act::SelectEnd, _, cx| this.move_to(usize::MAX, true, cx)),
            )
            .on_action(cx.listener(|this, _: &act::ToggleSelectDown, _, cx| {
                let row = this.model.cursor();
                this.model.toggle_selected(row);
                this.move_by(1, false, cx);
            }))
            .on_action(cx.listener(|this, _: &act::ToggleSelect, _, cx| {
                // Upstream: Space on an unselected directory also
                // calculates its size (`ucolumnsfileview.pas:1210`).
                let row = this.model.cursor();
                if !this.model.is_selected(row)
                    && let Some(entry) = this.model.cursor_row().map(|row| row.entry.clone())
                {
                    this.calc_dir_sizes(vec![entry], cx);
                }
                this.model.toggle_selected(row);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &act::Activate, _, cx| {
                this.quick = this.quick.take().filter(|q| q.filter);
                this.activate(cx)
            }))
            .on_action(cx.listener(|this, _: &act::Parent, _, cx| {
                if this.quick.is_some() {
                    this.quick_backspace(cx);
                } else {
                    this.go_parent(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &act::SwitchPanel, _, cx| {
                this.quick = None;
                cx.emit(PanelEvent::SwitchPanel);
            }))
            .on_action(cx.listener(|this, _: &act::Cancel, _, cx| {
                if this.loading || this.opening.is_some() {
                    this.stop_loading(cx);
                } else if !this.close_quick(true, cx) {
                    cx.propagate();
                }
            }))
            .when(Config::get(cx).settings.layout.column_header, |panel| {
                panel.child(match self.view {
                    PanelView::Columns => self.render_header(&shown, width, cx).into_any_element(),
                    _ => self.render_sort_header(cx).into_any_element(),
                })
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(self.measure(cx))
                    .child(list),
            )
            .when_some(quick, |panel, quick| {
                panel.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .px_2()
                        .border_t_1()
                        .border_color(theme.border)
                        .bg(theme.secondary)
                        .child(if quick.filter {
                            tr("Filter:")
                        } else {
                            tr("Search:")
                        })
                        .child(div().text_color(theme.accent_foreground).child(quick.text)),
                )
            })
    }
}

/// The flat view's listing (upstream `TFileSystemListOperation.FlatView`):
/// every non-directory below `dir`, named by its path relative to `dir`;
/// links to directories are not entered. Not watched: the panel lists
/// again after its own operations.
/// A Find Files result list in the panel: each file as it is now
/// (deleted ones drop out), named by its path relative to `dir`.
fn list_results(dir: &Path, results: &[PathBuf], send: &dyn Fn(Loaded) -> bool) {
    for chunk in results.chunks(BATCH) {
        let entries: Vec<FileEntry> = chunk
            .iter()
            .filter_map(|rel| {
                let mut entry = dc_vfs_local::stat_entry(&dir.join(rel)).ok()?;
                entry.name = rel.clone().into_os_string();
                Some(entry)
            })
            .collect();
        if !send(Loaded::Batch(entries)) {
            return;
        }
    }
}

/// [`list_results`] elsewhere: the folders of the files are listed again.
fn list_found(
    source: &dyn FileSource,
    dir: &Path,
    results: &[PathBuf],
    control: &Control,
    send: &dyn Fn(Loaded) -> bool,
) {
    let mut folders: std::collections::BTreeMap<&Path, HashSet<&OsStr>> = Default::default();
    for path in results {
        if let Some(name) = path.file_name() {
            let folder = path.parent().unwrap_or(Path::new(""));
            folders.entry(folder).or_default().insert(name);
        }
    }
    for (folder, names) in folders {
        if control.is_cancelled() {
            return;
        }
        let listing = match source.list_with(&dir.join(folder), BATCH, control) {
            Ok(listing) => listing,
            Err(err) => {
                tracing::debug!("results: {err}");
                continue;
            }
        };
        for batch in listing.flatten() {
            let found = batch.into_iter().filter(|e| names.contains(&*e.name));
            let entries = found.map(|entry| FileEntry {
                name: folder.join(&entry.name).into_os_string(),
                ..entry
            });
            if !send(Loaded::Batch(entries.collect())) {
                return;
            }
        }
    }
}

fn list_flat(
    source: &dyn FileSource,
    dir: &Path,
    control: &Control,
    send: &dyn Fn(Loaded) -> bool,
) {
    let mut pending = vec![PathBuf::new()];
    while let Some(rel) = pending.pop() {
        if control.is_cancelled() {
            return;
        }
        let listing = match source.list_with(&dir.join(&rel), BATCH, control) {
            Ok(listing) => listing,
            Err(err) if rel.as_os_str().is_empty() => {
                send(Loaded::Failed(err.to_string()));
                return;
            }
            Err(err) => {
                tracing::debug!("flat view: {err}");
                continue;
            }
        };
        for batch in listing {
            let batch = match batch {
                Ok(batch) => batch,
                Err(err) => {
                    tracing::debug!("flat view: {err}");
                    continue;
                }
            };
            let mut files = Vec::with_capacity(batch.len());
            for mut entry in batch {
                let path = rel.join(&entry.name);
                if entry.kind == EntryKind::Dir {
                    pending.push(path);
                } else {
                    entry.name = path.into_os_string();
                    files.push(entry);
                }
            }
            if !files.is_empty() && !send(Loaded::Batch(files)) {
                return;
            }
        }
    }
}

/// Opens the source if needed, starts watching, and lists `location`;
/// sends everything to `sender`. Runs on its own thread.
fn list_location(
    location: Location,
    source: Option<Arc<dyn FileSource>>,
    flat: Option<Flat>,
    watch_filter: WatchFilter,
    control: &Control,
    sender: mpsc::UnboundedSender<Loaded>,
) {
    let send = |message| sender.unbounded_send(message).is_ok();
    let source = match source {
        Some(source) => source,
        None => match location.open_source() {
            Ok(source) => {
                send(Loaded::Source(source.clone()));
                source
            }
            Err(err) => {
                send(Loaded::Failed(format!("{location}: {err}")));
                return;
            }
        },
    };
    let mut dir = location.source_path().to_owned();
    if let Some(server) = location.server()
        && dir.as_os_str().is_empty()
    {
        match dc_vfs_net::Network::global().home(server, control) {
            Ok(home) => {
                dir = home.clone();
                send(Loaded::Home(home));
            }
            Err(err) => {
                send(Loaded::Failed(format!("{location}: {err}")));
                return;
            }
        }
    }
    match flat {
        Some(Flat::Walk) => {
            list_flat(&*source, &dir, control, &send);
            send(Loaded::Done);
            return;
        }
        Some(Flat::Results(results)) => {
            match location {
                Location::Local(_) => list_results(&dir, &results, &send),
                _ => list_found(&*source, &dir, &results, control, &send),
            }
            send(Loaded::Done);
            return;
        }
        None => {}
    }
    // Watch first, so nothing that changes during the listing is missed;
    // the panel holds changes back until the listing is done.
    if !watch_filter.is_empty() && source.capabilities().contains(dc_core::Capabilities::WATCH) {
        let watch_sender = sender.clone();
        let watch_dir = dir.clone();
        let sink = Box::new(move |events: Vec<WatchEvent>| {
            let message = changes(&watch_dir, events);
            let _ = watch_sender.unbounded_send(message);
        });
        match source.watch(&dir, watch_filter, sink) {
            Ok(watch) => {
                send(Loaded::Watching(watch));
            }
            Err(err) => tracing::debug!(dir = %dir.display(), "no watch: {err}"),
        }
    }
    // A plugin's own path does not say which plugin.
    let message = |err: dc_core::SourceError| match err {
        dc_core::SourceError::Io { source, .. }
            if location.plugin().is_some() || location.git().is_some() =>
        {
            format!("{location}: {source}")
        }
        err => err.to_string(),
    };
    let listing = match source.list_with(&dir, BATCH, control) {
        Ok(listing) => listing,
        Err(err) => {
            send(Loaded::Failed(message(err)));
            return;
        }
    };
    for batch in listing {
        match batch {
            Ok(batch) => {
                if !send(Loaded::Batch(batch)) {
                    return;
                }
            }
            // The rest of the folder is missing: say so.
            Err(err) if location.is_remote() => {
                send(Loaded::Failed(message(err)));
                return;
            }
            Err(err) => tracing::debug!("listing: {err}"),
        }
    }
    send(Loaded::Done);
}

/// Turns watcher events into entries to add or update and names to drop.
fn changes(dir: &Path, events: Vec<WatchEvent>) -> Loaded {
    let mut upserts = Vec::new();
    let mut removed = Vec::new();
    let mut stat = |name: OsString, removed: &mut Vec<OsString>| match dc_vfs_local::stat_entry(
        &dir.join(&name),
    ) {
        Ok(entry) => upserts.push(entry),
        Err(_) => removed.push(name),
    };
    for event in events {
        match event {
            WatchEvent::Created(name) | WatchEvent::Changed(name) => stat(name, &mut removed),
            WatchEvent::Deleted(name) => removed.push(name),
            WatchEvent::Renamed { from, to } => {
                removed.push(from);
                stat(to, &mut removed);
            }
            WatchEvent::SelfDeleted => return Loaded::Gone,
            WatchEvent::NeedReload => return Loaded::Reload,
        }
    }
    // A name both removed and re-created (rename onto it) stays.
    removed.retain(|name| !upserts.iter().any(|entry: &FileEntry| &entry.name == name));
    Loaded::Changes { upserts, removed }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrollbars_do_not_cover_files() {
        let view = gpui::size(px(500.0), px(200.0));
        // The columns fit: the rows are as wide as the panel.
        let fits = Room::new(400.0, 1000.0, view);
        assert_eq!((fits.row, fits.sideways), (500.0, false));
        let start = ICON_COLUMN + ROW_PADDING;
        assert!(!Room::new(500.0 - start, 1000.0, view).sideways);
        // They do not, with few files and with many.
        let few = Room::new(600.0, 100.0, view);
        assert_eq!((few.row, few.sideways), (600.0 + start, true));
        let many = Room::new(600.0, 1000.0, view);
        assert_eq!(many.row, 600.0 + start + views::SCROLLBAR);
    }
}
