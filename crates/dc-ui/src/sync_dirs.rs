// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The Synchronize directories window (`cm_SyncDirs`, upstream
//! `doublecmd/src/fsyncdirsdlg.pas`). Comparing runs on a thread
//! ([`dc_core::sync::Tree::scan`], contents through
//! [`dc_vfs_local::same::same_content`]); Synchronize turns the shown rows
//! into copy, delete and mkdir operations in the operation queue, and
//! compares again when the last one is done.

use std::{collections::BTreeSet, ffi::OsString, sync::Arc};

use dc_core::{
    Control, MaskList,
    options::FileExists,
    sync::Side,
    sync::{Filter, Flags, Row, Selected, SideFile, Sides, SortBy, State, Step, SyncFlags, Tree},
};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    AnyWindowHandle, App, AppContext as _, ClickEvent, Context, Entity, FocusHandle, KeyDownEvent,
    MouseButton, MouseDownEvent, Render, SharedString, Subscription, UniformListScrollHandle,
    WeakEntity, Window, div, prelude::*, px, size, uniform_list,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Root, TitleBar,
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
    menu::{ContextMenuExt as _, PopupMenuItem},
};

use crate::{
    buttons::{ButtonIcon, ButtonRow, icon_button},
    config::Config,
    dialog::button,
    format,
    git_tree::{self, Tracked, TrackedFiles},
    i18n::{tr, trf},
    location::Location,
    ops::{self, Planned, Target, Transfer},
    workspace::Workspace,
};

const ROW: f32 = 22.0;
const SIZE_W: f32 = 80.0;
const DATE_W: f32 = 124.0;
const MID_W: f32 = 44.0;

impl Workspace {
    /// `cm_SyncDirs`: compares the two panels' folders (upstream: the
    /// active panel is left only if it is the left one).
    pub(crate) fn open_sync_dirs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let left = self.side_panel(crate::workspace::SideId::Left).clone();
        let right = self.side_panel(crate::workspace::SideId::Right).clone();
        let names = |p: &Entity<crate::panel::FilePanel>, cx: &App| {
            p.read(cx)
                .model()
                .selected_names()
                .map(|n| n.to_string_lossy().into_owned())
                .collect()
        };
        let selected = Selected {
            left: names(&left, cx),
            right: names(&right, cx),
        };
        let locations = (
            left.read(cx).location().clone(),
            right.read(cx).location().clone(),
        );
        self.open_sync_window(locations, selected, false, window, cx);
    }

    /// Opens the window with these two folders, and compares them at once.
    pub(crate) fn compare_dirs(
        &mut self,
        sides: (Location, Location),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_sync_window(sides, Selected::default(), true, window, cx);
    }

    fn open_sync_window(
        &mut self,
        locations: (Location, Location),
        selected: Selected,
        compare: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = cx.entity().downgrade();
        let main_window = window.window_handle();
        let bounds = gpui::Bounds::centered(None, size(px(1100.0), px(720.0)), cx);
        let opened = cx.open_window(
            crate::chrome::window_options(bounds, size(px(760.0), px(420.0))),
            |window, cx| {
                window.set_window_title(tr("Synchronize directories — RR Commander"));
                let view = cx.new(|cx| {
                    let mut view =
                        SyncWindow::new(workspace, main_window, locations, selected, window, cx);
                    if compare {
                        view.filter.equal = false;
                        view.compare(window, cx);
                    }
                    view
                });
                cx.new(|cx| Root::new(view, window, cx))
            },
        );
        if let Err(err) = opened {
            tracing::error!("cannot open the Synchronize directories window: {err:#}");
        }
    }
}

/// The question before synchronizing (upstream `TfrmSyncDirsPerformDlg`).
struct Confirm {
    count: dc_core::sync::SyncCount,
    flags: SyncFlags,
    confirm_overwrites: bool,
}

enum Message {
    Progress(String),
    /// The tree and the folders it was made from.
    Done(Result<Box<(Tree, Location, Location)>, String>),
}

/// The window.
pub struct SyncWindow {
    workspace: WeakEntity<Workspace>,
    main_window: AnyWindowHandle,
    /// This window.
    own_window: AnyWindowHandle,
    focus: FocusHandle,
    left: Entity<InputState>,
    right: Entity<InputState>,
    masks: Entity<InputState>,
    selected_in_panels: Selected,
    flags: Flags,
    filter: Filter,
    /// The compared tree and the folders it came from.
    tree: Option<(Tree, Location, Location)>,
    rows: Vec<Row>,
    marked: BTreeSet<usize>,
    cursor: usize,
    anchor: usize,
    sort: (SortBy, bool),
    control: Option<Control>,
    confirm: Option<Confirm>,
    /// Synchronize steps still in the queue.
    pending: usize,
    status: SharedString,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl SyncWindow {
    fn new(
        workspace: WeakEntity<Workspace>,
        main_window: AnyWindowHandle,
        (left, right): (Location, Location),
        selected_in_panels: Selected,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = Vec::new();
        let mut input = |text: String, cx: &mut Context<Self>| {
            let state = cx.new(|cx| InputState::new(window, cx).default_value(text));
            subscriptions.push(cx.subscribe_in(
                &state,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.compare(window, cx);
                    }
                },
            ));
            state
        };
        let left = input(left.to_string(), cx);
        let right = input(right.to_string(), cx);
        let masks = input("*".to_owned(), cx);
        Self {
            workspace,
            main_window,
            own_window: window.window_handle(),
            focus: cx.focus_handle(),
            left,
            right,
            masks,
            selected_in_panels,
            // Upstream defaults (`gSyncDirs*`): subdirs on.
            flags: Flags {
                subdirs: true,
                ..Flags::default()
            },
            filter: Filter::default(),
            tree: None,
            rows: Vec::new(),
            marked: BTreeSet::new(),
            cursor: 0,
            anchor: 0,
            sort: (SortBy::Name, false),
            control: None,
            confirm: None,
            pending: 0,
            status: tr("Compare to see the differences").into(),
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    /// The two folders. Only a guess by the names, as it runs for every
    /// frame.
    fn guessed(&self, cx: &App) -> [Location; 2] {
        let base = Location::Local("/".into());
        [&self.left, &self.right].map(|input| Location::guess(&input.read(cx).value(), &base))
    }

    // --- comparing -----------------------------------------------------------------

    fn compare(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.control.is_some() {
            return;
        }
        let texts = [&self.left, &self.right].map(|input| input.read(cx).value().to_string());
        let flags = self.flags;
        let masks = MaskList::new(&self.masks.read(cx).value());
        let selected = self.selected_in_panels.clone();
        let control = Control::new();
        self.control = Some(control.clone());
        self.confirm = None;
        self.status = tr("Comparing…").into();
        cx.notify();
        let (sender, mut receiver) = mpsc::unbounded::<Message>();
        std::thread::Builder::new()
            .name("sync-dirs".into())
            .spawn(move || {
                let result = locations(&texts).and_then(|(left, right)| {
                    let flags = possible(flags, &left, &right);
                    scan(&left, &right, flags, &masks, &selected, &control, &sender)
                        .map(|tree| Box::new((tree, left, right)))
                });
                let _ = sender.unbounded_send(Message::Done(result));
            })
            .ok();
        cx.spawn(async move |this, cx| {
            while let Some(message) = receiver.next().await {
                let alive = this.update(cx, |this, cx| {
                    match message {
                        Message::Progress(text) => this.status = text.into(),
                        Message::Done(result) => {
                            this.control = None;
                            match result {
                                Ok(compared) => {
                                    let (mut tree, left, right) = *compared;
                                    tree.sort(this.sort.0, this.sort.1);
                                    this.tree = Some((tree, left, right));
                                    this.refilter();
                                }
                                Err(err) => this.status = err.into(),
                            }
                        }
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// The shown rows from the tree and the Show buttons.
    fn refilter(&mut self) {
        self.rows = match &self.tree {
            Some((tree, ..)) => tree.rows(self.filter),
            None => Vec::new(),
        };
        self.marked.clear();
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
        self.anchor = self.cursor;
        self.status = self.summary().into();
    }

    /// Upstream's status line: counts by state.
    fn summary(&self) -> String {
        let Some((tree, left, right)) = &self.tree else {
            return String::new();
        };
        let mut files = 0;
        let mut by = [0usize; 5];
        for &row in &self.rows {
            if row.file.is_none() {
                continue;
            }
            files += 1;
            match tree.rec(row).state {
                State::Equal => by[0] += 1,
                State::NotEqual => by[1] += 1,
                State::CopyToLeft => by[2] += 1,
                State::CopyToRight => by[3] += 1,
                State::Unknown => by[4] += 1,
                _ => {}
            }
        }
        if left.git().is_some() || right.git().is_some() {
            return trf!(
                "Files: {files}  equal: {}  different: {}  only left: {}  only right: {}  not \
                 compared: {}",
                files,
                by[0],
                by[1],
                by[3],
                by[2],
                by[4]
            );
        }
        trf!(
            "Files: {files}  equal: {}  different: {}  newer right: {}  newer left: {}  unknown: {}",
            files,
            by[0],
            by[1],
            by[2],
            by[3],
            by[4]
        )
    }

    // --- selection and actions --------------------------------------------------------

    /// The marked rows, or the cursor's.
    fn targets(&self) -> Vec<usize> {
        if self.marked.is_empty() {
            (self.cursor < self.rows.len())
                .then_some(self.cursor)
                .into_iter()
                .collect()
        } else {
            self.marked.iter().copied().collect()
        }
    }

    fn set_action(&mut self, action: State, cx: &mut Context<Self>) {
        let targets = self.targets();
        if let Some((tree, ..)) = &mut self.tree {
            tree.set_action(&self.rows, &targets, action);
        }
        cx.notify();
    }

    fn next_action(&mut self, indexes: Vec<usize>, cx: &mut Context<Self>) {
        if let Some((tree, ..)) = &mut self.tree {
            tree.next_action(&self.rows, &indexes);
        }
        cx.notify();
    }

    fn click_row(
        &mut self,
        index: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        let m = event.modifiers;
        if m.shift {
            let (a, b) = (self.anchor.min(index), self.anchor.max(index));
            if !m.control {
                self.marked.clear();
            }
            self.marked.extend(a..=b);
        } else if m.control {
            if !self.marked.remove(&index) {
                self.marked.insert(index);
            }
            self.anchor = index;
        } else {
            self.marked.clear();
            self.anchor = index;
            if event.click_count >= 2 {
                self.compare_files(index, cx);
            }
        }
        self.cursor = index;
        cx.notify();
    }

    fn move_cursor(&mut self, to: usize, extend: bool, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let to = to.min(self.rows.len() - 1);
        if extend {
            let (a, b) = (self.anchor.min(to), self.anchor.max(to));
            self.marked = (a..=b).collect();
        } else {
            self.marked.clear();
            self.anchor = to;
        }
        self.cursor = to;
        self.scroll
            .scroll_to_item(to, gpui::ScrollStrategy::Nearest);
        cx.notify();
    }

    /// The full paths of `row`'s file on each side, when both are local.
    fn local_paths(&self, index: usize) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
        let (tree, left, right) = self.tree.as_ref()?;
        let row = *self.rows.get(index)?;
        let rel = tree.path(row);
        Some((
            dc_core::sync::full_path(left.local_dir()?, &rel),
            dc_core::sync::full_path(right.local_dir()?, &rel),
        ))
    }

    /// Double click / "Compare": the external diff tool on both files.
    fn compare_files(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some((tree, ..)) = &self.tree else {
            return;
        };
        let Some(&row) = self.rows.get(index) else {
            return;
        };
        let rec = tree.rec(row);
        if rec.is_dir || rec.left.is_none() || rec.right.is_none() || rec.state == State::Equal {
            return;
        }
        let sides = self.tree.as_ref().map(|(_, l, r)| [l, r]);
        if sides.is_some_and(|sides| sides.iter().any(|side| side.git().is_some())) {
            return self.compare_versions(index, cx);
        }
        let Some((a, b)) = self.local_paths(index) else {
            self.status = tr("Comparing files in archives is not supported yet").into();
            return cx.notify();
        };
        self.with_workspace(cx, move |workspace, cx| {
            workspace.run_differ(&[a, b], false, cx)
        });
    }

    /// The file of `index` on `side`: its folder and name.
    fn file_at(&self, index: usize, side: Side) -> Option<(Location, OsString)> {
        let (tree, left, right) = self.tree.as_ref()?;
        let row = *self.rows.get(index)?;
        let rec = tree.rec(row);
        if rec.is_dir || rec.side(side).is_none() {
            return None;
        }
        let base = if side == Side::Left { left } else { right };
        let path = tree.path(row);
        let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        Some((below(base, dir), OsString::from(&rec.name)))
    }

    /// The external diff tool with a file of a commit on at least one side.
    fn compare_versions(&mut self, index: usize, cx: &mut Context<Self>) {
        let sides = [Side::Left, Side::Right].map(|side| self.file_at(index, side));
        let [Some(left), Some(right)] = sides else {
            return;
        };
        let work = crate::location::file_task(move || {
            let path = |(dir, name): (Location, OsString)| dir.child(&name).file_to_compare();
            Ok::<_, String>([path(left)?, path(right)?])
        });
        cx.spawn(async move |this, cx| {
            let paths = work.await;
            this.update(cx, |this, cx| match paths {
                Ok(paths) => this.with_workspace(cx, move |workspace, cx| {
                    workspace.run_differ(&paths, false, cx)
                }),
                Err(err) => {
                    this.status = err.into();
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// "View left" / "View right": the same as F3 in a panel.
    fn view(&mut self, side: Side, cx: &mut Context<Self>) {
        if let Some((dir, name)) = self.file_at(self.cursor, side)
            && dir.git().is_some()
        {
            let file = crate::copies::Original {
                dir,
                name,
                size: 0,
                modified: None,
            };
            let workspace = self.workspace.clone();
            self.main_window
                .update(cx, |_, window, cx| {
                    let view = |workspace: &mut Workspace, cx: &mut Context<Workspace>| {
                        workspace.view_or_edit_copy(file, false, window, cx)
                    };
                    workspace.update(cx, view).ok();
                })
                .ok();
            return;
        }
        let Some((a, b)) = self.local_paths(self.cursor) else {
            return;
        };
        let path = if side == Side::Left { a } else { b };
        let what = path.display().to_string();
        let tools = crate::toolbar::Tools::get(cx);
        let started = crate::location::off_ui(move || {
            if path.is_file() {
                tools
                    .act("view", &path)
                    .unwrap_or_else(|| tools.view_or_edit(&path, false))
            } else {
                Ok(())
            }
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Err(err)) = started.await {
                this.update(cx, |this, cx| {
                    this.status = format!("{what}: {err}").into();
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn with_workspace(
        &self,
        cx: &mut App,
        f: impl FnOnce(&mut Workspace, &mut Context<Workspace>) + 'static,
    ) {
        let workspace = self.workspace.clone();
        self.main_window
            .update(cx, |_, _, cx| {
                workspace.update(cx, f).ok();
            })
            .ok();
    }

    fn sort_by(&mut self, by: SortBy, cx: &mut Context<Self>) {
        self.sort = if self.sort.0 == by {
            (by, !self.sort.1)
        } else {
            (by, false)
        };
        if let Some((tree, ..)) = &mut self.tree {
            tree.sort(self.sort.0, self.sort.1);
        }
        self.refilter();
        cx.notify();
    }

    // --- synchronizing -------------------------------------------------------------

    fn ask_synchronize(&mut self, cx: &mut Context<Self>) {
        let Some((tree, ..)) = &self.tree else {
            return;
        };
        if self.control.is_some() || self.pending > 0 {
            return;
        }
        let count = tree.count(&self.rows);
        let flags = SyncFlags {
            copy_to_left: count.copy_to_left > 0,
            copy_to_right: count.copy_to_right > 0,
            delete_left: count.delete_left > 0,
            delete_right: count.delete_right > 0,
        };
        if flags == SyncFlags::default() {
            self.status = tr("Nothing to synchronize").into();
            return cx.notify();
        }
        // git cannot bring back what was never committed.
        let from_git = self
            .tree
            .as_ref()
            .is_some_and(|(_, left, right)| left.git().is_some() || right.git().is_some());
        self.confirm = Some(Confirm {
            count,
            flags,
            confirm_overwrites: from_git,
        });
        cx.notify();
    }

    /// Queues the steps (upstream `TSyncDirsSynchronizer.sync`).
    fn synchronize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(confirm) = self.confirm.take() else {
            return;
        };
        let Some((tree, left, right)) = &self.tree else {
            return;
        };
        let steps = tree.plan(&self.rows, confirm.flags);
        let mut settings = Config::get(cx).settings.file_operations.clone();
        if !confirm.confirm_overwrites {
            settings.file_exists = FileExists::Overwrite;
        }
        let trash = settings.use_trash;
        let side = |s: Side| if s == Side::Left { left } else { right };
        let mut planned = Vec::new();
        for step in steps {
            let result = match step {
                Step::MakeDir { side: s, path } => match side(s) {
                    // Packing creates the folders inside archives.
                    Location::Archive { .. } => continue,
                    dir => ops::plan_mkdir(dir, &path).map(|(p, _)| p),
                },
                Step::Copy { to, dir, names } => {
                    let names: Vec<OsString> = names.into_iter().map(OsString::from).collect();
                    ops::plan_transfer(
                        Transfer::Copy,
                        &below(side(to.other()), &dir),
                        &names,
                        &Target::Into(below(side(to), &dir)),
                        &settings,
                    )
                }
                Step::Delete {
                    side: s,
                    dir,
                    names,
                } => {
                    let names: Vec<OsString> = names.into_iter().map(OsString::from).collect();
                    let dir = below(side(s), &dir);
                    let trash = trash && dir.local_dir().is_some();
                    ops::plan_delete(&dir, &names, trash, &settings)
                }
            };
            match result {
                Ok(p) => planned.push(p),
                Err(err) => {
                    self.status = trf!("Not synchronized: {err}", err).into();
                    return cx.notify();
                }
            }
        }
        self.queue(planned, window, cx);
    }

    fn queue(&mut self, planned: Vec<Planned>, _: &mut Window, cx: &mut Context<Self>) {
        let count = planned.len();
        if count == 0 {
            return;
        }
        self.pending = count;
        self.status = trf!(
            "Synchronizing: {count} steps in the operation queue…",
            count
        )
        .into();
        cx.notify();
        let me = cx.entity().downgrade();
        self.with_workspace(cx, move |workspace, cx| {
            for p in planned {
                let me = me.clone();
                workspace.start_operation_then(
                    p,
                    // The window may be closed by now.
                    Box::new(move |cx: &mut App| {
                        me.update(cx, |this, cx| this.step_done(cx)).ok();
                    }),
                    cx,
                );
            }
        });
    }

    fn step_done(&mut self, cx: &mut Context<Self>) {
        self.pending = self.pending.saturating_sub(1);
        if self.pending == 0 {
            // Upstream updates the records as it goes; we compare again.
            self.status = tr("Synchronized; comparing again…").into();
            self.rescan(cx);
        }
        cx.notify();
    }

    /// Compare again without a window (after Synchronize).
    fn rescan(&mut self, cx: &mut Context<Self>) {
        let handle = self.own_window;
        let me = cx.entity();
        cx.defer(move |cx| {
            handle
                .update(cx, |_, window, cx| {
                    me.update(cx, |this, cx| this.compare(window, cx));
                })
                .ok();
        });
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let in_list = self.focus.is_focused(window);
        let page = 20;
        match ks.key.as_str() {
            "escape" => {
                if self.confirm.take().is_some() {
                } else if let Some(control) = self.control.take() {
                    control.cancel();
                    self.status = tr("Stopped").into();
                } else {
                    window.remove_window();
                }
            }
            "enter" if self.confirm.is_some() => self.synchronize(window, cx),
            "space" if in_list => {
                let targets = self.targets();
                self.next_action(targets, cx);
            }
            "up" if in_list => {
                let to = self.cursor.saturating_sub(1);
                self.move_cursor(to, ks.modifiers.shift, cx)
            }
            "down" if in_list => self.move_cursor(self.cursor + 1, ks.modifiers.shift, cx),
            "pageup" if in_list => {
                let to = self.cursor.saturating_sub(page);
                self.move_cursor(to, ks.modifiers.shift, cx)
            }
            "pagedown" if in_list => self.move_cursor(self.cursor + page, ks.modifiers.shift, cx),
            "home" if in_list => self.move_cursor(0, ks.modifiers.shift, cx),
            "end" if in_list => self.move_cursor(usize::MAX, ks.modifiers.shift, cx),
            "a" if in_list && ks.modifiers.control => {
                self.marked = (0..self.rows.len()).collect();
            }
            "c" if in_list && ks.modifiers.control => self.copy_rows(cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Ctrl+C: the marked rows as tab-separated text (upstream
    /// `selectionToStringList`).
    fn copy_rows(&mut self, cx: &mut Context<Self>) {
        let Some((tree, ..)) = &self.tree else {
            return;
        };
        let lines: Vec<String> = self
            .targets()
            .into_iter()
            .map(|i| {
                let row = self.rows[i];
                let rec = tree.rec(row);
                let path = tree.path(row);
                if rec.is_dir {
                    return path;
                }
                let side = |f: &Option<SideFile>| match f {
                    Some(f) => (format::exact_size(f.size), format::time(f.modified)),
                    None => (String::new(), String::new()),
                };
                let (ls, ld) = side(&rec.left);
                let (rs, rd) = side(&rec.right);
                let (ln, rn) = (
                    if rec.left.is_some() {
                        path.as_str()
                    } else {
                        ""
                    },
                    if rec.right.is_some() {
                        path.as_str()
                    } else {
                        ""
                    },
                );
                format!(
                    "{ln}\t{ls}\t{ld}\t{}\t{rd}\t{rs}\t{rn}",
                    rec.action.symbol()
                )
            })
            .collect();
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(lines.join("\n")));
    }
}

/// "1 file", "3 files".
fn files(n: usize) -> String {
    if n == 1 {
        "1 file".to_owned()
    } else {
        format!("{n} files")
    }
}

/// `rel` (`/`-separated) below `base`.
fn below(base: &Location, rel: &str) -> Location {
    rel.split('/')
        .filter(|p| !p.is_empty())
        .fold(base.clone(), |loc, part| loc.child(part.as_ref()))
}

/// The folders in the two fields. Looks at the disk.
fn locations(texts: &[String; 2]) -> Result<(Location, Location), String> {
    let base = Location::Local(crate::location::home_dir().unwrap_or_else(|| "/".into()));
    let parse = |text: &String| {
        if crate::location::is_url(text) {
            return Location::parse_url(text);
        }
        Location::parse(text, &base).ok_or_else(|| format!("{text}: not a folder"))
    };
    Ok((parse(&texts[0])?, parse(&texts[1])?))
}

/// `flags` as far as they make sense for these folders.
fn possible(mut flags: Flags, left: &Location, right: &Location) -> Flags {
    let readable = |side: &Location| side.local_dir().is_some() || side.git().is_some();
    let contents = readable(left) && readable(right);
    flags.by_content &= contents;
    if left.git().is_some() || right.git().is_some() {
        // git has no times of files.
        flags.ignore_date = true;
        flags.by_content = contents;
        flags.sizes_vary = contents;
        flags.fixed_left = left.git().is_some();
        flags.fixed_right = right.git().is_some();
    }
    flags
}

/// Opens both sides. The working folder of a commit is shown without files
/// that git ignores.
fn open_sides(
    left: &Location,
    right: &Location,
) -> Result<[Arc<dyn dc_core::FileSource>; 2], String> {
    let open = |side: &Location, other: &Location| {
        if let (Some(dir), Location::Git { version, path }) = (side.local_dir(), other)
            && let Some(tracked) = Tracked::open(dir, version, path)?
        {
            return Ok(Arc::new(TrackedFiles(tracked)) as Arc<dyn dc_core::FileSource>);
        }
        side.open_source().map_err(|err| format!("{side}: {err}"))
    };
    Ok([open(left, right)?, open(right, left)?])
}

/// The compare thread: both trees, then contents.
fn scan(
    left: &Location,
    right: &Location,
    flags: Flags,
    masks: &MaskList,
    selected: &Selected,
    control: &Control,
    sender: &mpsc::UnboundedSender<Message>,
) -> Result<Tree, String> {
    let [ls, rs] = open_sides(left, right)?;
    let sides = Sides {
        left: (ls.as_ref(), left.source_path()),
        right: (rs.as_ref(), right.source_path()),
    };
    let mut tree = Tree::scan(&sides, flags, masks, selected, control, &mut |percent| {
        let _ = sender.unbounded_send(Message::Progress(trf!("Comparing… {percent}%", percent)));
    })
    .map_err(|e| e.to_string())?;
    if flags.by_content && (left.git().is_some() || right.git().is_some()) {
        let todo = tree.unknown_files();
        let files: Vec<String> = todo.iter().map(|(_, rel, _)| rel.clone()).collect();
        let mut done = 0;
        let mut last = std::time::Instant::now();
        let mut found = |at: usize, same: bool| {
            tree.set_content_equal(todo[at].0, same);
            done += 1;
            if last.elapsed().as_millis() >= 200 {
                last = std::time::Instant::now();
                let _ = sender.unbounded_send(Message::Progress(trf!(
                    "Comparing contents… {} of {}",
                    done,
                    files.len()
                )));
            }
        };
        match (left, right) {
            (
                Location::Git { version, path },
                Location::Git {
                    version: other,
                    path: there,
                },
            ) => git_tree::compare_commits(
                (version, path),
                (other, there),
                &files,
                control,
                &mut found,
            )?,
            (Location::Git { version, path }, Location::Local(dir))
            | (Location::Local(dir), Location::Git { version, path }) => {
                git_tree::compare_with_local((version, path), dir, &files, control, &mut found)?
            }
            _ => {}
        }
        return Ok(tree);
    }
    if let (true, Some(l), Some(r)) = (flags.by_content, left.local_dir(), right.local_dir()) {
        let todo = tree.unknown_files();
        let total: u64 = todo.iter().map(|(_, _, size)| size).sum();
        let mut done = 0u64;
        let mut last = std::time::Instant::now();
        for (row, rel, _) in todo {
            let (a, b) = (
                dc_core::sync::full_path(l, &rel),
                dc_core::sync::full_path(r, &rel),
            );
            let result = dc_vfs_local::same::same_content(&a, &b, control, &mut |n| {
                done += n;
                if last.elapsed().as_millis() >= 200 {
                    last = std::time::Instant::now();
                    let _ = sender.unbounded_send(Message::Progress(trf!(
                        "Comparing contents… {} of {}",
                        format::size(done),
                        format::size(total)
                    )));
                }
            });
            match result {
                Ok(Some(equal)) => tree.set_content_equal(row, equal),
                Ok(None) => break,
                Err(err) => tracing::warn!("sync dirs: {rel}: {err}"),
            }
        }
    }
    Ok(tree)
}

impl Render for SyncWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let [left, right] = self.guessed(cx);
        // A commit is always compared by content.
        let git = left.git().is_some() || right.git().is_some();
        let every = Flags {
            by_content: true,
            ..Flags::default()
        };
        let content_ok = possible(every, &left, &right).by_content;
        let row = || div().flex().flex_row().items_center().gap_2();
        let check = |id: &'static str,
                     label: &'static str,
                     checked: bool,
                     which: fn(&mut Flags) -> &mut bool,
                     cx: &mut Context<Self>| {
            Checkbox::new(id)
                .label(label)
                .checked(checked)
                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                    *which(&mut this.flags) = *on;
                    cx.notify();
                }))
        };
        let f = self.flags;
        let options = row()
            .flex_wrap()
            .gap_4()
            .child(check(
                "only-selected",
                "only selected",
                f.only_selected,
                |f| &mut f.only_selected,
                cx,
            ))
            .child(check(
                "subdirs",
                "subdirs",
                f.subdirs,
                |f| &mut f.subdirs,
                cx,
            ))
            .child(check(
                "empty-dirs",
                "empty directories",
                f.empty_dirs,
                |f| &mut f.empty_dirs,
                cx,
            ))
            .child(check(
                "asymmetric",
                "asymmetric",
                f.asymmetric,
                |f| &mut f.asymmetric,
                cx,
            ))
            .child(
                Checkbox::new("by-content")
                    .label(tr("by content"))
                    .checked((f.by_content || git) && content_ok)
                    .disabled(!content_ok || git)
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        this.flags.by_content = *on;
                        cx.notify();
                    })),
            )
            .child(
                check(
                    "ignore-date",
                    "ignore date",
                    f.ignore_date || git,
                    |f| &mut f.ignore_date,
                    cx,
                )
                .disabled(git),
            );

        let toggle = |id: &'static str,
                      label: &'static str,
                      on: bool,
                      which: fn(&mut Filter) -> &mut bool,
                      cx: &mut Context<Self>| {
            button(&theme, id.into(), label.into(), on).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    let flag = which(&mut this.filter);
                    *flag = !*flag;
                    this.refilter();
                    cx.notify();
                },
            ))
        };
        let fl = self.filter;
        let show = row()
            .child(div().text_color(theme.muted_foreground).child(tr("Show:")))
            .child(toggle(
                "f-right",
                ">",
                fl.copy_right,
                |f| &mut f.copy_right,
                cx,
            ))
            .child(toggle("f-equal", "=", fl.equal, |f| &mut f.equal, cx))
            .child(toggle(
                "f-noteq",
                "!=",
                fl.not_equal,
                |f| &mut f.not_equal,
                cx,
            ))
            .child(toggle("f-unknown", "?", fl.unknown, |f| &mut f.unknown, cx))
            .child(toggle(
                "f-left",
                "<",
                fl.copy_left,
                |f| &mut f.copy_left,
                cx,
            ))
            .child(toggle(
                "f-dup",
                "duplicates",
                fl.duplicates,
                |f| &mut f.duplicates,
                cx,
            ))
            .child(toggle(
                "f-single",
                "singles",
                fl.singles,
                |f| &mut f.singles,
                cx,
            ));

        let busy = self.control.is_some();
        let actions = row()
            .child(
                icon_button(
                    &theme,
                    "compare",
                    if busy {
                        ButtonIcon::Stop
                    } else {
                        ButtonIcon::Compare
                    },
                    if busy { tr("Stop") } else { tr("Compare") },
                    true,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    if let Some(control) = this.control.take() {
                        control.cancel();
                        this.status = tr("Stopped").into();
                        cx.notify();
                    } else {
                        this.compare(window, cx)
                    }
                })),
            )
            .child(div().flex_1())
            .child(
                ButtonRow::new()
                    .accept(
                        icon_button(&theme, "sync", ButtonIcon::Sync, tr("Synchronize"), false)
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.ask_synchronize(cx)),
                            ),
                    )
                    .cancel(
                        icon_button(&theme, "close", ButtonIcon::Cross, tr("Close"), false)
                            .on_click(
                                cx.listener(|_, _: &ClickEvent, window, _| window.remove_window()),
                            ),
                    ),
            );

        let paths = row()
            .child(div().flex_1().child(Input::new(&self.left)))
            .child(div().w(px(140.0)).child(Input::new(&self.masks)))
            .child(div().flex_1().child(Input::new(&self.right)));

        let sort = self.sort;
        let head =
            |id: &'static str, label: &'static str, by: Option<SortBy>, cx: &mut Context<Self>| {
                let arrow = match by {
                    Some(b) if b == sort.0 => {
                        if sort.1 {
                            " ▼"
                        } else {
                            " ▲"
                        }
                    }
                    _ => "",
                };
                div()
                    .id(id)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .px_1()
                    .when(by.is_some(), |d| d.cursor_pointer())
                    .child(format!("{label}{arrow}"))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(by) = by {
                            this.sort_by(by, cx)
                        }
                    }))
            };
        let header = row()
            .gap_0()
            .h(px(ROW + 2.0))
            .px_1()
            .bg(theme.list_head)
            .border_b_1()
            .border_color(theme.border)
            .text_color(theme.muted_foreground)
            .child(
                head("h-lname", tr("Name"), Some(SortBy::Name), cx)
                    .flex_1()
                    .min_w_0(),
            )
            .child(
                head("h-lsize", tr("Size"), Some(SortBy::LeftSize), cx)
                    .w(px(SIZE_W))
                    .flex_none(),
            )
            .child(
                head("h-ldate", tr("Date"), Some(SortBy::LeftDate), cx)
                    .w(px(DATE_W))
                    .flex_none(),
            )
            .child(head("h-mid", "<=>", None, cx).w(px(MID_W)).flex_none())
            .child(
                head("h-rdate", tr("Date"), Some(SortBy::RightDate), cx)
                    .w(px(DATE_W))
                    .flex_none(),
            )
            .child(
                head("h-rsize", tr("Size"), Some(SortBy::RightSize), cx)
                    .w(px(SIZE_W))
                    .flex_none(),
            )
            .child(
                head("h-rname", tr("Name"), Some(SortBy::Name), cx)
                    .flex_1()
                    .min_w_0(),
            );

        let list = uniform_list(
            "sync-rows",
            self.rows.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                range.map(|i| this.render_row(i, cx)).collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();
        let weak = cx.entity().downgrade();
        let item = move |label: &'static str,
                         action: fn(&mut SyncWindow, &mut Context<SyncWindow>)| {
            let weak = weak.clone();
            PopupMenuItem::new(label).on_click(move |_, _, cx| {
                weak.update(cx, action).ok();
            })
        };
        let list = div()
            .id("sync-list")
            .flex_1()
            .min_h_0()
            .border_1()
            .border_color(theme.border)
            .bg(theme.colors.list)
            .child(header)
            .child(
                div()
                    .relative()
                    .size_full()
                    .child(list)
                    .child(gpui_component::scroll::Scrollbar::new(&self.scroll)),
            )
            .context_menu(move |menu, _, _| {
                menu.item(item(
                    tr("Select for copying (default direction)"),
                    |t, cx| t.set_action(State::Unknown, cx),
                ))
                .item(item(tr("Remove selection"), |t, cx| {
                    t.set_action(State::DoNothing, cx)
                }))
                .item(item(
                    tr("Select for copying -> (left to right)"),
                    |t, cx| t.set_action(State::CopyToRight, cx),
                ))
                .item(item(
                    tr("Select for copying <- (right to left)"),
                    |t, cx| t.set_action(State::CopyToLeft, cx),
                ))
                .item(item(tr("Reverse copy direction"), |t, cx| {
                    t.set_action(State::NotEqual, cx)
                }))
                .separator()
                .item(item(tr("View left"), |t, cx| t.view(Side::Left, cx)))
                .item(item(tr("View right"), |t, cx| t.view(Side::Right, cx)))
                .item(item(tr("Compare"), |t, cx| {
                    let i = t.cursor;
                    t.compare_files(i, cx)
                }))
                .separator()
                .item(item(tr("Select for deleting <- (left)"), |t, cx| {
                    t.set_action(State::DeleteLeft, cx)
                }))
                .item(item(tr("Select for deleting -> (right)"), |t, cx| {
                    t.set_action(State::DeleteRight, cx)
                }))
                .item(item(tr("Select for deleting <-> (both)"), |t, cx| {
                    t.set_action(State::DeleteBoth, cx)
                }))
            });

        let confirm = self.confirm.as_ref().map(|c| {
            let n = c.count;
            let flag = |id: &'static str,
                        label: String,
                        on: bool,
                        enabled: bool,
                        which: fn(&mut Confirm) -> &mut bool,
                        cx: &mut Context<Self>| {
                Checkbox::new(id)
                    .label(label)
                    .checked(on && enabled)
                    .disabled(!enabled)
                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                        if let Some(c) = &mut this.confirm {
                            *which(c) = *on;
                        }
                        cx.notify();
                    }))
            };
            div()
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .border_1()
                .border_color(theme.list_active_border)
                .bg(theme.secondary)
                .child(div().child(tr("Synchronize:")))
                .child(flag(
                    "c-ltr",
                    trf!(
                        "Copy left → right: {}, {} ({} bytes)",
                        files(n.copy_to_right),
                        format::size(n.copy_to_right_size),
                        format::exact_size(n.copy_to_right_size)
                    ),
                    c.flags.copy_to_right,
                    n.copy_to_right > 0,
                    |c| &mut c.flags.copy_to_right,
                    cx,
                ))
                .child(flag(
                    "c-rtl",
                    trf!(
                        "Copy right → left: {}, {} ({} bytes)",
                        files(n.copy_to_left),
                        format::size(n.copy_to_left_size),
                        format::exact_size(n.copy_to_left_size)
                    ),
                    c.flags.copy_to_left,
                    n.copy_to_left > 0,
                    |c| &mut c.flags.copy_to_left,
                    cx,
                ))
                .child(flag(
                    "c-dl",
                    trf!("Delete {} on the left", files(n.delete_left)),
                    c.flags.delete_left,
                    n.delete_left > 0,
                    |c| &mut c.flags.delete_left,
                    cx,
                ))
                .child(flag(
                    "c-dr",
                    trf!("Delete {} on the right", files(n.delete_right)),
                    c.flags.delete_right,
                    n.delete_right > 0,
                    |c| &mut c.flags.delete_right,
                    cx,
                ))
                .child(flag(
                    "c-ow",
                    tr("Confirm overwrites").to_owned(),
                    c.confirm_overwrites,
                    true,
                    |c| &mut c.confirm_overwrites,
                    cx,
                ))
                .child(
                    row().child(div().flex_1()).child(
                        ButtonRow::new()
                            .accept(
                                icon_button(&theme, "c-ok", ButtonIcon::Check, tr("OK"), true)
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.synchronize(window, cx)
                                    })),
                            )
                            .cancel(
                                icon_button(
                                    &theme,
                                    "c-cancel",
                                    ButtonIcon::Cross,
                                    tr("Cancel"),
                                    false,
                                )
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, _, cx| {
                                        this.confirm = None;
                                        cx.notify();
                                    },
                                )),
                            ),
                    ),
                )
        });

        div()
            .id("sync-dirs")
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
                    TitleBar::new().child(
                        div()
                            .flex_1()
                            .text_center()
                            .child(tr("Synchronize directories")),
                    ),
                )
            })
            .child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(paths)
                    .child(options)
                    .child(show),
            )
            .child(
                div()
                    .px_3()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(list),
            )
            .children(confirm.map(|c| div().px_3().pt_2().child(c)))
            .child(
                div().p_3().flex().flex_col().gap_2().child(actions).child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(theme.muted_foreground)
                        .child(self.status.clone()),
                ),
            )
    }
}

impl SyncWindow {
    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let Some((tree, ..)) = &self.tree else {
            return div().into_any_element();
        };
        let Some(&row) = self.rows.get(index) else {
            return div().into_any_element();
        };
        let rec = tree.rec(row);
        let cursor = index == self.cursor;
        let marked = self.marked.contains(&index);
        let base = div()
            .id(index)
            .h(px(ROW))
            .w_full()
            .px_1()
            .flex()
            .flex_row()
            .items_center()
            .when(marked, |d| d.bg(theme.list_active))
            .when(cursor, |d| {
                d.border_1().border_color(theme.list_active_border)
            })
            .when(!cursor, |d| {
                d.border_1().border_color(gpui::transparent_black())
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                    this.click_row(index, e, window, cx)
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    if !this.marked.contains(&index) {
                        this.marked.clear();
                        this.cursor = index;
                        this.anchor = index;
                    }
                    cx.notify();
                }),
            );
        let text = |t: String| {
            div()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .px_1()
                .child(t)
        };
        let symbol = if !rec.is_dir || rec.state != State::DoNothing {
            rec.action.symbol()
        } else {
            ""
        };
        let middle = div()
            .id(("mid", index))
            .w(px(MID_W))
            .flex_none()
            .flex()
            .justify_center()
            .cursor_pointer()
            .font_family(theme.mono_font_family.clone())
            .child(symbol)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let targets = if this.marked.contains(&index) {
                        this.targets()
                    } else {
                        vec![index]
                    };
                    this.next_action(targets, cx);
                }),
            );
        if rec.is_dir {
            return base
                .bg(theme.secondary)
                .font_weight(gpui::FontWeight::BOLD)
                .child(text(format!("{}/", tree.path(row))).flex_1().min_w_0())
                .child(middle)
                .child(div().flex_1())
                .into_any_element();
        }
        // Upstream colours: newer side's colour, different in red.
        let dark = theme.is_dark();
        let (left_c, right_c, unknown_c): (gpui::Hsla, gpui::Hsla, gpui::Hsla) = if dark {
            (
                gpui::rgb(0x6fb3ff).into(),
                gpui::rgb(0x7fd87f).into(),
                gpui::rgb(0xff7070).into(),
            )
        } else {
            (
                gpui::rgb(0x0000c0).into(),
                gpui::rgb(0x007000).into(),
                gpui::rgb(0xc00000).into(),
            )
        };
        let color = match rec.state {
            State::NotEqual => unknown_c,
            State::CopyToLeft | State::DeleteRight => right_c,
            State::CopyToRight | State::DeleteLeft => left_c,
            _ => theme.foreground,
        };
        let side = |f: &Option<SideFile>| match f {
            Some(f) => (
                rec.name.clone(),
                format::size(f.size),
                format::time(f.modified),
            ),
            None => Default::default(),
        };
        let (ln, ls, ld) = side(&rec.left);
        let (rn, rs, rd) = side(&rec.right);
        base.text_color(color)
            .child(text(ln).flex_1().min_w_0())
            .child(text(ls).w(px(SIZE_W)).flex_none().flex().justify_end())
            .child(text(ld).w(px(DATE_W)).flex_none())
            .child(middle)
            .child(text(rd).w(px(DATE_W)).flex_none())
            .child(text(rs).w(px(SIZE_W)).flex_none().flex().justify_end())
            .child(text(rn).flex_1().min_w_0())
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn a_commit_and_the_working_folder() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("r");
        std::fs::create_dir(&root).unwrap();
        let run = |args: &[&str]| {
            let mut git = std::process::Command::new("git");
            git.args(["-c", "user.name=t", "-c", "user.email=t@t"]);
            git.args(["-c", "core.autocrlf=false"]).args(args);
            let out = git.current_dir(&root).output().unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
        };
        let write = |name: &str, text: &str| {
            let path = root.join("dir").join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        run(&["init", "-q"]);
        write("same", "1");
        write("changed", "1");
        write("gone", "1");
        write("deep/ends.crlf", "1\n");
        write("once followed", "of the commit");
        std::fs::write(root.join(".gitattributes"), "*.crlf text eol=crlf\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "1"]);
        run(&["rm", "-q", "--cached", "dir/once followed"]);
        std::fs::write(root.join(".gitignore"), "once followed\nbuilt\n").unwrap();
        write("once followed", "mine");
        write("built", "x");
        write("changed", "2");
        write("new", "x");
        write("deep/ends.crlf", "1\r\n");
        std::fs::remove_file(root.join("dir/gone")).unwrap();
        run(&["init", "-q", "dir/other repository"]);

        let id = {
            let mut git = std::process::Command::new("git");
            let out = git.args(["rev-parse", "HEAD"]).current_dir(&root).output();
            String::from_utf8(out.unwrap().stdout).unwrap()
        };
        let version = crate::git_tree::GitVersion {
            root: dc_git::find(&root).unwrap().repo.root,
            name: "main".into(),
            id: id[..12].to_owned(),
        };
        let commit = Location::Git {
            version,
            path: "/dir".into(),
        };
        let local = Location::Local(root.join("dir"));
        let flags = Flags {
            subdirs: true,
            empty_dirs: true,
            ..Flags::default()
        };
        let compared = |left: &Location, right: &Location| {
            let (sender, _receiver) = mpsc::unbounded();
            let tree = scan(
                left,
                right,
                possible(flags, left, right),
                &MaskList::new("*"),
                &Selected::default(),
                &Control::new(),
                &sender,
            )
            .unwrap();
            let rows = tree.rows(Filter::default());
            let rows = rows.into_iter().map(|row| {
                let rec = tree.rec(row);
                (tree.path(row), rec.state, rec.action)
            });
            let mut rows: Vec<_> = rows.collect();
            rows.sort_by(|a, b| a.0.cmp(&b.0));
            rows
        };
        use State::*;
        let row = |name: &str, state, action| (name.to_owned(), state, action);
        assert_eq!(
            compared(&commit, &local),
            [
                row("changed", NotEqual, NotEqual),
                row("deep", DoNothing, DoNothing),
                row("deep/ends.crlf", Equal, Equal),
                row("gone", CopyToRight, CopyToRight),
                row("new", CopyToLeft, DoNothing),
                // Ignored, but seen, or it would be overwritten unasked.
                row("once followed", NotEqual, NotEqual),
                row("same", Equal, Equal),
            ]
        );
        let same = compared(&commit, &commit);
        assert!(same.iter().all(|(_, state, _)| *state != NotEqual));

        // Copying is only possible out of it.
        let settings = dc_config::FileOperations::default();
        let copy = |from: &Location, to: &Location| {
            let into = Target::Into(to.clone());
            ops::plan_transfer(Transfer::Copy, from, &["same".into()], &into, &settings)
        };
        assert!(copy(&commit, &local).is_ok());
        assert!(copy(&local, &commit).is_err());
        assert!(ops::plan_mkdir(&commit, "x").is_err());
        assert!(ops::plan_delete(&commit, &["same".into()], false, &settings).is_err());
        assert!(ops::can_put_back(&commit).is_err());

        let out = temp.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let Location::Git { version, path } = &commit else {
            unreachable!()
        };
        let names = ["deep".into(), "gone".into()];
        crate::git_tree::copy_out(version, path, &names, &out, &|| false).unwrap();
        let read = |name: &str| std::fs::read_to_string(out.join(name)).unwrap();
        assert_eq!(read("deep/ends.crlf"), "1\r\n");
        assert_eq!(read("gone"), "1");
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 2);
        assert_eq!(commit.parent().unwrap().0.source_path(), Path::new("/"));
    }
}
