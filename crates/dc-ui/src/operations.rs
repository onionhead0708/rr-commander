// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! File operations in the workspace: F3–F8 (upstream `cm_View`, `cm_Edit`,
//! `cm_Copy`, `cm_Rename`, `cm_MakeDir`, `cm_Delete`), the operation
//! manager's events, and the progress strip with the queue view
//! (upstream `fFileOpDlg` and `fViewOperations`).

use std::{
    collections::VecDeque,
    ffi::{OsStr, OsString},
    path::PathBuf,
    time::{Duration, Instant},
};

use dc_core::{
    ManagerEvent, OpError, OperationEvent, OperationId, OperationManager, OperationState, Progress,
    QueueId,
    ask::{ChannelAsker, PendingQuestion},
};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{ClickEvent, Context, Entity, Modifiers, MouseButton, Window, div, prelude::*, px};
use gpui_component::ActiveTheme as _;

use crate::{
    actions,
    config::Config,
    drag::{self, Dropped, Effect},
    format,
    i18n::{tr, trf},
    location::Location,
    ops::{self, Planned, Target, Transfer},
    panel::FilePanel,
    workspace::{Purpose, Workspace},
};

/// One operation as the strip shows it.
pub(crate) struct OpRow {
    id: OperationId,
    name: String,
    queue: QueueId,
    started: bool,
    state: Option<OperationState>,
    progress: Option<Progress>,
    /// Panel to put the cursor on `focus` in when it is done.
    after: Option<(Entity<FilePanel>, OsString)>,
    /// Panel whose selection goes when it finishes completely.
    source: Option<Entity<FilePanel>>,
    /// Said in the message line when it finishes without error.
    done_message: Option<String>,
    /// When it started running, for speed and time left.
    started_at: Option<std::time::Instant>,
}

/// What a progress window shows (one operation, or one queue's).
#[derive(Clone)]
pub(crate) struct OpSnapshot {
    pub id: OperationId,
    pub name: String,
    pub started: bool,
    pub paused: bool,
    pub progress: Progress,
    pub elapsed: std::time::Duration,
    /// Other operations waiting in the same numbered queue.
    pub waiting: usize,
}

/// Which operations a progress window follows (upstream `TfrmFileOp`
/// is made for one operation of the free queue, or for a whole queue).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum WindowKey {
    Operation(OperationId),
    Queue(QueueId),
}

/// An open progress window.
struct OpenWindow {
    key: WindowKey,
    handle: gpui::AnyWindowHandle,
    view: gpui::WeakEntity<crate::progress_window::ProgressWindow>,
}

/// What the workspace keeps about operations.
pub(crate) struct Operations {
    manager: OperationManager,
    rows: Vec<OpRow>,
    /// Called when an operation ends (or is removed before it started).
    on_finished: Vec<(OperationId, FinishHook)>,
    questions_tx: mpsc::UnboundedSender<(OperationId, String, PendingQuestion)>,
    pub show_queue: bool,
    /// Progress windows (`ProgressKind`).
    windows: Vec<OpenWindow>,
    /// Operations and queues whose window was sent "to panel": not shown
    /// again until they are done.
    dismissed: Vec<WindowKey>,
    /// Progress windows are away while a question waits in the main window.
    hidden_for_question: bool,
    /// An archive plugin asks (see `plugin_prompts`).
    plugin_asking: bool,
    /// The main window, to bring back from a progress window.
    main_window: Option<gpui::AnyWindowHandle>,
}

impl Operations {
    /// Whether an operation waits for the answer to a question.
    fn is_asking(&self) -> bool {
        self.plugin_asking
            || self
                .rows
                .iter()
                .any(|row| row.state == Some(OperationState::WaitingForFeedback))
    }
}

/// Called when a queued operation ends.
pub(crate) type FinishHook = Box<dyn FnOnce(&mut gpui::App)>;

/// Events the workspace's pump receives.
pub(crate) enum OpMessage {
    Manager(ManagerEvent),
    Question(OperationId, String, PendingQuestion),
}

impl Operations {
    /// A manager and the stream of its events and questions.
    pub fn new() -> (Self, mpsc::UnboundedReceiver<OpMessage>) {
        let (manager, events) = OperationManager::new();
        let (sender, receiver) = mpsc::unbounded();
        let forward = sender.clone();
        std::thread::Builder::new()
            .name("op-events".into())
            .spawn(move || {
                for event in events {
                    if forward.unbounded_send(OpMessage::Manager(event)).is_err() {
                        break;
                    }
                }
            })
            .ok();
        let (questions_tx, mut questions_rx) =
            mpsc::unbounded::<(OperationId, String, PendingQuestion)>();
        std::thread::Builder::new()
            .name("op-questions".into())
            .spawn(move || {
                futures::executor::block_on(async move {
                    while let Some((id, name, question)) = questions_rx.next().await {
                        if sender
                            .unbounded_send(OpMessage::Question(id, name, question))
                            .is_err()
                        {
                            break;
                        }
                    }
                })
            })
            .ok();
        (
            Self {
                manager,
                rows: Vec::new(),
                on_finished: Vec::new(),
                questions_tx,
                show_queue: false,
                windows: Vec::new(),
                dismissed: Vec::new(),
                hidden_for_question: false,
                plugin_asking: false,
                main_window: None,
            },
            receiver,
        )
    }

    /// Whether operations are running or waiting.
    pub fn is_busy(&self) -> bool {
        !self.rows.is_empty()
    }

    /// Cancels everything (on exit).
    pub fn cancel_all(&self) {
        self.manager.cancel_all();
    }
}

/// How long cancelled operations get to remove their temporary files before
/// the program ends. A hung plugin is killed after two seconds.
const EXIT_WAIT: Duration = Duration::from_secs(5);

impl Workspace {
    /// Whether the program can end now. With operations running it asks
    /// first, as upstream, and ends by itself once they are cancelled.
    pub(crate) fn may_exit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.operations.is_busy() {
            if !crate::file_systems::any_running() {
                return true;
            }
            if crate::copies::any_edited() {
                self.quit_after_edits(window, cx);
            } else {
                Self::quit_after_plugins(cx);
            }
            return false;
        }
        self.open_confirm(
            tr("File operations are running. Cancel them and exit?"),
            |this, _, cx| {
                this.operations.cancel_all();
                cx.spawn(async move |this, cx| {
                    let start = Instant::now();
                    while start.elapsed() < EXIT_WAIT
                        && this
                            .read_with(cx, |this, _| this.operations.is_busy())
                            .unwrap_or(false)
                    {
                        cx.background_executor()
                            .timer(Duration::from_millis(50))
                            .await;
                    }
                    this.update(cx, |_, cx| Self::quit_after_plugins(cx)).ok();
                })
                .detach();
            },
            window,
            cx,
        );
        false
    }

    /// Ends the program, after a question if edited files did not go back
    /// to their server or archive: their copies are removed.
    fn quit_after_edits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let names = crate::location::off_ui(crate::copies::not_put_back);
        cx.spawn_in(window, async move |this, cx| {
            let names = names.await.unwrap_or_default();
            this.update_in(cx, |this, window, cx| {
                if names.is_empty() {
                    return Self::quit_after_plugins(cx);
                }
                this.open_confirm(
                    trf!(
                        "Changes were not copied back: {}. Exit and lose them?",
                        names.join(", ")
                    ),
                    |_, _, cx| Self::quit_after_plugins(cx),
                    window,
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }

    /// Ends the file system plugins, so that they can save something, and
    /// then the program.
    fn quit_after_plugins(cx: &mut Context<Self>) {
        let ended = crate::location::off_ui(crate::file_systems::shut_down);
        cx.spawn(async move |_, cx| {
            let late = cx.background_executor().timer(EXIT_WAIT);
            futures::future::select(ended, late).await;
            cx.update(|cx| cx.quit());
        })
        .detach();
    }

    /// Hands `planned` to the manager.
    /// [`Self::start_operation`] in the numbered queue, calling `done`
    /// when the operation ends in any way.
    pub(crate) fn start_operation_then(
        &mut self,
        planned: Planned,
        done: FinishHook,
        cx: &mut Context<Self>,
    ) {
        let id = self.start_operation_id(planned, true, None, None, cx);
        self.operations.on_finished.push((id, done));
    }

    /// Starts an operation; `done` runs when it has ended in any way.
    pub(crate) fn start_then(
        &mut self,
        planned: Planned,
        queued: bool,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, &gpui::WeakEntity<Self>, &mut Context<Self>) + 'static,
    ) {
        let id = self.start_operation_id(planned, queued, None, None, cx);
        let this = cx.entity().downgrade();
        let hook: FinishHook = Box::new(move |cx| {
            let weak = this.clone();
            let _ = this.update(cx, |this, cx| done(this, &weak, cx));
        });
        self.operations.on_finished.push((id, hook));
    }

    fn run_finished_hook(&mut self, id: OperationId, cx: &mut Context<Self>) {
        if let Some(i) = self
            .operations
            .on_finished
            .iter()
            .position(|(i, _)| *i == id)
        {
            let (_, done) = self.operations.on_finished.remove(i);
            cx.defer(done);
        }
    }

    pub(crate) fn start_operation(
        &mut self,
        planned: Planned,
        queued: bool,
        source: Option<Entity<FilePanel>>,
        after: Option<(Entity<FilePanel>, OsString)>,
        cx: &mut Context<Self>,
    ) {
        self.start_operation_id(planned, queued, source, after, cx);
    }

    /// Starts an operation that has no window of its own, only its line in
    /// the main window.
    pub(crate) fn start_in_panel(&mut self, planned: Planned, cx: &mut Context<Self>) {
        let id = self.start_operation_id(planned, false, None, None, cx);
        self.operations.dismissed.push(WindowKey::Operation(id));
    }

    /// [`Self::start_operation`], returning the operation's id.
    fn start_operation_id(
        &mut self,
        planned: Planned,
        queued: bool,
        source: Option<Entity<FilePanel>>,
        after: Option<(Entity<FilePanel>, OsString)>,
        cx: &mut Context<Self>,
    ) -> OperationId {
        let (asker, questions) = ChannelAsker::new();
        let forward = self.operations.questions_tx.clone();
        let name = planned.name.clone();
        // Tag each question with the operation's id and name for the
        // dialog; the id is known once the manager has the operation.
        let (id_tx, id_rx) = std::sync::mpsc::channel::<OperationId>();
        std::thread::Builder::new()
            .name("op-asker".into())
            .spawn(move || {
                let Ok(id) = id_rx.recv() else {
                    return;
                };
                for question in questions {
                    if forward
                        .unbounded_send((id, name.clone(), question))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .ok();
        let queue = if queued {
            QueueId::Numbered(1)
        } else {
            QueueId::Free
        };
        let id = self.operations.manager.add(
            planned.name.clone(),
            planned.operation,
            Box::new(asker),
            queue,
        );
        let _ = id_tx.send(id);
        self.operations.rows.push(OpRow {
            id,
            name: planned.name,
            queue,
            started: false,
            state: None,
            progress: None,
            after,
            source,
            done_message: None,
            started_at: None,
        });
        cx.notify();
        id
    }

    /// The operation a progress window with `key` shows now.
    pub(crate) fn op_snapshot(&self, key: WindowKey) -> Option<OpSnapshot> {
        let rows = &self.operations.rows;
        let row = match key {
            WindowKey::Operation(id) => rows.iter().find(|r| r.id == id)?,
            WindowKey::Queue(queue) => rows
                .iter()
                .filter(|r| r.queue == queue)
                .find(|r| r.started)
                .or_else(|| rows.iter().find(|r| r.queue == queue))?,
        };
        let waiting = match key {
            WindowKey::Operation(_) => 0,
            WindowKey::Queue(queue) => rows
                .iter()
                .filter(|r| r.queue == queue && r.id != row.id)
                .count(),
        };
        Some(OpSnapshot {
            id: row.id,
            name: row.name.clone(),
            started: row.started,
            paused: row.state == Some(OperationState::Paused),
            progress: row.progress.clone().unwrap_or_default(),
            elapsed: row.started_at.map(|t| t.elapsed()).unwrap_or_default(),
            waiting,
        })
    }

    /// Pause or resume.
    pub(crate) fn toggle_pause(&mut self, id: OperationId, cx: &mut Context<Self>) {
        if let Some(control) = self.operations.manager.control(id) {
            if control.is_paused() {
                control.resume();
            } else {
                control.pause();
            }
        }
        cx.notify();
    }

    /// "View all" in a progress window: the strip lists the whole queue.
    pub(crate) fn show_all_operations(&mut self, cx: &mut Context<Self>) {
        self.operations.show_queue = true;
        cx.notify();
    }

    /// Cancel one operation. A question it is waiting on gets its close
    /// answer (Abort/Cancel), or the worker would wait for it forever.
    pub(crate) fn cancel_operation(
        &mut self,
        id: OperationId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.operations.manager.cancel(id);
        let (mine, others): (Questions, Questions) = std::mem::take(&mut self.questions)
            .into_iter()
            .partition(|(q, ..)| *q == id);
        self.questions = others;
        for (_, _, pending) in mine {
            let close = pending.question.on_close;
            pending.answer(close);
        }
        if let Some(crate::dialog::Dialog::Question {
            op_id,
            pending: Some(_),
            ..
        }) = &self.dialog
            && *op_id == id
            && let Some(crate::dialog::Dialog::Question {
                pending: Some(pending),
                ..
            }) = self.dialog.take()
        {
            let close = pending.question.on_close;
            pending.answer(close);
            self.focus_active(window, cx);
            self.show_next_question(window, cx);
        }
        cx.notify();
    }

    /// A progress window went away ("To panel", its close button): the
    /// operation goes on in the strip.
    pub(crate) fn progress_window_closed(&mut self, key: WindowKey) {
        self.operations.windows.retain(|w| w.key != key);
        if !self.operations.dismissed.contains(&key) {
            self.operations.dismissed.push(key);
        }
    }

    /// Upstream `ShowOperation`: after an operation started, its window
    /// (or its queue's) per `ProgressKind`. Shown only if it still runs
    /// after a moment, so quick operations do not flash a window.
    fn schedule_progress_window(&mut self, id: OperationId, cx: &mut Context<Self>) {
        use dc_config::ProgressKind;
        let kind = Config::get(cx).settings.file_operations.progress_kind;
        if kind == ProgressKind::OperationsPanel {
            return;
        }
        let Some(row) = self.operations.rows.iter().find(|r| r.id == id) else {
            return;
        };
        let key = match row.queue {
            QueueId::Free => WindowKey::Operation(id),
            queue => WindowKey::Queue(queue),
        };
        if self.operations.dismissed.contains(&key)
            || self.operations.windows.iter().any(|w| w.key == key)
        {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(700))
                .await;
            // The window draws itself while it opens and reads the
            // workspace then: open it outside the workspace's update.
            let Ok(Some((main, snap))) = this.update(cx, |this, _| {
                let ops = &this.operations;
                // Sent to the panel, or a question came up, meanwhile.
                if ops.windows.iter().any(|w| w.key == key)
                    || ops.dismissed.contains(&key)
                    || ops.is_asking()
                {
                    return None;
                }
                Some((ops.main_window, this.op_snapshot(key)?))
            }) else {
                return;
            };
            let minimized = kind == ProgressKind::SeparateWindowMinimized;
            let workspace = this.clone();
            let Some((handle, view)) = cx.update(|cx| {
                crate::progress_window::open(workspace, main, key, snap, minimized, cx)
            }) else {
                return;
            };
            let _ = this.update(cx, |this, _| {
                this.operations
                    .windows
                    .push(OpenWindow { key, handle, view });
            });
        })
        .detach();
    }

    /// A plugin's question is waiting or on the screen, or no more.
    pub(crate) fn set_plugin_asking(&mut self, asking: bool, cx: &mut Context<Self>) {
        self.operations.plugin_asking = asking;
        self.update_progress_windows(cx);
    }

    /// Redraws the progress windows; closes those with nothing left, and
    /// all of them while an operation asks: the question is in the main
    /// window, which a desktop (GNOME) may not let us raise above them.
    /// They come back once it is answered.
    fn update_progress_windows(&mut self, cx: &mut Context<Self>) {
        let asking = self.operations.is_asking();
        if self.operations.hidden_for_question && !asking {
            let running: Vec<OperationId> = self
                .operations
                .rows
                .iter()
                .filter(|row| row.started)
                .map(|row| row.id)
                .collect();
            for id in running {
                self.schedule_progress_window(id, cx);
            }
        }
        self.operations.hidden_for_question = asking;
        let mut keep = Vec::new();
        for window in std::mem::take(&mut self.operations.windows) {
            if let Some(snap) = self.op_snapshot(window.key).filter(|_| !asking) {
                let updated = window
                    .view
                    .update(cx, |view, cx| view.set_snapshot(snap, cx));
                if updated.is_ok() {
                    keep.push(window);
                }
            } else {
                // Not from inside another window's update.
                let handle = window.handle;
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                });
            }
        }
        self.operations.windows = keep;
        let rows = &self.operations.rows;
        self.operations.dismissed.retain(|key| match key {
            WindowKey::Queue(queue) => rows.iter().any(|r| r.queue == *queue),
            WindowKey::Operation(id) => rows.iter().any(|r| r.id == *id),
        });
    }

    pub(crate) fn on_op_message(
        &mut self,
        message: OpMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match message {
            OpMessage::Question(id, name, question) => {
                self.questions.push_back((id, name, question));
                self.show_next_question(window, cx);
            }
            OpMessage::Manager(event) => {
                self.operations.main_window = Some(window.window_handle());
                self.on_manager_event(event, cx);
                self.update_progress_windows(cx);
            }
        }
        cx.notify();
    }

    fn row(&mut self, id: OperationId) -> Option<&mut OpRow> {
        self.operations.rows.iter_mut().find(|row| row.id == id)
    }

    fn on_manager_event(&mut self, event: ManagerEvent, cx: &mut Context<Self>) {
        match event {
            ManagerEvent::Added { .. } => {}
            ManagerEvent::Started(id) => {
                if let Some(row) = self.row(id) {
                    row.started = true;
                    row.started_at = Some(std::time::Instant::now());
                }
                self.schedule_progress_window(id, cx);
            }
            ManagerEvent::Moved { id, queue, .. } => {
                if let Some(row) = self.row(id) {
                    row.queue = queue;
                }
            }
            ManagerEvent::Operation(id, OperationEvent::State(state)) => {
                if let Some(row) = self.row(id) {
                    row.state = Some(state);
                }
            }
            ManagerEvent::Operation(id, OperationEvent::Progress(progress)) => {
                if let Some(row) = self.row(id) {
                    row.progress = Some(progress);
                }
            }
            ManagerEvent::Operation(id, OperationEvent::Finished(result)) => {
                self.run_finished_hook(id, cx);
                let Some(index) = self.operations.rows.iter().position(|row| row.id == id) else {
                    return;
                };
                let row = self.operations.rows.remove(index);
                self.operation_finished(row, result, cx);
            }
            ManagerEvent::Removed(id) => {
                // Cancelled before it started: no Finished event.
                self.operations.rows.retain(|row| row.id != id);
                self.run_finished_hook(id, cx);
            }
        }
    }

    fn operation_finished(
        &mut self,
        row: OpRow,
        result: Result<dc_core::OpOutcome, OpError>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(outcome) => {
                if let Some(message) = row.done_message {
                    self.show_message(message, cx);
                }
                // Upstream keeps the selection when something was skipped.
                if outcome.complete
                    && let Some(source) = &row.source
                {
                    source.update(cx, |panel, cx| {
                        panel.update_model(cx, |m| m.clear_selection())
                    });
                }
            }
            Err(OpError::Aborted) => {}
            Err(err) => self.show_message(format!("{}: {err}", row.name), cx),
        }
        if let Some((panel, name)) = row.after {
            panel.update(cx, |panel, cx| panel.focus_name(name, cx));
        }
        // Archives and servers are not watched: list them again, unless
        // that would connect.
        for panel in self.all_panels() {
            panel.update(cx, |panel, cx| {
                let offline = panel
                    .location()
                    .server()
                    .is_some_and(|s| !dc_vfs_net::Network::global().is_connected(s))
                    || panel
                        .location()
                        .plugin()
                        .is_some_and(|name| !crate::file_systems::is_running(name));
                if !panel.is_watched() && !offline {
                    panel.refresh(cx);
                }
            });
        }
    }

    // --- commands -------------------------------------------------------------

    /// F5 / F6 (upstream `cm_Copy`, `cm_Rename`): the dialog with the other
    /// panel as target.
    pub(crate) fn transfer_dialog(
        &mut self,
        transfer: Transfer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if transfer == Transfer::Move && self.refuses_changes(cx) {
            return;
        }
        let source = self.active_panel().clone();
        let (from, names) = {
            let panel = source.read(cx);
            let names: Vec<OsString> = panel
                .model()
                .targets()
                .iter()
                .map(|r| r.entry.name.clone())
                .collect();
            (panel.location().clone(), names)
        };
        if names.is_empty() {
            return self.tell_if_gone(cx);
        }
        let target_location = self.other_panel().read(cx).location().clone();
        let confirm = {
            let confirmations = Config::get(cx).settings.file_operations.confirmations;
            match transfer {
                Transfer::Copy => confirmations.copy,
                Transfer::Move => confirmations.move_,
            }
        };
        self.transfer_prompt(
            transfer,
            from,
            names,
            &target_location,
            Some(source),
            confirm,
            window,
            cx,
        );
    }

    /// The selection (or the cursor's entry) of the active panel, if it is
    /// a local directory, and the directory Alt+F5 / Alt+F9 write to: the
    /// other panel's, or the active one's with `PackHere` / `ExtractHere`
    /// (upstream's default parameter).
    fn local_targets(
        &mut self,
        params: &[String],
        here: &str,
        cx: &mut Context<Self>,
    ) -> Option<(
        Entity<FilePanel>,
        std::path::PathBuf,
        Vec<OsString>,
        Location,
    )> {
        let source = self.active_panel().clone();
        let panel = source.read(cx);
        let Location::Local(dir) = panel.location().clone() else {
            return None;
        };
        let names: Vec<OsString> = panel
            .model()
            .targets()
            .iter()
            .map(|row| row.entry.name.clone())
            .collect();
        if names.is_empty() {
            self.show_message(tr("No files selected").into(), cx);
            return None;
        }
        let target = if params.iter().any(|p| p.eq_ignore_ascii_case(here)) {
            Location::Local(dir.clone())
        } else {
            self.other_panel().read(cx).location().clone()
        };
        Some((source, dir, names, target))
    }

    /// Alt+F5 (upstream `cm_PackFiles`, `fpackdlg.pas`): the archive path,
    /// proposed in the other panel with the last used format; "separate
    /// archives" packs each entry into its own.
    pub(crate) fn pack_dialog(
        &mut self,
        params: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.active_panel().read(cx).location(), Location::Local(_)) {
            self.show_message(
                tr("Only local files can be packed; copy files to an archive with F5").into(),
                cx,
            );
            return;
        }
        let Some((source, dir, names, target)) = self.local_targets(params, "PackHere", cx) else {
            return;
        };
        let Location::Local(target_dir) = target else {
            // Upstream packs into the open archive; F5 does that here.
            self.show_message(
                tr("To add files to the open archive, copy them (F5)").into(),
                cx,
            );
            return;
        };
        let ext = self.last_pack_ext.clone();
        let initial = target_dir.join(ops::archive_name(&dir, &names, &ext));
        let title = match names.as_slice() {
            [one] => trf!("Pack \"{}\" to the archive:", one.to_string_lossy()),
            _ => trf!("Pack {} items to the archive:", names.len()),
        };
        let base = Location::Local(dir.clone());
        self.open_prompt_with_checks(
            title,
            &initial.to_string_lossy(),
            true,
            vec![
                (tr("Move to archive").into(), false),
                (
                    tr("Create separate archives, one per selected file/dir").into(),
                    false,
                ),
                (tr("Encrypt (asks for a password)").into(), false),
            ],
            move |_, text, queued, checks, _, cx| {
                let move_ = checks.first().copied().unwrap_or(false);
                let separate = checks.get(1).copied().unwrap_or(false);
                let encrypt = checks.get(2).copied().unwrap_or(false);
                let (dir, names, base, source) =
                    (dir.clone(), names.clone(), base.clone(), source.clone());
                let lookup = crate::location::file_task(move || {
                    let (folder, name) = ops::split_target(&text);
                    match (Location::parse(&folder, &base), name) {
                        (Some(Location::Local(folder)), Some(name)) => Ok(folder.join(name)),
                        _ => Err(format!("{text}: no such directory")),
                    }
                });
                cx.spawn(async move |this, cx| {
                    let archive = lookup.await;
                    this.update(cx, |this, cx| {
                        let archive = match archive {
                            Ok(archive) => archive,
                            Err(message) => return this.show_message(message, cx),
                        };
                        let ext = ops::archive_ext(&archive);
                        if let Some(ext) = &ext {
                            this.last_pack_ext = ext.clone();
                        }
                        let settings = Config::get(cx).settings.file_operations.clone();
                        let plans = if separate {
                            let folder = archive.parent().unwrap_or(&dir).to_owned();
                            let ext = ext.unwrap_or_else(|| "zip".into());
                            names
                                .iter()
                                .map(|name| {
                                    let one = std::slice::from_ref(name);
                                    let archive = folder.join(ops::archive_name(&dir, one, &ext));
                                    ops::plan_pack_with(
                                        &dir, one, &archive, move_, encrypt, &settings,
                                    )
                                })
                                .collect::<Result<Vec<_>, _>>()
                        } else {
                            ops::plan_pack_with(&dir, &names, &archive, move_, encrypt, &settings)
                                .map(|p| vec![p])
                        };
                        match plans {
                            Ok(plans) => {
                                let queued = queued || plans.len() > 1;
                                for planned in plans {
                                    this.start_operation(
                                        planned,
                                        queued,
                                        Some(source.clone()),
                                        None,
                                        cx,
                                    );
                                }
                            }
                            Err(message) => this.show_message(message, cx),
                        }
                    })
                    .ok();
                })
                .detach();
            },
            window,
            cx,
        );
    }

    /// Keeps the extract dialog's choices for next time (saved only when
    /// they changed).
    fn remember_extract(&mut self, separate: bool, overwrite: bool, cx: &mut Context<Self>) {
        let now = &Config::get(cx).settings.file_operations;
        if (now.extract_separate_folder, now.extract_overwrite) == (separate, overwrite) {
            return;
        }
        let result = cx.update_global::<Config, _>(|config, _| {
            let settings = &mut config.settings.file_operations;
            settings.extract_separate_folder = separate;
            settings.extract_overwrite = overwrite;
            config.save()
        });
        if let Err(err) = result {
            tracing::warn!("extract choice not saved: {err}");
        }
    }

    /// Alt+F9 (upstream `cm_ExtractFiles`, `fextractdlg.pas`): extracts the
    /// selected archives whole into the other panel's directory, one after
    /// another; inside an archive it is F5.
    pub(crate) fn extract_dialog(
        &mut self,
        params: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            self.active_panel().read(cx).location(),
            Location::Archive { .. }
        ) {
            self.transfer_dialog(Transfer::Copy, window, cx);
            return;
        }
        let Some((source, dir, names, target)) = self.local_targets(params, "ExtractHere", cx)
        else {
            return;
        };
        let archives: Vec<OsString> = names
            .into_iter()
            .filter(|name| crate::archives::is_archive(name))
            .collect();
        if archives.is_empty() {
            self.show_message(tr("No archives selected").into(), cx);
            return;
        }
        let Location::Local(target_dir) = target else {
            self.show_message(
                tr("Archives extract into local directories only").into(),
                cx,
            );
            return;
        };
        let title = match archives.as_slice() {
            [one] => trf!("Extract \"{}\" to:", one.to_string_lossy()),
            _ => trf!("Extract {} archives to:", archives.len()),
        };
        let initial = Location::Local(target_dir.to_path_buf()).with_separator();
        let base = Location::Local(dir.clone());
        let settings = &Config::get(cx).settings.file_operations;
        let (separate, overwrite) = (settings.extract_separate_folder, settings.extract_overwrite);
        self.open_prompt_with_checks(
            title,
            &initial,
            true,
            vec![
                (
                    tr("Unpack each archive to a separate subfolder (name of the archive)").into(),
                    separate,
                ),
                (tr("Overwrite existing files").into(), overwrite),
            ],
            move |this, text, queued, checks, _, cx| {
                let separate = checks.first().copied().unwrap_or(false);
                let overwrite = checks.get(1).copied().unwrap_or(false);
                this.remember_extract(separate, overwrite, cx);
                let (dir, archives, base, source) =
                    (dir.clone(), archives.clone(), base.clone(), source.clone());
                let lookup =
                    crate::location::file_task(move || match Location::parse(&text, &base) {
                        Some(Location::Local(dest)) => Ok(dest),
                        _ => Err(format!("{text}: no such directory")),
                    });
                cx.spawn(async move |this, cx| {
                    let dest = lookup.await;
                    this.update(cx, |this, cx| {
                        let dest = match dest {
                            Ok(dest) => dest,
                            Err(message) => return this.show_message(message, cx),
                        };
                        let mut settings = Config::get(cx).settings.file_operations.clone();
                        if overwrite {
                            settings.file_exists = dc_core::options::FileExists::Overwrite;
                        }
                        let plans =
                            ops::plan_extract_archives(&dir, &archives, &dest, separate, &settings);
                        // Several archives run one after another (upstream: a
                        // new queue).
                        let queued = queued || plans.len() > 1;
                        for planned in plans {
                            this.start_operation(planned, queued, Some(source.clone()), None, cx);
                        }
                    })
                    .ok();
                })
                .detach();
            },
            window,
            cx,
        );
    }

    /// Alt+Shift+F9 (upstream `cm_TestArchive`): reads the selected
    /// archives through and says whether they are intact.
    pub(crate) fn test_archives(&mut self, ask: bool, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self.active_panel().read(cx);
        let Location::Local(dir) = panel.location() else {
            self.show_message(
                tr("Select the archive files in a local directory").into(),
                cx,
            );
            return;
        };
        let archives: Vec<std::path::PathBuf> = panel
            .model()
            .targets()
            .iter()
            .filter(|row| crate::archives::is_archive(&row.entry.name))
            .map(|row| dir.join(&row.entry.name))
            .collect();
        if archives.is_empty() {
            self.show_message(tr("No archives selected").into(), cx);
            return;
        }
        if ask
            && Config::get(cx)
                .settings
                .file_operations
                .confirmations
                .test_archive
        {
            return self.open_confirm(
                tr("Do you want to test selected archives?"),
                |this, window, cx| this.test_archives(false, window, cx),
                window,
                cx,
            );
        }
        let what = match archives.as_slice() {
            [one] => one
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            _ => format!("{} archives", archives.len()),
        };
        let planned = Planned {
            name: trf!("Test {what}", what),
            operation: Box::new(crate::archives::Test(archives)),
        };
        let id = self.start_operation_id(planned, false, None, None, cx);
        if let Some(row) = self.row(id) {
            row.done_message = Some(trf!("Test {what}: no errors found", what));
        }
    }

    /// The copy/move dialog with `target` filled in, or the transfer at
    /// once when not `ask`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn transfer_prompt(
        &mut self,
        transfer: Transfer,
        from: Location,
        names: Vec<OsString>,
        target: &Location,
        source: Option<Entity<FilePanel>>,
        ask: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial = target.with_separator();
        let what = if names.len() == 1 {
            format!("\"{}\"", names[0].to_string_lossy())
        } else {
            format!("{} items", names.len())
        };
        let form = ask
            .then(|| cx.new(|cx| crate::transfer_options::TransferForm::new(transfer, window, cx)));
        let options = form.clone();
        let submit = move |this: &mut Workspace,
                           text: String,
                           queued: bool,
                           _: &mut Window,
                           cx: &mut Context<Workspace>| {
            let settings = match &form {
                Some(form) => {
                    let form = form.clone();
                    let settings = form.update(cx, |form, cx| form.settings(cx));
                    match settings {
                        Ok(settings) => settings,
                        Err(err) => {
                            return this.show_message(trf!("Settings not saved: {err}", err), cx);
                        }
                    }
                }
                None => Config::get(cx).settings.file_operations.clone(),
            };
            this.resolve_and_transfer(
                transfer,
                from.clone(),
                names.clone(),
                text,
                queued,
                source.clone(),
                settings,
                cx,
            );
        };
        if ask {
            self.open_prompt(
                match transfer {
                    Transfer::Copy => trf!("Copy {} to:", what),
                    Transfer::Move => trf!("Move/rename {} to:", what),
                },
                &initial,
                true,
                submit,
                window,
                cx,
            );
            if let Some(crate::dialog::Dialog::Prompt { options: slot, .. }) = &mut self.dialog {
                *slot = options;
            }
        } else {
            submit(self, initial, false, window, cx);
        }
    }

    /// Shift+F5 (upstream `cm_CopySamePanel`): a copy in the same directory.
    pub(crate) fn copy_in_place(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.active_panel().clone();
        let Some(row) = source.read(cx).model().cursor_row() else {
            return;
        };
        let entry = row.entry.name.clone();
        let (_, name) = own_folder(source.read(cx).location(), &entry);
        let initial = name.to_string_lossy().into_owned();
        let old = initial.clone();
        self.open_prompt(
            tr("Copy as:"),
            &initial,
            false,
            move |this, text, _, _, cx| {
                // As it was: a name may begin or end with a space.
                if text != old {
                    this.transfer_in_place(Transfer::Copy, &source, &entry, &text, true, cx);
                }
            },
            window,
            cx,
        );
    }

    /// A name was typed in the panel (upstream `cm_RenameOnly`).
    pub(crate) fn rename_in_row(
        &mut self,
        panel: &Entity<FilePanel>,
        entry: &OsStr,
        to: &str,
        follow: bool,
        cx: &mut Context<Self>,
    ) {
        self.transfer_in_place(Transfer::Move, panel, entry, to, follow, cx);
    }

    /// Copies or renames `entry` within its own directory; with `follow`
    /// the cursor goes to the new name.
    fn transfer_in_place(
        &mut self,
        transfer: Transfer,
        panel: &Entity<FilePanel>,
        entry: &OsStr,
        to: &str,
        follow: bool,
        cx: &mut Context<Self>,
    ) {
        let (from, name) = own_folder(panel.read(cx).location(), entry);
        let text = to.trim();
        if text.is_empty() {
            return;
        }
        let target = Target::As(from.clone(), OsString::from(text));
        let settings = Config::get(cx).settings.file_operations.clone();
        match ops::plan_transfer(
            transfer,
            &from,
            std::slice::from_ref(&name),
            &target,
            &settings,
        ) {
            Ok(planned) => {
                let after = follow.then(|| (panel.clone(), OsString::from(text)));
                self.start_operation(planned, false, None, after, cx);
            }
            Err(message) => self.show_message(message, cx),
        }
    }

    /// Looks the typed target up off the UI thread, then plans and starts.
    #[allow(clippy::too_many_arguments)]
    fn resolve_and_transfer(
        &mut self,
        transfer: Transfer,
        from: Location,
        names: Vec<OsString>,
        text: String,
        queued: bool,
        source: Option<Entity<FilePanel>>,
        settings: dc_config::FileOperations,
        cx: &mut Context<Self>,
    ) {
        let base = from.clone();
        let single = names.len() == 1;
        let lookup = crate::location::off_ui(move || {
            if let Some(location) = Location::parse(&text, &base) {
                return ops::remote_target(location, text.trim().ends_with('/'), single);
            }
            let (dir, name) = ops::split_target(&text);
            match (Location::parse(&dir, &base), name) {
                (Some(dir), Some(name)) if single => Ok(Target::As(dir, name)),
                (Some(_), Some(_)) => Err(format!("{text}: no such directory")),
                _ => Err(format!("{text}: no such directory")),
            }
        });
        cx.spawn(async move |this, cx| {
            let target = lookup
                .await
                .unwrap_or_else(|_| Err(tr("The target could not be looked up").into()));
            this.update(cx, |this, cx| {
                let planned = target.and_then(|target| {
                    ops::plan_transfer(transfer, &from, &names, &target, &settings)
                });
                match planned {
                    Ok(planned) => this.start_operation(planned, queued, source, None, cx),
                    Err(message) => this.show_message(message, cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// F7 (upstream `cm_MakeDir`): the cursor's name as a suggestion.
    /// Says so if nothing can be changed where the active panel is, before
    /// anything is asked.
    pub(crate) fn refuses_changes(&mut self, cx: &mut Context<Self>) -> bool {
        let location = self.active_panel().read(cx).location();
        if location.git().is_none() {
            return false;
        }
        let message = ops::read_only(location);
        self.show_message(message, cx);
        true
    }

    pub(crate) fn make_dir_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refuses_changes(cx) {
            return;
        }
        let panel = self.active_panel().clone();
        let (location, suggestion) = {
            let p = panel.read(cx);
            let suggestion = p
                .model()
                .cursor_row()
                .map(|row| row.name.clone())
                .unwrap_or_default();
            (p.location().clone(), suggestion)
        };
        self.open_prompt(
            tr("Create new directory:"),
            &suggestion,
            false,
            move |this, text, _, _, cx| match ops::plan_mkdir(&location, &text) {
                Ok((planned, first)) => {
                    this.start_operation(planned, false, None, Some((panel.clone(), first)), cx)
                }
                Err(message) => this.show_message(message, cx),
            },
            window,
            cx,
        );
    }

    /// F8 / Del (upstream `cm_Delete`; `trashcan=reversesetting` flips the
    /// trash setting, `trashcan=on/off` sets it).
    pub(crate) fn delete_dialog(
        &mut self,
        params: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuses_changes(cx) {
            return;
        }
        let panel = self.active_panel().clone();
        let (location, names) = {
            let p = panel.read(cx);
            let names: Vec<OsString> = p
                .model()
                .targets()
                .iter()
                .map(|r| r.entry.name.clone())
                .collect();
            (p.location().clone(), names)
        };
        if names.is_empty() {
            return self.tell_if_gone(cx);
        }
        let file_operations = Config::get(cx).settings.file_operations.clone();
        let mut trash = file_operations.use_trash;
        match actions::param(params, "trashcan") {
            Some("reversesetting") => trash = !trash,
            Some("setting") | None => {}
            Some(value) => trash = matches!(value, "1" | "true" | "on" | "yes"),
        }
        let trash = trash && location.local_dir().is_some();
        let confirm = if trash {
            file_operations.confirmations.delete_to_trash
        } else {
            file_operations.confirmations.delete
        };
        let title = match (names.as_slice(), trash) {
            ([one], true) => trf!("Move \"{}\" to the trash?", one.to_string_lossy()),
            ([one], false) => trf!("Delete \"{}\"?", one.to_string_lossy()),
            (_, true) => trf!("Move {} items to the trash?", names.len()),
            (_, false) => trf!("Delete {} items?", names.len()),
        };
        let run = move |this: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>| {
            match ops::plan_delete(&location, &names, trash, &file_operations) {
                Ok(planned) => this.start_operation(planned, false, Some(panel.clone()), None, cx),
                Err(message) => this.show_message(message, cx),
            }
        };
        if confirm {
            self.open_confirm(title, run, window, cx);
        } else {
            run(self, window, cx);
        }
    }

    /// `cm_Wipe`: overwrite and delete the selection, after a confirmation
    /// (upstream always asks, `rsMsgWipeSel`). Local files only.
    pub(crate) fn wipe_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refuses_changes(cx) {
            return;
        }
        let panel = self.active_panel().clone();
        let (dir, names) = {
            let p = panel.read(cx);
            let Location::Local(dir) = p.location().clone() else {
                self.show_message(tr("Only local files can be wiped").into(), cx);
                return;
            };
            let names: Vec<OsString> = p
                .model()
                .targets()
                .iter()
                .map(|r| r.entry.name.clone())
                .collect();
            (dir, names)
        };
        if names.is_empty() {
            return;
        }
        let title = match names.as_slice() {
            [one] => trf!("Wipe selected \"{}\"?", one.to_string_lossy()),
            _ => trf!("Wipe {} selected files/directories?", names.len()),
        };
        self.open_confirm(
            title,
            move |this, _, cx| {
                let settings = &Config::get(cx).settings.file_operations;
                let planned = ops::plan_wipe(&dir, &names, settings);
                this.start_operation(planned, false, Some(panel.clone()), None, cx);
            },
            window,
            cx,
        );
    }

    /// `cm_SymLink` / `cm_HardLink` (upstream `TMainCommands.cm_SymLink`,
    /// `cm_HardLink`): one local file under the cursor (or the one
    /// selected); the link goes into `params[0]`, else the other panel's
    /// folder when it is local, else this one.
    pub(crate) fn link_dialog(
        &mut self,
        kind: dc_vfs_local::LinkKind,
        params: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (dir, existing) = {
            let panel = self.active_panel().read(cx);
            let Location::Local(dir) = panel.location().clone() else {
                self.show_message(tr("Links can only be made to local files").into(), cx);
                return;
            };
            let targets = panel.model().targets();
            let row = match targets.as_slice() {
                [one] => *one,
                [] => return self.show_message(tr("No files selected").into(), cx),
                _ => return self.show_message(tr("Too many files selected").into(), cx),
            };
            // A flat view names entries by relative path.
            let existing = dir.join(&row.entry.name);
            (dir, existing)
        };
        let link_dir = match params.first() {
            Some(dir) => std::path::PathBuf::from(dir),
            None => match self.other_panel().read(cx).location() {
                Location::Local(other) => other.clone(),
                _ => dir.clone(),
            },
        };
        let name = existing.file_name().unwrap_or_default().to_owned();
        self.open_link_form(kind, existing, link_dir.join(name), dir, window, cx);
    }

    /// Upstream's `ShowSymLinkForm` / `ShowHardLinkForm`: the file the link
    /// points to and the link's name, both relative to `cwd` when typed so.
    pub(crate) fn open_link_form(
        &mut self,
        kind: dc_vfs_local::LinkKind,
        existing: std::path::PathBuf,
        link: std::path::PathBuf,
        cwd: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use dc_core::journal::{self, Action, Area, What};
        use dc_vfs_local::LinkKind;
        let (title, checks) = match kind {
            LinkKind::Symbolic => (
                tr("Create symbolic link"),
                vec![(tr("Use relative path when possible").into(), false)],
            ),
            LinkKind::Hard => (tr("Create hard link"), Vec::new()),
        };
        self.open_prompt_pair(
            title,
            (
                tr("Destination that the link will point to").into(),
                &existing.to_string_lossy(),
            ),
            (tr("Link name").into(), &link.to_string_lossy()),
            checks,
            move |_, existing, link, checks, _, cx| {
                let relative = checks.first().copied().unwrap_or(false);
                let cwd = cwd.clone();
                let make = crate::location::file_task(move || {
                    let made = dc_vfs_local::create_link(
                        kind,
                        std::path::Path::new(&existing),
                        std::path::Path::new(&link),
                        &cwd,
                        relative,
                    );
                    let (path, to) = (link.clone().into(), Some(existing.clone().into()));
                    let what = match &made {
                        Ok(_) => What::Done {
                            action: Action::Link,
                            path,
                            to,
                        },
                        Err(err) => What::Failed {
                            action: "create link",
                            path,
                            error: err.to_string(),
                        },
                    };
                    journal::write(Area::Files, what);
                    made.map_err(|err| {
                        let what = match kind {
                            LinkKind::Symbolic => tr("Error creating symlink"),
                            LinkKind::Hard => tr("Error creating hardlink"),
                        };
                        format!("{what}: {link}: {err}")
                    })
                });
                cx.spawn(async move |this, cx| {
                    let result = make.await;
                    let _ = this.update(cx, |this, cx| match result {
                        Err(message) => this.show_message(message, cx),
                        Ok(()) => {
                            for panel in this.all_panels() {
                                panel.update(cx, |panel, cx| {
                                    if !panel.is_watched() {
                                        panel.refresh(cx);
                                    }
                                });
                            }
                        }
                    });
                })
                .detach();
            },
            window,
            cx,
        );
    }

    /// `cm_Search` (Alt+F7), `cm_AddNewSearch`: another Find Files window for
    /// the active panel's folder (its archive's folder inside an archive),
    /// filled in from the search template named in `params`.
    pub(crate) fn open_find(
        &mut self,
        params: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start = match self.active_panel().read(cx).location().outermost() {
            Location::Archive { archive, .. } => Location::Local(
                archive
                    .parent()
                    .map(std::path::Path::to_owned)
                    .or_else(crate::location::home_dir)
                    .unwrap_or_else(|| "/".into()),
            ),
            place if place.is_plugin_root() => {
                return self.show_message(tr("Search in: choose a plugin").into(), cx);
            }
            place => place,
        };
        let template = params.first().map(String::as_str);
        let main = (cx.entity().downgrade(), window.window_handle());
        self.find_windows
            .extend(crate::find::open(main, start, template, cx));
    }

    /// `cm_MultiRename` (Ctrl+M) on the selection (or the cursor's
    /// entry), on the local disk or a server.
    pub(crate) fn open_multi_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refuses_changes(cx) {
            return;
        }
        let panel = self.active_panel().clone();
        let (items, server): (Vec<dc_core::rename::RenameItem>, _) = {
            let p = panel.read(cx);
            let (dir, server) = match p.location() {
                Location::Local(dir) => (dir, None),
                Location::Remote { server, path } => (path, Some(server.clone())),
                _ => {
                    return self.show_message(
                        tr("Files in archives and plugins cannot be renamed together").into(),
                        cx,
                    );
                }
            };
            let items = p
                .model()
                .targets()
                .iter()
                .filter_map(|row| {
                    // A flat view names entries by relative path.
                    let rel = std::path::Path::new(&row.entry.name);
                    let name = rel.file_name()?.to_string_lossy().into_owned();
                    let dir = match rel.parent() {
                        Some(parent) => dir.join(parent),
                        None => dir.clone(),
                    };
                    Some(dc_core::rename::RenameItem {
                        name,
                        dir,
                        modified: row.entry.modified,
                    })
                })
                .collect();
            (items, server)
        };
        if items.is_empty() {
            return;
        }
        crate::multirename::open(
            cx.entity().downgrade(),
            window.window_handle(),
            panel.downgrade(),
            items,
            server,
            cx,
        );
    }

    /// Find Files "Go to file": the active panel shows `path`'s folder
    /// with the cursor on it.
    pub(crate) fn go_to_file(
        &mut self,
        path: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.go_to_location(&Location::Local(path.to_owned()), window, cx);
    }

    /// The active panel shows the folder of `location` with the cursor on
    /// it.
    pub(crate) fn go_to_location(
        &mut self,
        location: &Location,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = location.source_path();
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return;
        };
        let location = location.at(dir.to_owned());
        let name = name.to_owned();
        self.update_active(cx, |panel, cx| panel.navigate(location, Some(name), cx));
        self.focus_active(window, cx);
    }

    /// Find Files "Go to file" on an entry inside an archive: the active
    /// panel opens the archive at the entry's folder, cursor on the entry.
    pub(crate) fn go_to_archive_entry(
        &mut self,
        archive: &std::path::Path,
        inner: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let inner = std::path::Path::new("/").join(inner);
        let (Some(dir), Some(name)) = (inner.parent(), inner.file_name()) else {
            return;
        };
        let location = Location::Archive {
            archive: archive.to_owned(),
            inner: dir.to_owned(),
        };
        let name = name.to_owned();
        self.update_active(cx, |panel, cx| panel.navigate(location, Some(name), cx));
        self.focus_active(window, cx);
    }

    /// Nothing to work on: if that is because the file is deleted, says so.
    fn tell_if_gone(&mut self, cx: &mut Context<Self>) {
        let model = self.active_panel().read(cx).model();
        if !model.targets_or_gone().is_empty() {
            self.show_message(tr(crate::panel::IS_GONE).into(), cx);
        }
    }

    /// Find Files "Feed to panel".
    pub(crate) fn show_results(
        &mut self,
        start: Location,
        results: Vec<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_active(cx, |panel, cx| panel.show_results(start, results, cx));
        self.focus_active(window, cx);
    }

    /// `cm_EditComment` (Ctrl+Z): the cursor file's comment in the
    /// directory's `descript.ion` (upstream `ShowDescrEditDlg`,
    /// `fdescredit.pas`). One line here; line breaks already in a comment
    /// show as " / " and are kept. Local directories only.
    pub(crate) fn edit_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (dir, name) = {
            let panel = self.active_panel().read(cx);
            let Location::Local(dir) = panel.location() else {
                self.show_message(tr("Comments can only be added to local files").into(), cx);
                return;
            };
            let Some(row) = panel.model().cursor_row() else {
                return;
            };
            // A flat view names entries by relative path.
            let rel = std::path::Path::new(&row.entry.name);
            let (Some(name), parent) = (rel.file_name(), rel.parent()) else {
                return;
            };
            let dir = match parent {
                Some(parent) => dir.join(parent),
                None => dir.clone(),
            };
            (dir, name.to_string_lossy().into_owned())
        };
        let read = {
            let (dir, name) = (dir.clone(), name.clone());
            crate::location::file_task(move || dc_vfs_local::descript::read_comment(&dir, &name))
        };
        cx.spawn_in(window, async move |this, cx| {
            let comment = read.await;
            this.update_in(cx, |this, window, cx| {
                let comment = match comment {
                    Ok(comment) => comment.unwrap_or_default(),
                    Err(err) => {
                        return this.show_message(format!("{}: {err}", dir.display()), cx);
                    }
                };
                this.open_prompt(
                    trf!("Comment of \"{name}\"", name),
                    &comment.replace('\n', " / "),
                    false,
                    move |_, text, _, _, cx| {
                        // Keep line breaks the one-line field shows as " / ".
                        let text = if comment.contains('\n') {
                            text.replace(" / ", "\n")
                        } else {
                            text
                        };
                        let (dir, name) = (dir.clone(), name.clone());
                        let write = crate::location::file_task(move || {
                            dc_vfs_local::descript::write_comment(&dir, &name, text.trim())
                                .map_err(|err| format!("{}: {err}", dir.display()))
                        });
                        cx.spawn(async move |this, cx| {
                            if let Err(message) = write.await {
                                let _ = this.update(cx, |this, cx| this.show_message(message, cx));
                            }
                        })
                        .detach();
                    },
                    window,
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }

    /// F3 / F4: the user's own action for the file type (ADR-000121), else
    /// the configured viewer or editor, else the default
    /// application (PLAN decision: no built-in ones; ADR-000086). Of files
    /// that are not local a copy is viewed; editing it would change nothing.
    pub(crate) fn view_or_edit(&mut self, edit: bool, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self.active_panel().read(cx);
        let Some(row) = panel.model().cursor_row() else {
            return self.tell_if_gone(cx);
        };
        if row.entry.is_dir_like() {
            return;
        }
        let Location::Local(dir) = panel.location() else {
            let name = row.entry.name.clone();
            let mut purpose = Purpose::View;
            if edit {
                purpose = Purpose::Edit;
                self.operations.main_window = Some(window.window_handle());
                if let Err(message) = ops::can_put_back(panel.location()) {
                    return self.show_message(message, cx);
                }
            }
            return self.open_copy(self.active_panel().clone(), &name, purpose, cx);
        };
        let path = dir.join(&row.entry.name);
        self.view_or_edit_file(path, edit, window, cx);
    }

    /// F3 / F4 in Find Files on a file that is not local.
    pub(crate) fn view_or_edit_copy(
        &mut self,
        file: crate::copies::Original,
        edit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut purpose = Purpose::View;
        if edit {
            purpose = Purpose::Edit;
            self.operations.main_window = Some(window.window_handle());
            if let Err(message) = ops::can_put_back(&file.dir) {
                return self.show_message(message, cx);
            }
        }
        self.open_original(self.active_panel().clone(), file, purpose, cx);
    }

    /// Looks after the copies in editors until the program ends: what is
    /// saved goes back (upstream `TEditorWaitData.Done`, which waits for the
    /// editor to end; many hand the file to a running one and end at once).
    pub(crate) fn watch_edited(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.watching_edited, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let found = crate::location::off_ui(crate::copies::changed).await;
                let changes = match found {
                    Ok(Some(changes)) => changes,
                    Ok(None) => break,
                    Err(_) => continue,
                };
                let shown = this.update(cx, |this, cx| {
                    for change in changes {
                        this.put_back(change, cx);
                    }
                });
                if shown.is_err() {
                    return;
                }
            }
            this.update(cx, |this, _| this.watching_edited = false).ok();
        })
        .detach();
    }

    /// Copies an edited file back, or asks first.
    fn put_back(&mut self, change: crate::copies::Change, cx: &mut Context<Self>) {
        if Config::get(cx).settings.file_operations.auto_copy_back {
            return self.put_back_now(&change, cx);
        }
        let Some(window) = self.operations.main_window else {
            return;
        };
        let this = cx.entity();
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    let title = trf!(
                        "\"{}\" was changed. Copy it back to {}?",
                        change.name.to_string_lossy(),
                        change.dir
                    );
                    this.open_confirm(
                        title,
                        move |this, _, cx| this.put_back_now(&change, cx),
                        window,
                        cx,
                    );
                })
            });
        });
    }

    fn put_back_now(&mut self, change: &crate::copies::Change, cx: &mut Context<Self>) {
        let settings = Config::get(cx).settings.file_operations.clone();
        match ops::plan_put_back(change, &settings) {
            Ok(planned) => self.start_operation(planned, false, None, None, cx),
            Err(message) => self.show_message(message, cx),
        }
    }

    /// F4 on the local file `path`.
    pub(crate) fn edit_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.view_or_edit_file(path, true, window, cx);
    }

    fn view_or_edit_file(
        &mut self,
        path: PathBuf,
        edit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tools = crate::toolbar::Tools::get(cx);
        let action = if edit { "edit" } else { "view" };
        if let Some(action) = tools.action(action, &path).cloned() {
            return self.run_file_action(&action, Some(path), window, cx);
        }
        self.start_program(
            path.display().to_string(),
            move || tools.view_or_edit(&path, edit),
            cx,
        );
    }

    // --- drawing ----------------------------------------------------------------

    /// Ctrl+C / Ctrl+X (upstream `cm_CopyToClipboard`,
    /// `cm_CutToClipboard`): the selection as a file list other file
    /// managers paste.
    pub(crate) fn files_to_clipboard(&mut self, cut: bool, cx: &mut Context<Self>) {
        let panel = self.active_panel().read(cx);
        let Location::Local(dir) = panel.location() else {
            self.show_message(
                tr("Archive entries cannot go on the clipboard; copy them out first (F5)").into(),
                cx,
            );
            return;
        };
        let paths: Vec<std::path::PathBuf> = panel
            .model()
            .targets()
            .iter()
            .map(|row| dir.join(&row.entry.name))
            .collect();
        if paths.is_empty() {
            return;
        }
        match dc_platform::clipboard::write_files(&paths, cut) {
            Some(Ok(())) => {}
            Some(Err(err)) => {
                return self.show_message(trf!("Clipboard: {err}", err), cx);
            }
            None => cx.write_clipboard_formats(dc_platform::clipboard::encode(&paths, cut)),
        }
        let verb = if cut { tr("Cut") } else { tr("Copied") };
        self.show_message(
            format!("{verb} {} item(s) to the clipboard", paths.len()),
            cx,
        );
    }

    /// Ctrl+V (upstream `cm_PasteFromClipboard`): copy, or move when the
    /// files were cut, into the active panel's folder, without a dialog.
    pub(crate) fn paste_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use dc_platform::clipboard;
        let pasted = clipboard::read_files().or_else(|| {
            let (mime_type, bytes) = cx.read_clipboard_format(&clipboard::paste_formats())?;
            let kde = (mime_type == clipboard::URI_LIST)
                .then(|| cx.read_clipboard_format(&[clipboard::KDE_CUT.to_owned()]))
                .flatten()
                .map(|(_, bytes)| bytes);
            clipboard::decode(&mime_type, &bytes, kde.as_deref())
        });
        let Some(pasted) = pasted else {
            self.show_message(tr("No files on the clipboard").into(), cx);
            return;
        };
        let target = self.active_panel().read(cx).location().clone();
        let transfer = if pasted.cut {
            Transfer::Move
        } else {
            Transfer::Copy
        };
        let mut groups: Vec<(Location, Vec<OsString>)> = Vec::new();
        for path in pasted.paths {
            let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
                continue;
            };
            let from = Location::Local(dir.to_owned());
            match groups.iter_mut().find(|(l, _)| *l == from) {
                Some((_, names)) => names.push(name.to_owned()),
                None => groups.push((from, vec![name.to_owned()])),
            }
        }
        for (from, names) in groups {
            let source = self
                .all_panels()
                .into_iter()
                .find(|panel| *panel.read(cx).location() == from);
            self.transfer_prompt(transfer, from, names, &target, source, false, window, cx);
        }
    }

    /// Something was dropped on a panel (upstream
    /// `TFileViewWithMainCtrl.DropFiles` and `TfrmMain.DropFiles`): copy or
    /// move after the modifier keys, ask for the right button or Alt.
    pub(crate) fn on_drop(
        &mut self,
        target: Location,
        dropped: Dropped,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = Config::get(cx).settings.file_operations.clone();
        // Sources: our own drag's location, or the folders of the files.
        let (groups, button): (Vec<(Location, Vec<OsString>)>, MouseButton) = match dropped {
            Dropped::Own(info) => (vec![(info.source, info.names)], info.button),
            Dropped::External(paths) => {
                let mut groups: Vec<(Location, Vec<OsString>)> = Vec::new();
                for path in paths {
                    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
                        continue;
                    };
                    let from = Location::Local(dir.to_owned());
                    match groups.iter_mut().find(|(l, _)| *l == from) {
                        Some((_, names)) => names.push(name.to_owned()),
                        None => groups.push((from, vec![name.to_owned()])),
                    }
                }
                (groups, MouseButton::Left)
            }
        };
        // Dropping where the files already are does nothing (upstream too),
        // as does dropping a folder on itself.
        let groups: Vec<_> = groups
            .into_iter()
            .filter(|(from, names)| {
                *from != target && !names.iter().any(|n| from.child(n) == target)
            })
            .filter(|(_, names)| !names.is_empty())
            .collect();
        if groups.is_empty() {
            return;
        }
        // Links (upstream `ddoSymLink` / `ddoHardLink`): local files into a
        // local folder; as upstream, only the first file.
        let link = {
            let (groups, target) = (groups.clone(), target.clone());
            move |this: &mut Workspace,
                  kind: dc_vfs_local::LinkKind,
                  window: &mut Window,
                  cx: &mut Context<Workspace>| {
                let first = groups.iter().find_map(|(from, names)| match from {
                    Location::Local(dir) => Some(dir.join(names.first()?)),
                    _ => None,
                });
                match (first, &target) {
                    (Some(existing), Location::Local(dir)) => {
                        let name = existing.file_name().unwrap_or_default().to_owned();
                        let link = dir.join(name);
                        this.open_link_form(kind, existing, link, dir.clone(), window, cx);
                    }
                    _ => this.show_message(tr("Links can only be made to local files").into(), cx),
                }
            }
        };
        let run = move |this: &mut Workspace,
                        transfer: Transfer,
                        window: &mut Window,
                        cx: &mut Context<Workspace>| {
            let dialog = Config::get(cx).settings.file_operations.dialog_on_drop;
            for (from, names) in groups.clone() {
                let source = this
                    .all_panels()
                    .into_iter()
                    .find(|panel| *panel.read(cx).location() == from);
                // One dialog at a time: several source folders go directly.
                let ask = dialog && this.dialog.is_none();
                this.transfer_prompt(transfer, from, names, &target, source, ask, window, cx);
            }
        };
        use dc_vfs_local::LinkKind;
        match drag::effect(&modifiers, button, settings.drop_copies) {
            Effect::Copy => run(self, Transfer::Copy, window, cx),
            Effect::Move => run(self, Transfer::Move, window, cx),
            Effect::Ask => {
                let rows = vec![
                    (tr("&Copy...").to_owned(), String::new()),
                    (tr("&Move...").to_owned(), String::new()),
                    (tr("Create &link...").to_owned(), String::new()),
                    (tr("Create &symlink...").to_owned(), String::new()),
                    ("-".to_owned(), String::new()),
                    (tr("Cancel").to_owned(), String::new()),
                ];
                let at = window.mouse_position();
                self.open_menu_with(
                    tr("Drop"),
                    rows,
                    0,
                    Some(crate::dialog::MenuAt::below(at)),
                    true,
                    Box::new(move |this, index, window, cx| match index {
                        0 => run(this, Transfer::Copy, window, cx),
                        1 => run(this, Transfer::Move, window, cx),
                        2 => link(this, LinkKind::Hard, window, cx),
                        3 => link(this, LinkKind::Symbolic, window, cx),
                        _ => {}
                    }),
                    window,
                    cx,
                );
            }
            Effect::Link => link(self, LinkKind::Symbolic, window, cx),
            Effect::Nothing => {}
        }
    }

    pub(crate) fn render_operations(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if self.operations.rows.is_empty() {
            return None;
        }
        let theme = cx.theme().clone();
        let show_all = self.operations.show_queue;
        let rows = self
            .operations
            .rows
            .iter()
            .filter(|row| show_all || row.started)
            .map(|row| {
                let id = row.id;
                let (fraction, detail) = match &row.progress {
                    Some(p) if !p.step.is_empty() => (
                        p.done_files as f32 / p.total_files.max(1) as f32,
                        p.step.clone(),
                    ),
                    Some(p) if p.total_bytes > 0 => (
                        p.done_bytes as f32 / p.total_bytes as f32,
                        format!(
                            "{} / {}  {}",
                            format::size(p.done_bytes),
                            format::size(p.total_bytes),
                            p.current_from
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default()
                        ),
                    ),
                    Some(p) if p.total_files > 0 => (
                        p.done_files as f32 / p.total_files as f32,
                        format!("{} / {} files", p.done_files, p.total_files),
                    ),
                    _ => (0.0, String::new()),
                };
                let state = match (row.started, row.state) {
                    (false, _) => match row.queue {
                        QueueId::Free => tr("waiting").to_owned(),
                        QueueId::Numbered(n) => format!("queued in {n}"),
                    },
                    (true, Some(OperationState::Paused)) => tr("paused").to_owned(),
                    (true, Some(OperationState::WaitingForFeedback)) => tr("asking").to_owned(),
                    (true, _) => format!("{:.0}%", fraction * 100.0),
                };
                let paused = row.state == Some(OperationState::Paused);
                let can_pause = row.progress.as_ref().is_none_or(|p| p.step.is_empty());
                let small = |label: &'static str| {
                    div()
                        .id((label, id as usize))
                        .px_2()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.secondary)
                        .hover(|b| b.bg(theme.secondary_hover))
                        .cursor_pointer()
                        .child(label)
                };
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .child(
                        div()
                            .w(px(320.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(row.name.clone()),
                    )
                    .child(
                        // The track needs its own frame: the strip's
                        // background matches `secondary`.
                        div()
                            .flex_none()
                            .w(px(160.0))
                            .h(px(10.0))
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .rounded_sm()
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui::relative(fraction.clamp(0.0, 1.0)))
                                    .bg(theme.progress_bar),
                            ),
                    )
                    .child(div().w(px(80.0)).child(state))
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(theme.muted_foreground)
                            .child(detail),
                    )
                    // Another program cannot be paused.
                    .children(can_pause.then(|| {
                        small(if paused { tr("Resume") } else { tr("Pause") }).on_click(
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if let Some(control) = this.operations.manager.control(id) {
                                    if control.is_paused() {
                                        control.resume();
                                    } else {
                                        control.pause();
                                    }
                                }
                                cx.notify();
                            }),
                        )
                    }))
                    .child(small(tr("Cancel")).on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.cancel_operation(id, window, cx);
                        },
                    )))
            })
            .collect::<Vec<_>>();
        let waiting = self
            .operations
            .rows
            .iter()
            .filter(|row| !row.started)
            .count();
        Some(
            div()
                .flex()
                .flex_col()
                .py_1()
                .border_t_1()
                .border_color(theme.border)
                .bg(theme.secondary)
                .children(rows)
                .when(waiting > 0 && !show_all, |strip| {
                    strip.child(
                        div()
                            .px_2()
                            .text_color(theme.muted_foreground)
                            .child(format!("{waiting} more waiting (Alt+V shows the queue)")),
                    )
                })
                .into_any_element(),
        )
    }
}

/// Keeps the question queue type in one place.
pub(crate) type Questions = VecDeque<(OperationId, String, PendingQuestion)>;
/// Where an entry of a panel is, and its file name. A flat view names
/// entries by relative path: the file stays in its own directory.
pub(crate) fn own_folder(location: &Location, entry: &OsStr) -> (Location, OsString) {
    let rel = std::path::Path::new(entry);
    match (rel.parent(), rel.file_name()) {
        (Some(parent), Some(file)) if !parent.as_os_str().is_empty() => {
            (location.child(parent.as_os_str()), file.to_owned())
        }
        _ => (location.clone(), entry.to_owned()),
    }
}
