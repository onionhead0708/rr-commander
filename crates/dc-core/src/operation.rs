// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Operations on worker threads (upstream `TFileSourceOperation`,
//! `ufilesourceoperation.pas`, and `uoperationthread.pas`).
//!
//! An [`Operation`] runs on its own thread with an [`OpContext`]: it reports
//! progress, checks for pause/cancel between steps, and asks questions. The
//! controller keeps an [`OperationHandle`] with the [`Control`] and the
//! event channel.

use std::{
    fmt::Display,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};

use crate::{
    ask::{Answer, Asker, Question},
    control::{Aborted, Control},
    journal::{self, Action, Area, Journal, Record, What},
};

/// Where an operation stands (upstream `TFileSourceOperationState`, reduced
/// to the states a thread-per-operation runner has).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationState {
    /// Working.
    Running,
    /// Paused by [`Control::pause`].
    Paused,
    /// Blocked on a question.
    WaitingForFeedback,
}

/// Counters of a copy-like operation (upstream
/// `TFileSourceCopyOperationStatistics`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// The item being processed.
    pub current_from: PathBuf,
    /// Where it goes, if anywhere.
    pub current_to: PathBuf,
    /// Size of the current file.
    pub current_total_bytes: u64,
    /// Bytes of the current file done.
    pub current_done_bytes: u64,
    /// Files in the whole operation.
    pub total_files: u64,
    /// Files done (processed, skipped or failed).
    pub done_files: u64,
    /// Bytes in the whole operation.
    pub total_bytes: u64,
    /// Bytes done.
    pub done_bytes: u64,
    /// What is going on, in place of files: `done_files` of `total_files`
    /// are then parts of this.
    pub step: String,
}

/// How an operation ended without being cancelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpOutcome {
    /// Whether every item was processed: `false` if some were skipped or
    /// failed (upstream: the source selection is kept then).
    pub complete: bool,
}

/// Why an operation stopped.
#[derive(Debug, thiserror::Error)]
pub enum OpError {
    /// Cancelled by the user or through a question's Cancel/Abort.
    #[error("cancelled")]
    Aborted,
    /// Could not continue at all.
    #[error("{path}: {source}")]
    Io {
        /// The path the error is about.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// The operation was set up wrong.
    #[error("{0}")]
    Invalid(String),
}

impl From<Aborted> for OpError {
    fn from(_: Aborted) -> Self {
        Self::Aborted
    }
}

/// What a running operation reports to its controller.
#[derive(Debug)]
pub enum OperationEvent {
    /// The state changed.
    State(OperationState),
    /// New counters (at most every [`PROGRESS_INTERVAL`], plus the last).
    Progress(Progress),
    /// The operation ended; the last event.
    Finished(Result<OpOutcome, OpError>),
}

/// Minimum time between two progress events.
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);

/// Receives the events of one operation (called on its worker thread).
pub type EventSink = Box<dyn Fn(OperationEvent) + Send>;

/// What an operation gets to talk to the outside.
pub struct OpContext {
    control: Control,
    asker: Box<dyn Asker>,
    events: Option<EventSink>,
    last_progress: Option<Instant>,
    journal: Option<Journal>,
    area: Option<Area>,
    quiet: bool,
}

impl OpContext {
    /// A context; `events` may be `None` (tests, copies the user does not
    /// ask for): then nothing goes into the log either.
    pub fn new(control: Control, asker: Box<dyn Asker>, events: Option<EventSink>) -> Self {
        Self {
            control,
            asker,
            journal: events.as_ref().and_then(|_| journal::journal()),
            events,
            last_progress: None,
            area: None,
            quiet: false,
        }
    }

    fn send(&self, event: OperationEvent) {
        if let Some(events) = &self.events {
            events(event);
        }
    }

    /// The control of this operation.
    pub fn control(&self) -> &Control {
        &self.control
    }

    /// Call between steps: blocks while paused, `Err` once cancelled.
    pub fn check(&self) -> Result<(), OpError> {
        let mut paused = false;
        let result = self.control.check_with(|| {
            paused = true;
            self.send(OperationEvent::State(OperationState::Paused));
        });
        if paused && result.is_ok() {
            self.send(OperationEvent::State(OperationState::Running));
        }
        Ok(result?)
    }

    /// Asks the question and waits. An answer that is not among the offered
    /// choices counts as `on_close`. Cancelling while waiting does not
    /// interrupt the question; [`OpContext::check`] afterwards does.
    pub fn ask(&mut self, question: Question) -> Answer {
        self.send(OperationEvent::State(OperationState::WaitingForFeedback));
        let on_close = question.on_close;
        let choices = question.choices.clone();
        let answer = self.asker.ask(question);
        self.send(OperationEvent::State(OperationState::Running));
        if choices.contains(&answer.choice) {
            answer
        } else {
            on_close.into()
        }
    }

    /// Takes the log records of this operation in place of the program's.
    pub fn with_journal(mut self, journal: Journal) -> Self {
        self.journal = Some(journal);
        self
    }

    /// What the operation is about, if not what its single steps are: a file
    /// deleted in an archive belongs to [`Area::Archives`].
    pub fn set_area(&mut self, area: Area) {
        self.area = Some(area);
    }

    /// While quiet, what works is not logged: steps through a temporary
    /// directory. Returns what it was before.
    pub fn set_quiet(&mut self, quiet: bool) -> bool {
        std::mem::replace(&mut self.quiet, quiet)
    }

    fn log(&self, area: Area, what: What) {
        if let Some(journal) = &self.journal {
            journal(Record {
                time: SystemTime::now(),
                area: self.area.unwrap_or(area),
                what,
            });
        }
    }

    /// Logs that something was done with `path`.
    pub fn done(&self, action: Action, path: &Path, to: Option<&Path>) {
        if self.journal.is_some() && !self.quiet {
            let what = What::Done {
                action,
                path: path.to_owned(),
                to: to.map(Path::to_owned),
            };
            self.log(action.area(), what);
        }
    }

    /// Logs that `action` (a verb) did not work, whatever the user says to
    /// the question about it.
    pub fn failed(&self, action: &'static str, path: &Path, error: &dyn Display) {
        if self.journal.is_some() {
            let area = match action {
                "delete" => Area::Delete,
                "create directory" => Area::Folders,
                _ => Area::Files,
            };
            let what = What::Failed {
                action,
                path: path.to_owned(),
                error: error.to_string(),
            };
            self.log(area, what);
        }
    }

    /// Logs how the operation `name` ended, if it did not get through.
    pub fn ended(&self, name: &str, result: &Result<OpOutcome, OpError>) {
        match result {
            Ok(_) => {}
            Err(OpError::Aborted) => {
                self.log(Area::Files, What::Info(format!("{name}: cancelled")));
            }
            Err(err) => self.log(Area::Files, What::Error(format!("{name}: {err}"))),
        }
    }

    /// Reports progress, throttled to [`PROGRESS_INTERVAL`].
    pub fn progress(&mut self, progress: &Progress) {
        let now = Instant::now();
        if self
            .last_progress
            .is_some_and(|last| now.duration_since(last) < PROGRESS_INTERVAL)
        {
            return;
        }
        self.progress_now(progress);
    }

    /// Reports progress now (e.g. the final counters).
    pub fn progress_now(&mut self, progress: &Progress) {
        self.last_progress = Some(Instant::now());
        self.send(OperationEvent::Progress(progress.clone()));
    }
}

/// A unit of work: copy, move, delete…
pub trait Operation: Send {
    /// Runs to the end on the calling (worker) thread.
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError>;
}

/// The controller's side of a running operation.
pub struct OperationHandle {
    /// Pause, resume, cancel.
    pub control: Control,
    /// State, progress and the final result.
    pub events: Receiver<OperationEvent>,
    thread: Option<JoinHandle<()>>,
}

impl OperationHandle {
    /// Waits for the thread and returns the result, consuming the remaining
    /// events (for tests and command-line use).
    pub fn wait(mut self) -> Result<OpOutcome, OpError> {
        let mut result = None;
        for event in self.events.iter() {
            if let OperationEvent::Finished(r) = event {
                result = Some(r);
            }
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        result.unwrap_or_else(|| Err(OpError::Invalid("operation thread panicked".into())))
    }
}

/// Runs `operation` on a new thread named `name`.
pub fn spawn_operation(
    name: &str,
    mut operation: Box<dyn Operation>,
    asker: Box<dyn Asker>,
) -> std::io::Result<OperationHandle> {
    let control = Control::new();
    let (sender, events) = mpsc::channel();
    let thread = thread::Builder::new().name(name.into()).spawn({
        let control = control.clone();
        move || {
            let _ = sender.send(OperationEvent::State(OperationState::Running));
            let sink = sender.clone();
            let mut ctx = OpContext::new(
                control,
                asker,
                Some(Box::new(move |event| {
                    let _ = sink.send(event);
                })),
            );
            let result = operation.run(&mut ctx);
            let _ = sender.send(OperationEvent::Finished(result));
        }
    })?;
    Ok(OperationHandle {
        control,
        events,
        thread: Some(thread),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ask::Choice;

    struct Asks;
    impl Operation for Asks {
        fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
            let answer = ctx.ask(Question::same_file("/x".into()));
            ctx.check()?;
            Ok(OpOutcome {
                complete: answer.choice == Choice::Skip,
            })
        }
    }

    #[test]
    fn answers_outside_the_choices_count_as_on_close() {
        let handle = spawn_operation(
            "test-op",
            Box::new(Asks),
            Box::new(|_: &Question| Answer::from(Choice::OverwriteAll)),
        )
        .unwrap();
        assert!(handle.wait().unwrap().complete);
    }

    #[test]
    fn the_log_hears_of_it() {
        let records = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = records.clone();
        let mut ctx = OpContext::new(
            Control::new(),
            Box::new(|_: &Question| Answer::from(Choice::Skip)),
            None,
        )
        .with_journal(std::sync::Arc::new(move |r: Record| {
            sink.lock().unwrap().push((r.area, r.what));
        }));
        let path = Path::new("/a");
        ctx.done(Action::Delete, path, None);
        ctx.failed("create directory", path, &"no");
        ctx.set_area(Area::Archives);
        ctx.done(Action::Delete, path, None);
        assert!(!ctx.set_quiet(true));
        ctx.done(Action::Delete, path, None);
        ctx.failed("delete", path, &"no");
        ctx.ended("Copy", &Err(OpError::Aborted));
        ctx.ended("Copy", &Ok(OpOutcome { complete: false }));
        let areas: Vec<Area> = records.lock().unwrap().iter().map(|r| r.0).collect();
        use Area::*;
        assert_eq!(areas, [Delete, Folders, Archives, Archives, Archives]);
        assert_eq!(
            records.lock().unwrap()[4].1,
            What::Info("Copy: cancelled".into())
        );
    }

    #[test]
    fn cancel_during_a_question_aborts_after_it() {
        let control_slot = std::sync::Arc::new(std::sync::Mutex::new(None::<Control>));
        let slot = control_slot.clone();
        let handle = spawn_operation(
            "test-op",
            Box::new(Asks),
            Box::new(move |_: &Question| {
                // The controller cancels while the dialog is open.
                while slot.lock().unwrap().is_none() {
                    std::thread::yield_now();
                }
                slot.lock().unwrap().as_ref().unwrap().cancel();
                Answer::from(Choice::Skip)
            }),
        )
        .unwrap();
        *control_slot.lock().unwrap() = Some(handle.control.clone());
        assert!(matches!(handle.wait(), Err(OpError::Aborted)));
    }
}
