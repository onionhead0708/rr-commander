// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The progress window of a file operation (upstream `TfrmFileOp`,
//! `doublecmd/src/fFileOpDlg.pas`): the operation (or the running one of a
//! queue), from and to, the current file's and the total progress, speed
//! and time left, and To panel / View all / Pause / Cancel. It opens per
//! `ProgressKind` (`Workspace::schedule_progress_window`) and closes when
//! there is nothing left to show; the strip above the function keys shows
//! the same operations all along.

use std::time::Duration;

use gpui::{
    AnyWindowHandle, App, AppContext as _, ClickEvent, Context, FocusHandle, KeyDownEvent, Render,
    WeakEntity, Window, div, prelude::*, px, size,
};
use gpui_component::{ActiveTheme as _, Root, TitleBar};

use crate::{
    buttons::{ButtonIcon, ButtonRow, icon_button},
    format,
    i18n::{tr, trf},
    operations::{OpSnapshot, WindowKey},
    workspace::Workspace,
};

/// Room for everything in the window, without its frame.
const CONTENT: gpui::Size<gpui::Pixels> = size(px(560.0), px(228.0));

/// Opens the window for `key`; `None` if the system refused.
pub(crate) fn open(
    workspace: WeakEntity<Workspace>,
    main_window: Option<AnyWindowHandle>,
    key: WindowKey,
    snap: OpSnapshot,
    minimized: bool,
    cx: &mut App,
) -> Option<(AnyWindowHandle, WeakEntity<ProgressWindow>)> {
    // This window will get the same kind of frame as the main one.
    let own_frame = main_window
        .and_then(|main| {
            main.update(cx, |_, window, _| crate::chrome::own_title_bar(window))
                .ok()
        })
        .unwrap_or(false);
    let frame = if own_frame {
        crate::chrome::own_frame_size()
    } else {
        gpui::Size::default()
    };
    let bounds = gpui::Bounds::centered(None, CONTENT + frame, cx);
    let min_size = size(px(420.0), CONTENT.height) + frame;
    let mut view_out = None;
    let opened = cx.open_window(
        crate::chrome::window_options(bounds, min_size),
        |window, cx| {
            window.set_window_title(tr("Operation — RR Commander"));
            let view = cx.new(|cx| ProgressWindow {
                workspace: workspace.clone(),
                main_window,
                key,
                snap,
                focus: cx.focus_handle(),
            });
            let weak = view.downgrade();
            view_out = Some(weak.clone());
            window.on_window_should_close(cx, move |_, cx| {
                // The close button sends it to the strip, as "To panel".
                if let Some(view) = weak.upgrade() {
                    view.update(cx, |this, cx| this.closed(cx));
                }
                true
            });
            view.update(cx, |this, cx| this.focus.focus(window, cx));
            if minimized {
                window.minimize_window();
            }
            cx.new(|cx| Root::new(view, window, cx))
        },
    );
    match opened {
        Ok(handle) => Some((handle.into(), view_out?)),
        Err(err) => {
            tracing::error!("cannot open a progress window: {err:#}");
            None
        }
    }
}

/// The window's view. It never reads the workspace while drawing: GPUI
/// makes the last window that drew an entity its "current window", and
/// closing this one would then leave the workspace without one (its event
/// pump stopped that way). The workspace pushes [`OpSnapshot`]s instead.
pub(crate) struct ProgressWindow {
    workspace: WeakEntity<Workspace>,
    main_window: Option<AnyWindowHandle>,
    key: WindowKey,
    snap: OpSnapshot,
    focus: FocusHandle,
}

/// `HH:MM:SS`, as upstream's estimate.
fn clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// "Speed …/s, time remaining …" (upstream `rsDlgSpeedTime`), once there
/// is something to measure.
fn estimate(snap: &OpSnapshot) -> String {
    let p = &snap.progress;
    let secs = snap.elapsed.as_secs_f64();
    if !snap.started || secs < 0.5 || p.done_bytes == 0 || p.total_bytes == 0 {
        return String::new();
    }
    let speed = p.done_bytes as f64 / secs;
    let left = p.total_bytes.saturating_sub(p.done_bytes) as f64 / speed;
    trf!(
        "Speed {}/s, time remaining {}",
        format::size(speed as u64),
        clock(Duration::from_secs_f64(left))
    )
}

fn fraction(done: u64, total: u64) -> f32 {
    if total == 0 {
        0.0
    } else {
        (done as f32 / total as f32).clamp(0.0, 1.0)
    }
}

impl ProgressWindow {
    /// New data from the workspace.
    pub(crate) fn set_snapshot(&mut self, snap: OpSnapshot, cx: &mut Context<Self>) {
        self.snap = snap;
        cx.notify();
    }

    /// Runs `f` on the workspace in the main window (for the same reason
    /// as above, never in this one).
    fn on_workspace(
        &self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        let (Some(main), Some(workspace)) = (self.main_window, self.workspace.upgrade()) else {
            return;
        };
        // Deferred: this window's update must be over first.
        cx.defer(move |cx| {
            let _ = main.update(cx, |_, window, cx| {
                workspace.update(cx, |w, cx| f(w, window, cx));
            });
        });
    }

    /// The window goes away by the user's choice: keep it from coming
    /// back for this queue.
    fn closed(&mut self, cx: &mut Context<Self>) {
        let key = self.key;
        self.on_workspace(cx, move |w, _, _| w.progress_window_closed(key));
    }

    fn send_to_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.closed(cx);
        window.remove_window();
    }

    fn view_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.on_workspace(cx, |w, window, cx| {
            w.show_all_operations(cx);
            window.activate_window();
        });
        self.send_to_panel(window, cx);
    }

    fn pause(&mut self, cx: &mut Context<Self>) {
        let id = self.snap.id;
        self.on_workspace(cx, move |w, _, cx| w.toggle_pause(id, cx));
    }

    /// Cancel; in the main window, which may hold the operation's question.
    fn cancel(&mut self, cx: &mut Context<Self>) {
        let id = self.snap.id;
        self.on_workspace(cx, move |w, window, cx| w.cancel_operation(id, window, cx));
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            cx.stop_propagation();
            self.send_to_panel(window, cx);
        }
    }
}

impl Render for ProgressWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let snap = self.snap.clone();
        let p = &snap.progress;
        let (total_done, total_all) = if p.total_bytes > 0 {
            (p.done_bytes, p.total_bytes)
        } else {
            (p.done_files, p.total_files)
        };
        let total = fraction(total_done, total_all);
        let current = fraction(p.current_done_bytes, p.current_total_bytes);
        let title = format!("{:.0}% {}", total * 100.0, snap.name);
        window.set_window_title(&format!("{title} — RR Commander"));
        let root = div()
            .id("progress-window")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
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
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(title),
                    ),
                )
            });
        let state = if !snap.started {
            "waiting".to_owned()
        } else if snap.paused {
            "paused".to_owned()
        } else {
            String::new()
        };
        let bar = |id: &'static str, fraction: f32| {
            div()
                .id(id)
                .w_full()
                .h(px(14.0))
                .bg(theme.secondary)
                .border_1()
                .border_color(theme.border)
                .rounded_sm()
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(gpui::relative(fraction))
                        .bg(theme.progress_bar),
                )
        };
        let line = |label: &'static str, text: String| {
            div()
                .flex()
                .flex_row()
                .gap_2()
                .child(div().w(px(130.0)).flex_none().child(label))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(text),
                )
        };
        let mut current_op = snap.name.clone();
        if snap.waiting > 0 {
            current_op.push_str(&format!(" ({} more in the queue)", snap.waiting));
        }
        let files = if p.total_files > 0 && p.step.is_empty() {
            format!("{} / {}", p.done_files, p.total_files)
        } else {
            String::new()
        };
        let (pause_icon, pause_label) = if snap.paused {
            (ButtonIcon::Play, tr("Start"))
        } else {
            (ButtonIcon::Pause, tr("Pause"))
        };
        root.child(
            div()
                .flex_1()
                .p_3()
                .gap_2()
                .flex()
                .flex_col()
                .child(line(tr("Current operation:"), current_op))
                .map(|this| match p.step.is_empty() {
                    true => this
                        .child(line(tr("From:"), p.current_from.display().to_string()))
                        .child(line(tr("To:"), p.current_to.display().to_string()))
                        .child(bar("current", current)),
                    false => this.child(p.step.clone()),
                })
                .child(bar("total", total))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .text_color(theme.muted_foreground)
                        .child(if state.is_empty() {
                            estimate(&snap)
                        } else {
                            state
                        })
                        .child(files),
                )
                .child(
                    div().mt_auto().child(
                        ButtonRow::new()
                            .other(
                                icon_button(
                                    &theme,
                                    "to-panel",
                                    ButtonIcon::Panel,
                                    tr("To panel"),
                                    false,
                                )
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, window, cx| {
                                        this.send_to_panel(window, cx)
                                    },
                                )),
                            )
                            .other(
                                icon_button(
                                    &theme,
                                    "view-all",
                                    ButtonIcon::List,
                                    tr("View all"),
                                    false,
                                )
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, window, cx| this.view_all(window, cx),
                                )),
                            )
                            // Another program cannot be paused.
                            .others(p.step.is_empty().then(|| {
                                icon_button(&theme, "pause", pause_icon, pause_label, false)
                                    .on_click(
                                        cx.listener(|this, _: &ClickEvent, _, cx| this.pause(cx)),
                                    )
                            }))
                            .cancel(
                                icon_button(
                                    &theme,
                                    "cancel",
                                    ButtonIcon::Cross,
                                    tr("Cancel"),
                                    true,
                                )
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx)),
                                ),
                            ),
                    ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_and_estimate() {
        assert_eq!(clock(Duration::from_secs(3725)), "01:02:05");
        let mut snap = OpSnapshot {
            id: 0,
            name: "Copy".into(),
            started: true,
            paused: false,
            progress: dc_core::Progress {
                done_bytes: 10 << 20,
                total_bytes: 30 << 20,
                ..Default::default()
            },
            elapsed: Duration::from_secs(10),
            waiting: 0,
        };
        assert_eq!(estimate(&snap), "Speed 1.0 M/s, time remaining 00:00:20");
        snap.elapsed = Duration::ZERO;
        assert_eq!(estimate(&snap), "");
        assert_eq!(fraction(1, 0), 0.0);
    }
}
