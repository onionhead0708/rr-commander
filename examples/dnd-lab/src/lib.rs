// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Phase-0 drag-and-drop test bench (PLAN.md §5, §7).
//!
//! Lists a directory and drags the selection out as a real OS drag, started
//! synchronously from the mouse-move handler that crosses the drag threshold.
//! There is no in-app drag: dropping back onto the window arrives as a
//! platform drop, like a drop from any other app. Everything the drag source
//! sees is logged in the bottom pane (and with `RUST_LOG=debug` on stderr).
//!
//! F12 (or the "Virtual" button) opens a virtual folder whose entries are
//! file promises, written only when a target asks for them (ADR-000020).

mod virtual_files;

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use dc_dnd::{
    DragImage, DragItem, DragPayload, DragSource, DragSourceOptions, FilePromise, PromiseEvent,
    Staging, formats,
};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    App, Bounds, Context, DragActions, DragIcon, DragSourceEvent, DragSourceRequest, ExternalPaths,
    FocusHandle, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Render, SharedString, Task, Window, WindowBounds, WindowOptions,
    div, prelude::*, px, rgb, size, uniform_list,
};

/// Pointer travel (logical pixels) before a press becomes a drag.
const DRAG_THRESHOLD: f32 = 4.0;
const LOG_LINES: usize = 500;
/// Staged promise files of dropped drags are kept this long, for targets
/// that copy them after the drop.
const STAGING_MAX_AGE: Duration = Duration::from_secs(24 * 3600);

pub fn run(dir: Option<PathBuf>) -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,dc_dnd=debug,dnd_lab=debug".into()),
        )
        .init();

    let dir = match dir {
        Some(dir) => dir,
        None => std::env::current_dir()?,
    };
    let dir = std::path::absolute(dir)?;

    // DND_LAB_NO_PORTAL=1 leaves the file transfer portal out of the offered
    // formats, to test targets on the plain uri-list.
    #[cfg(target_os = "linux")]
    if std::env::var_os("DND_LAB_NO_PORTAL").is_none_or(|value| value.is_empty()) {
        dc_dnd::portal::probe_in_background();
    } else {
        tracing::info!("file transfer portal disabled (DND_LAB_NO_PORTAL)");
    }

    // Promise files of earlier runs.
    std::thread::spawn(|| {
        let staging = Staging::default_location();
        match staging.remove_stale(STAGING_MAX_AGE) {
            Ok(0) => {}
            Ok(removed) => tracing::info!(removed, "removed stale staged drag files"),
            Err(err) => tracing::warn!(root = ?staging.root(), "staged drag files: {err}"),
        }
    });

    gpui_platform::application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(900.0), px(650.0)), cx);
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |window, cx| {
                window.set_window_title("dblcmdr dnd-lab");
                // Read our private format on drops, to recognise our own drags.
                window.set_platform_drop_formats(vec![formats::SESSION.to_owned()]);
                let lab = cx.new(|cx| DndLab::new(dir, cx));
                let focus = lab.read(cx).focus.clone();
                window.focus(&focus, cx);
                lab
            },
        );
        if let Err(err) = opened {
            tracing::error!("cannot open window: {err:#}");
            cx.quit();
        }
    });
    Ok(())
}

#[derive(Clone)]
struct Entry {
    name: SharedString,
    path: PathBuf,
    is_dir: bool,
    size: Option<u64>,
    /// Set for entries of the virtual folder.
    promise: Option<Arc<dyn FilePromise>>,
}

impl Entry {
    fn drag_item(&self) -> DragItem {
        match &self.promise {
            Some(promise) => DragItem::Promise(promise.clone()),
            None => DragItem::Path(self.path.clone()),
        }
    }
}

/// Messages from callbacks that run without access to the view.
enum LabEvent {
    Drag(DragSourceEvent),
    DataRequested(String),
    Promise(PromiseEvent),
}

struct Press {
    row: usize,
    position: Point<Pixels>,
}

struct DndLab {
    focus: FocusHandle,
    dir: PathBuf,
    /// Showing the virtual folder (`dir` is where ".." returns to).
    in_virtual: bool,
    entries: Vec<Entry>,
    selected: BTreeSet<usize>,
    press: Option<Press>,
    drag_active: bool,
    log: Vec<SharedString>,
    events: mpsc::UnboundedSender<LabEvent>,
    _event_pump: Task<()>,
    _listing: Option<Task<()>>,
}

impl DndLab {
    fn new(dir: PathBuf, cx: &mut Context<Self>) -> Self {
        let (events, mut receiver) = mpsc::unbounded();
        let event_pump = cx.spawn(async move |this, cx| {
            while let Some(event) = receiver.next().await {
                if this
                    .update(cx, |this, cx| this.handle_lab_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        let mut lab = Self {
            focus: cx.focus_handle(),
            dir: dir.clone(),
            in_virtual: false,
            entries: Vec::new(),
            selected: BTreeSet::new(),
            press: None,
            drag_active: false,
            log: Vec::new(),
            events,
            _event_pump: event_pump,
            _listing: None,
        };
        lab.navigate(dir, cx);
        lab
    }

    fn log(&mut self, line: impl Into<String>) {
        let line = line.into();
        tracing::info!("{line}");
        self.log.push(line.into());
        if self.log.len() > LOG_LINES {
            self.log.drain(..self.log.len() - LOG_LINES);
        }
    }

    fn open_virtual(&mut self, cx: &mut Context<Self>) {
        self.in_virtual = true;
        self.selected.clear();
        self.press = None;
        self._listing = None;
        let mut entries = vec![Entry {
            name: "..".into(),
            path: self.dir.clone(),
            is_dir: true,
            size: None,
            promise: None,
        }];
        entries.extend(virtual_files::entries().into_iter().map(|promise| Entry {
            name: promise.name().to_owned().into(),
            path: PathBuf::from(format!("{}{}", virtual_files::FOLDER_NAME, promise.name())),
            is_dir: promise.is_dir(),
            size: promise.size_hint(),
            promise: Some(promise),
        }));
        self.entries = entries;
        cx.notify();
    }

    fn navigate(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.in_virtual = false;
        self.dir = dir.clone();
        self.entries.clear();
        self.selected.clear();
        self.press = None;
        let listing = cx.background_spawn(async move { list_dir(&dir) });
        self._listing = Some(cx.spawn(async move |this, cx| {
            let result = listing.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(entries) => this.entries = entries,
                    Err(err) => this.log(format!("cannot list {}: {err}", this.dir.display())),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn handle_lab_event(&mut self, event: LabEvent, cx: &mut Context<Self>) {
        match event {
            LabEvent::DataRequested(mime_type) => self.log(format!("  target reads {mime_type}")),
            LabEvent::Promise(event) => self.log(format!("  promises: {event:?}")),
            LabEvent::Drag(event) => {
                if matches!(
                    event,
                    DragSourceEvent::Finished(_) | DragSourceEvent::Cancelled
                ) {
                    self.drag_active = false;
                }
                self.log(format!("  {event:?}"));
            }
        }
        cx.notify();
    }

    /// Entries to drag when the press started on `row`: the selection if the
    /// row is part of it, otherwise only that row.
    fn drag_entries(&self, row: usize) -> Vec<&Entry> {
        let rows: Vec<usize> = if self.selected.contains(&row) {
            self.selected.iter().copied().collect()
        } else {
            vec![row]
        };
        rows.into_iter()
            .filter_map(|row| self.entries.get(row))
            .filter(|entry| entry.name != "..")
            .collect()
    }

    fn on_row_mouse_down(&mut self, row: usize, event: &MouseDownEvent, cx: &mut Context<Self>) {
        // A double-click opens a directory. On a file it is an ordinary press,
        // so a drag can still start from it.
        if event.click_count == 2
            && let Some(entry) = self
                .entries
                .get(row)
                .filter(|entry| entry.is_dir && entry.promise.is_none())
        {
            let dir = entry.path.clone();
            self.navigate(dir, cx);
            return;
        }
        if event.modifiers.secondary() {
            if !self.selected.remove(&row) {
                self.selected.insert(row);
            }
        } else if !self.selected.contains(&row) {
            self.selected = BTreeSet::from([row]);
        }
        self.press = Some(Press {
            row,
            position: event.position,
        });
        cx.notify();
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        // A click (no drag) on a row of a multi-selection selects just that row.
        if let Some(press) = self.press.take()
            && !event.modifiers.secondary()
        {
            self.selected = BTreeSet::from([press.row]);
            cx.notify();
        }
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(press) = self.press.as_ref() else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            tracing::debug!(pressed = ?event.pressed_button, "press abandoned: button not held");
            self.press = None;
            return;
        }
        let delta = event.position - press.position;
        let distance = (f32::from(delta.x).powi(2) + f32::from(delta.y).powi(2)).sqrt();
        if distance < DRAG_THRESHOLD {
            return;
        }
        let row = press.row;
        self.press = None;
        let entries = self.drag_entries(row);
        let Some(first_is_dir) = entries.first().map(|entry| entry.is_dir) else {
            return;
        };
        let items: Vec<DragItem> = entries.iter().map(|entry| entry.drag_item()).collect();
        // Still inside the input handler that crossed the threshold: on Wayland
        // the drag uses this press's serial (PLAN.md §5, principle 2).
        self.start_drag(items, first_is_dir, window, cx);
    }

    fn start_drag(
        &mut self,
        items: Vec<DragItem>,
        first_is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let icon = to_gpui_icon(dc_dnd::icon::render(items.len(), first_is_dir));
        let promise_events = self.events.clone();
        let options = DragSourceOptions {
            on_promise_event: Some(Arc::new(move |event| {
                promise_events.unbounded_send(LabEvent::Promise(event)).ok();
            })),
            ..DragSourceOptions::default()
        };
        let source = DragSource::with_options(DragPayload::new(items), options);
        let mime_types: Vec<String> = source.mime_types().map(str::to_owned).collect();
        let count = source.payload().items.len();

        let data_events = self.events.clone();
        let session_events = self.events.clone();
        let writer = source.clone();
        let ender = source.clone();
        let request = DragSourceRequest {
            mime_types: mime_types.clone(),
            actions: DragActions::COPY | DragActions::MOVE | DragActions::ASK,
            // Only used on macOS, where the lab does not run.
            files: Vec::new(),
            write_data: Box::new(move |mime_type, sink| {
                data_events
                    .unbounded_send(LabEvent::DataRequested(mime_type.to_owned()))
                    .ok();
                writer.write(mime_type, sink);
            }),
            on_event: Box::new(move |event| {
                match event {
                    DragSourceEvent::Finished(_) => ender.ended(true),
                    DragSourceEvent::Cancelled => ender.ended(false),
                    _ => {}
                }
                session_events.unbounded_send(LabEvent::Drag(event)).ok();
            }),
            icon: Some(icon),
            // Our own window takes the drag from the session format: reading
            // the file list would write the promises for nothing.
            self_drop_reads_file_list: false,
        };
        match window.start_platform_drag(request) {
            Ok(()) => {
                self.drag_active = true;
                self.log(format!(
                    "drag started: {count} item(s), session {}, offers {mime_types:?}",
                    source.payload().session_id
                ));
                let shown: Vec<_> = source.payload().items.iter().take(5).collect();
                self.log(format!("  dragging {shown:?}"));
            }
            Err(err) => self.log(format!("drag NOT started: {err}")),
        }
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        tracing::debug!(key = %keystroke.key, drag_active = self.drag_active, "key down");
        if keystroke.key == "f12" {
            if self.in_virtual {
                let dir = self.dir.clone();
                self.navigate(dir, cx);
            } else {
                self.open_virtual(cx);
            }
            return;
        }
        if keystroke.key == "a" && keystroke.modifiers.secondary() {
            self.selected = (0..self.entries.len())
                .filter(|&row| self.entries[row].name != "..")
                .collect();
            self.log(format!("selected {} item(s)", self.selected.len()));
            cx.notify();
        }
    }

    fn on_drop(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        self.log(format!("drop received: {} path(s)", paths.paths().len()));
        // A drag from this process carries our session format: use its
        // in-memory payload instead of the parsed URIs (ADR-000005).
        let session = window
            .platform_drop_data()
            .and_then(|data| data.get(formats::SESSION).map(<[u8]>::to_vec));
        match session.as_deref().map(DragSource::from_session_data) {
            Some(Some(source)) => {
                let payload = source.payload();
                self.log(format!(
                    "  own drag session {}: {} item(s)",
                    payload.session_id,
                    payload.items.len()
                ));
                for item in payload.items.iter().take(20) {
                    self.log(format!("  {item:?}"));
                }
            }
            Some(None) => self.log("  foreign or ended drag session"),
            None => self.log("  external drag (no session format)"),
        }
        for path in paths.paths().iter().take(20) {
            self.log(format!("  {}", path.display()));
        }
        cx.notify();
    }

    fn render_row(&self, row: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let entry = &self.entries[row];
        let selected = self.selected.contains(&row);
        let size = match (entry.is_dir, entry.size) {
            (true, _) => "<DIR>".to_owned(),
            (false, Some(size)) => size.to_string(),
            (false, None) => String::new(),
        };
        div()
            .id(row)
            .flex()
            .flex_row()
            .px_2()
            .h(px(22.0))
            .items_center()
            .when(selected, |row| {
                row.bg(rgb(0x2f5fa8)).text_color(rgb(0xffffff))
            })
            .when(!selected, |row| row.hover(|style| style.bg(rgb(0xe8eef8))))
            .when(entry.is_dir, |row| row.font_weight(FontWeight::BOLD))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                    this.on_row_mouse_down(row, event, cx)
                }),
            )
            .child(div().flex_1().overflow_hidden().child(entry.name.clone()))
            .child(div().w(px(120.0)).flex().justify_end().child(size))
    }
}

impl Render for DndLab {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let item_count = self.entries.len();
        let log_start = self.log.len().saturating_sub(14);
        let status = if self.drag_active {
            "dragging…"
        } else {
            "drag rows out of the window; drop files onto it"
        };
        div()
            .id("dnd-lab")
            .track_focus(&self.focus)
            .on_key_down(
                cx.listener(|this, event: &KeyDownEvent, _window, cx| this.on_key_down(event, cx)),
            )
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0xffffff))
            .text_color(rgb(0x202020))
            .text_size(px(13.0))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                this.on_mouse_move(event, window, cx)
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _window, cx| this.on_mouse_up(event, cx)),
            )
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.on_drop(paths, window, cx)
            }))
            .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(rgb(0xeef7ee)))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .bg(rgb(0xececec))
                    .child(
                        div()
                            .id("up")
                            .px_2()
                            .border_1()
                            .border_color(rgb(0xb0b0b0))
                            .cursor_pointer()
                            .child("Up")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.in_virtual {
                                    let dir = this.dir.clone();
                                    this.navigate(dir, cx);
                                } else if let Some(parent) = this.dir.parent() {
                                    let parent = parent.to_owned();
                                    this.navigate(parent, cx);
                                }
                            })),
                    )
                    .child(
                        div()
                            .id("virtual")
                            .px_2()
                            .border_1()
                            .border_color(rgb(0xb0b0b0))
                            .cursor_pointer()
                            .child("Virtual")
                            .on_click(cx.listener(|this, _, _, cx| this.open_virtual(cx))),
                    )
                    .child(div().flex_1().child(if self.in_virtual {
                        virtual_files::FOLDER_NAME.to_owned()
                    } else {
                        self.dir.display().to_string()
                    }))
                    .child(div().text_color(rgb(0x606060)).child(status)),
            )
            .child(
                uniform_list(
                    "entries",
                    item_count,
                    cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                        range
                            .map(|row| this.render_row(row, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1(),
            )
            .child(
                div()
                    .h(px(230.0))
                    .px_2()
                    .py_1()
                    .border_t_1()
                    .border_color(rgb(0xb0b0b0))
                    .bg(rgb(0xf7f7f7))
                    .font_family("monospace")
                    .text_size(px(12.0))
                    .overflow_hidden()
                    .children(self.log[log_start..].iter().cloned()),
            )
    }
}

fn to_gpui_icon(image: DragImage) -> DragIcon {
    DragIcon {
        width: image.width,
        height: image.height,
        rgba: image.rgba,
        hotspot: image.hotspot,
    }
}

fn list_dir(dir: &Path) -> std::io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for item in std::fs::read_dir(dir)? {
        let Ok(item) = item else { continue };
        let path = item.path();
        // Follow symlinks for the kind, as a file manager shows them.
        let metadata = std::fs::metadata(&path).or_else(|_| item.metadata()).ok();
        let is_dir = metadata.as_ref().is_some_and(|m| m.is_dir());
        entries.push(Entry {
            name: item.file_name().to_string_lossy().into_owned().into(),
            path,
            is_dir,
            size: metadata.filter(|m| m.is_file()).map(|m| m.len()),
            promise: None,
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    if let Some(parent) = dir.parent() {
        entries.insert(
            0,
            Entry {
                name: "..".into(),
                path: parent.to_owned(),
                is_dir: true,
                size: None,
                promise: None,
            },
        );
    }
    Ok(entries)
}

/// Tests of the GPUI fork's drag types. They live here because the vendored
/// GPUI crate's own test suite cannot be built outside the Zed repository.
#[cfg(test)]
mod fork_tests {
    use gpui::{DragIcon, PlatformDropData};

    #[test]
    fn drag_icon_premultiplies_into_native_argb() {
        let icon = DragIcon {
            width: 2,
            height: 1,
            rgba: vec![255, 0, 0, 255, 255, 255, 255, 128],
            hotspot: (0, 0),
        };
        assert!(icon.is_valid());
        let argb = icon.to_premultiplied_argb();
        let pixel = |i: usize| u32::from_ne_bytes(argb[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(pixel(0), 0xffff_0000);
        assert_eq!(pixel(1), 0x8080_8080);
    }

    #[test]
    fn drag_icon_with_wrong_buffer_size_is_invalid() {
        let icon = DragIcon {
            width: 2,
            height: 2,
            rgba: vec![0; 4],
            hotspot: (0, 0),
        };
        assert!(!icon.is_valid());
    }

    #[test]
    fn drop_data_replaces_and_looks_up() {
        let mut data = PlatformDropData::default();
        assert!(data.is_empty());
        data.insert("a/b", b"1".to_vec());
        data.insert("a/b", b"2".to_vec());
        assert_eq!(data.get("a/b"), Some(&b"2"[..]));
        assert_eq!(data.get("c/d"), None);
        assert_eq!(data.mime_types().collect::<Vec<_>>(), ["a/b"]);
    }

    #[test]
    fn dc_dnd_image_is_a_valid_gpui_icon() {
        for count in [1, 2, 1000] {
            let icon = super::to_gpui_icon(dc_dnd::icon::render(count, count == 2));
            assert!(icon.is_valid());
        }
    }
}
