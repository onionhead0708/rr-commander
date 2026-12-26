// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! `cm_QuickView window`: the file under the cursor in the desktop's own
//! preview window, which follows the cursor (ADR-000128). Without the
//! parameter the preview is in the other panel (`panel_preview.rs`).

use std::{ffi::OsString, path::Path, time::Duration};

use dc_platform::preview::{Event, Preview};
use futures::StreamExt as _;
use gpui::{Context, Entity, Task, Window};
use raw_window_handle::{HasDisplayHandle as _, HasWindowHandle};

use crate::{
    i18n::{tr, trf},
    location::Location,
    panel::FilePanel,
    workspace::Workspace,
};

/// The cursor rests this long before the preview follows it: a key held down
/// would ask for every file on the way.
const REST: Duration = Duration::from_millis(120);

/// The preview window and what it shows.
pub(crate) struct QuickView {
    preview: Preview,
    shown: Option<(Location, OsString)>,
    /// Following the cursor, soon. A newer one takes its place.
    follow: Option<Task<()>>,
    _attach: Task<()>,
    _events: Task<()>,
}

impl QuickView {
    fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let (sender, mut events) = futures::channel::mpsc::unbounded();
        let preview = Preview::new(sender);
        // Window's own `window_handle` is GPUI's.
        let ours = HasWindowHandle::window_handle(window).map(|h| h.as_raw());
        let display = window.display_handle().ok().map(|h| h.as_raw());
        let attach = ours.ok().map(|ours| preview.attach(ours, display));
        Self {
            preview,
            shown: None,
            follow: None,
            _attach: cx.spawn(async move |_, _| {
                if let Some(attach) = attach {
                    attach.await;
                }
            }),
            _events: cx.spawn(async move |this, cx| {
                while let Some(event) = events.next().await {
                    let told = this.update(cx, |this, cx| this.on_preview_event(event, cx));
                    if told.is_err() {
                        break;
                    }
                }
            }),
        }
    }
}

impl Workspace {
    /// Whether the preview window is open.
    pub(crate) fn quick_view_open(&self) -> bool {
        (self.quick_view.as_ref()).is_some_and(|view| view.preview.is_showing())
    }

    /// The file or folder under the cursor. Not `..`, nor a folder that is
    /// not on this computer.
    fn to_preview(&self, cx: &gpui::App) -> Option<(Location, OsString)> {
        let panel = self.active_panel().read(cx);
        let entry = &panel.model().cursor_row()?.entry;
        let local = matches!(panel.location(), Location::Local(_));
        if entry.is_dir_like() && !local {
            return None;
        }
        Some((panel.location().clone(), entry.name.clone()))
    }

    /// `cm_QuickView`: in the other panel, or with `window` in a window of
    /// its own; upstream's `Close` only closes.
    pub(crate) fn quick_view_command(
        &mut self,
        params: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match params.first().map(String::as_str) {
            Some("window") if dc_platform::preview::AVAILABLE => self.toggle_quick_view(window, cx),
            Some("Close") if !self.panel_preview_open() => {}
            _ => self.toggle_panel_preview(window, cx),
        }
    }

    /// Opens the preview window with the file under the cursor, or closes it
    /// if it shows that file.
    pub(crate) fn toggle_quick_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let file = self.to_preview(cx);
        if self.quick_view_open()
            && let Some(view) = &mut self.quick_view
            && (file.is_none() || view.shown == file)
        {
            view.follow = None;
            view.preview.close();
            return cx.notify();
        }
        let Some((location, name)) = file else {
            return;
        };
        if self.quick_view.is_none() {
            self.quick_view = Some(QuickView::new(window, cx));
        }
        let Some(view) = &mut self.quick_view else {
            return;
        };
        view.follow = None;
        view.shown = Some((location.clone(), name.clone()));
        if let Location::Local(dir) = &location {
            let path = dir.join(&name);
            // The window has to know its parent before the first file.
            let attached = std::mem::replace(&mut view._attach, Task::ready(()));
            view._attach = cx.spawn(async move |this, cx| {
                attached.await;
                let _ = this.update(cx, |this, _| this.show_preview(&path));
            });
        } else {
            self.preview_copy(self.active_panel().clone(), location, name, cx);
        }
    }

    fn show_preview(&self, path: &Path) {
        if let Some(view) = &self.quick_view {
            view.preview.show(path);
        }
    }

    /// Shows a copy of a file in an archive, on a server or in a plugin.
    fn preview_copy(
        &mut self,
        panel: Entity<FilePanel>,
        dir: Location,
        name: OsString,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = panel.read(cx).model().cursor_row() else {
            return;
        };
        let file = crate::copies::Original {
            dir,
            name,
            size: row.entry.size,
            modified: row.entry.modified,
        };
        let shown = row.name.clone();
        let cancel = panel.update(cx, |panel, _| panel.start_opening());
        self.show_panel_message(&panel, trf!("Opening {shown}… (Esc to stop)", shown), cx);
        let worker = cancel.clone();
        let made = crate::location::off_ui(move || crate::copies::fetch(&file, &worker));
        cx.spawn(async move |this, cx| {
            let made = made.await;
            let _ = this.update(cx, |this, cx| {
                if cancel.is_cancelled() {
                    return;
                }
                panel.update(cx, |panel, _| panel.stop_opening());
                let message = match made {
                    Ok(Ok(copy)) => {
                        this.show_preview(&copy);
                        shown.to_string()
                    }
                    Ok(Err(err)) => format!("{shown}: {err}"),
                    Err(_) => format!("{shown}: cannot be opened"),
                };
                this.show_panel_message(&panel, message, cx);
            });
        })
        .detach();
    }

    /// Lets an open preview follow the cursor. Files that would have to be
    /// copied first wait for the key.
    pub(crate) fn follow_quick_view(&mut self, cx: &mut Context<Self>) {
        if !self.quick_view_open() {
            return;
        }
        let Some((location, name)) = self.to_preview(cx) else {
            return;
        };
        let Location::Local(dir) = &location else {
            return;
        };
        let path = dir.join(&name);
        let file = Some((location, name));
        let Some(view) = &mut self.quick_view else {
            return;
        };
        if view.shown == file {
            return;
        }
        view.shown = file;
        let rest = cx.background_executor().timer(REST);
        view.follow = Some(cx.spawn(async move |this, cx| {
            rest.await;
            let _ = this.update(cx, |this, _| {
                if let Some(view) = &this.quick_view {
                    view.preview.follow(&path);
                }
            });
        }));
    }

    fn on_preview_event(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Step(direction) => {
                let panel = self.active_panel().clone();
                panel.update(cx, |panel, cx| panel.step_from_preview(direction, cx));
            }
            Event::Missing => self.show_message(
                tr("The preview needs GNOME's previewer: install the package gnome-sushi").into(),
                cx,
            ),
            Event::Failed(err) => self.show_message(trf!("Preview: {err}", err), cx),
        }
    }

    /// Closes the preview when the program ends.
    pub(crate) fn end_quick_view(&self) {
        if let Some(view) = &self.quick_view {
            view.preview.close();
        }
    }
}
