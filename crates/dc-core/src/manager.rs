// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Operation queues (upstream `TOperationsManager`,
//! `doublecmd/src/uoperationsmanager.pas`).
//!
//! Operations added to the free queue start at once and run side by side.
//! A numbered queue runs its operations one after another: the head runs,
//! and when it ends the next one starts, unless the queue is paused. Pausing
//! a numbered queue pauses its running head and holds the rest; pausing the
//! free queue pauses all its operations.
//!
//! Operations can be moved within a queue and between queues
//! (`TOperationsManagerItem.Move`, `SetQueue`, `MoveToNewQueue`). A numbered
//! queue always runs its head: when the head changes, the old head is paused
//! (it keeps its thread) and the new one starts or resumes. A started
//! operation moved behind the head is paused until it is the head again.
//!
//! The manager is shared (`Clone`) and thread-safe; all events of all
//! operations arrive on one channel, tagged with the operation id.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        Arc, Mutex, MutexGuard,
        mpsc::{self, Receiver, Sender},
    },
    thread,
};

use crate::{
    ask::Asker,
    control::Control,
    operation::{OpContext, OpError, Operation, OperationEvent, OperationState},
};

/// Identifies an operation for its whole life.
pub type OperationId = u64;

/// Which queue an operation goes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum QueueId {
    /// Starts at once, runs in parallel (upstream `FreeOperationsQueueId`).
    Free,
    /// Runs after the earlier operations of the same queue
    /// (upstream queue 1, 2, …).
    Numbered(u32),
}

/// What the manager reports.
#[derive(Debug)]
pub enum ManagerEvent {
    /// An operation was added (it may wait in its queue).
    Added {
        /// The operation.
        id: OperationId,
        /// Its queue.
        queue: QueueId,
    },
    /// An operation's thread started.
    Started(OperationId),
    /// An event of a running operation; `Finished` comes before `Removed`.
    Operation(OperationId, OperationEvent),
    /// The operation is gone from its queue.
    Removed(OperationId),
    /// The operation was moved; it is now at `index` of `queue`.
    Moved {
        /// The operation.
        id: OperationId,
        /// Its queue now.
        queue: QueueId,
        /// Its place in that queue, head = 0.
        index: usize,
    },
}

/// Where [`OperationManager::move_to`] puts an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Head of its own queue (`MoveToTop`).
    Top,
    /// End of its own queue (`MoveToBottom`).
    Bottom,
    /// Just before another operation, in that operation's queue.
    Before(OperationId),
    /// Just after another operation, in that operation's queue.
    After(OperationId),
    /// End of the given queue (`MoveToQueue`).
    EndOf(QueueId),
}

/// One row of [`OperationManager::snapshot`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemInfo {
    /// The operation.
    pub id: OperationId,
    /// Its name, as given to [`OperationManager::add`].
    pub name: String,
    /// Whether its thread has started.
    pub started: bool,
}

/// One queue of [`OperationManager::snapshot`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueInfo {
    /// The queue.
    pub id: QueueId,
    /// Whether it is paused.
    pub paused: bool,
    /// Its operations, head first.
    pub items: Vec<ItemInfo>,
}

struct Pending {
    operation: Box<dyn Operation>,
    asker: Box<dyn Asker>,
}

struct Item {
    id: OperationId,
    name: String,
    control: Control,
    /// `Some` until the thread starts.
    pending: Option<Pending>,
}

#[derive(Default)]
struct Queue {
    items: VecDeque<Item>,
    paused: bool,
}

#[derive(Default)]
struct Inner {
    next_id: OperationId,
    queues: BTreeMap<QueueId, Queue>,
}

/// Runs operations in queues. Cheap to clone; clones share the queues.
#[derive(Clone)]
pub struct OperationManager {
    inner: Arc<Mutex<Inner>>,
    events: Sender<ManagerEvent>,
}

impl OperationManager {
    /// A manager and the receiver of all its events.
    pub fn new() -> (Self, Receiver<ManagerEvent>) {
        let (events, receiver) = mpsc::channel();
        (
            Self {
                inner: Arc::default(),
                events,
            },
            receiver,
        )
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn send(&self, event: ManagerEvent) {
        let _ = self.events.send(event);
    }

    /// Adds an operation to `queue`. It starts at once in the free queue, or
    /// in a numbered queue that is empty and not paused.
    pub fn add(
        &self,
        name: impl Into<String>,
        operation: Box<dyn Operation>,
        asker: Box<dyn Asker>,
        queue: QueueId,
    ) -> OperationId {
        let mut inner = self.lock();
        inner.next_id += 1;
        let id = inner.next_id;
        let control = Control::new();
        let entry = inner.queues.entry(queue).or_default();
        entry.items.push_back(Item {
            id,
            name: name.into(),
            control,
            pending: Some(Pending { operation, asker }),
        });
        self.send(ManagerEvent::Added { id, queue });
        let start = match queue {
            QueueId::Free => true,
            QueueId::Numbered(_) => entry.items.len() == 1 && !entry.paused,
        };
        if start {
            self.start(&mut inner, queue, id);
        }
        id
    }

    /// Starts the waiting operation `id` of `queue` on its own thread.
    fn start(&self, inner: &mut Inner, queue: QueueId, id: OperationId) {
        let Some(item) = inner
            .queues
            .get_mut(&queue)
            .and_then(|q| q.items.iter_mut().find(|item| item.id == id))
        else {
            return;
        };
        let Some(Pending {
            mut operation,
            asker,
        }) = item.pending.take()
        else {
            return;
        };
        let control = item.control.clone();
        let name = item.name.clone();
        let manager = self.clone();
        // Before the thread exists, so it comes before the operation's events.
        self.send(ManagerEvent::Started(id));
        let spawned = thread::Builder::new()
            .name(format!("op-{id}"))
            .spawn(move || {
                let sink = manager.events.clone();
                let mut ctx = OpContext::new(
                    control,
                    asker,
                    Some(Box::new(move |event| {
                        let _ = sink.send(ManagerEvent::Operation(id, event));
                    })),
                );
                manager.send(ManagerEvent::Operation(
                    id,
                    OperationEvent::State(OperationState::Running),
                ));
                let result = operation.run(&mut ctx);
                ctx.ended(&name, &result);
                manager.send(ManagerEvent::Operation(
                    id,
                    OperationEvent::Finished(result),
                ));
                manager.finished(id);
            });
        match spawned {
            Ok(_) => {}
            Err(err) => {
                // Report it as a finished operation and move on.
                self.send(ManagerEvent::Operation(
                    id,
                    OperationEvent::Finished(Err(OpError::Invalid(format!(
                        "cannot start a thread: {err}"
                    )))),
                ));
                self.remove(inner, id);
            }
        }
    }

    /// Called on the operation's thread when it has ended. The operation
    /// may have been moved since it started, so it is looked up by id.
    fn finished(&self, id: OperationId) {
        let mut inner = self.lock();
        self.remove(&mut inner, id);
    }

    /// Where `id` is: its queue and index.
    fn locate(inner: &Inner, id: OperationId) -> Option<(QueueId, usize)> {
        inner.queues.iter().find_map(|(queue, q)| {
            q.items
                .iter()
                .position(|item| item.id == id)
                .map(|index| (*queue, index))
        })
    }

    fn head(inner: &Inner, queue: QueueId) -> Option<OperationId> {
        inner
            .queues
            .get(&queue)
            .and_then(|q| q.items.front())
            .map(|item| item.id)
    }

    fn item_mut(inner: &mut Inner, id: OperationId) -> Option<&mut Item> {
        inner
            .queues
            .values_mut()
            .flat_map(|q| q.items.iter_mut())
            .find(|item| item.id == id)
    }

    /// Takes `id` out of its queue; an empty queue goes away.
    fn take(inner: &mut Inner, id: OperationId) -> Option<(QueueId, usize, Item)> {
        let (queue, index) = Self::locate(inner, id)?;
        let q = inner.queues.get_mut(&queue)?;
        let item = q.items.remove(index)?;
        if q.items.is_empty() {
            inner.queues.remove(&queue);
        }
        Some((queue, index, item))
    }

    /// Lets `id` run: starts it if it waits, resumes it otherwise
    /// (`TOperationsManagerItem.Start`).
    fn run(&self, inner: &mut Inner, queue: QueueId, id: OperationId) {
        match Self::item_mut(inner, id) {
            Some(item) if item.pending.is_some() => self.start(inner, queue, id),
            Some(item) => item.control.resume(),
            None => {}
        }
    }

    /// Pauses `id` if its thread has started; a waiting one just waits.
    fn hold(inner: &mut Inner, id: OperationId) {
        if let Some(item) = Self::item_mut(inner, id)
            && item.pending.is_none()
        {
            item.control.pause();
        }
    }

    /// A numbered queue whose head is now `old_head`'s successor: pause the
    /// old head if it is still queued, run the new one unless paused.
    fn head_changed(&self, inner: &mut Inner, queue: QueueId, old_head: Option<OperationId>) {
        let QueueId::Numbered(_) = queue else {
            return;
        };
        let new_head = Self::head(inner, queue);
        if new_head == old_head {
            return;
        }
        if let Some(old) = old_head {
            Self::hold(inner, old);
        }
        let paused = inner.queues.get(&queue).is_some_and(|q| q.paused);
        if let Some(new) = new_head
            && !paused
        {
            self.run(inner, queue, new);
        }
    }

    /// Removes `id` from its queue; starts the next one of a numbered queue
    /// (`TOperationsManagerQueue.Remove`).
    fn remove(&self, inner: &mut Inner, id: OperationId) {
        let Some((queue, index, _)) = Self::take(inner, id) else {
            return;
        };
        self.send(ManagerEvent::Removed(id));
        if index == 0 {
            self.head_changed(inner, queue, None);
        }
    }

    /// Moves an operation (`TOperationsManagerItem.Move`, `MoveToTop`,
    /// `MoveToBottom`, `SetQueue`). Returns `false` if `id` or the target
    /// operation is not queued, or if `id` is its own target.
    pub fn move_to(&self, id: OperationId, place: Place) -> bool {
        let mut inner = self.lock();
        let Some((from, _)) = Self::locate(&inner, id) else {
            return false;
        };
        let to = match place {
            Place::Top | Place::Bottom => from,
            Place::EndOf(queue) => queue,
            Place::Before(target) | Place::After(target) => {
                if target == id {
                    return false;
                }
                match Self::locate(&inner, target) {
                    Some((queue, _)) => queue,
                    None => return false,
                }
            }
        };
        let old_from_head = Self::head(&inner, from);
        let old_to_head = Self::head(&inner, to);
        let Some((_, _, item)) = Self::take(&mut inner, id) else {
            return false;
        };
        let q = inner.queues.entry(to).or_default();
        let index = match place {
            Place::Top => 0,
            Place::Bottom | Place::EndOf(_) => q.items.len(),
            Place::Before(target) | Place::After(target) => {
                let at = q
                    .items
                    .iter()
                    .position(|item| item.id == target)
                    .unwrap_or(q.items.len());
                if matches!(place, Place::After(_)) {
                    at + 1
                } else {
                    at
                }
            }
        };
        q.items.insert(index, item);
        let to_paused = q.paused;
        self.send(ManagerEvent::Moved {
            id,
            queue: to,
            index,
        });
        if from != to {
            self.head_changed(&mut inner, from, old_from_head);
        }
        match to {
            QueueId::Free if from != to => self.run(&mut inner, to, id),
            QueueId::Free => {}
            QueueId::Numbered(_) => {
                self.head_changed(&mut inner, to, old_to_head);
                if index != 0 || to_paused {
                    Self::hold(&mut inner, id);
                }
            }
        }
        true
    }

    /// Moves an operation to the end of a new numbered queue, the lowest
    /// number not in use (`MoveToNewQueue`). `None` if `id` is not queued.
    pub fn move_to_new_queue(&self, id: OperationId) -> Option<QueueId> {
        let queue = {
            let inner = self.lock();
            Self::locate(&inner, id)?;
            (1..)
                .map(QueueId::Numbered)
                .find(|q| !inner.queues.contains_key(q))?
        };
        self.move_to(id, Place::EndOf(queue)).then_some(queue)
    }

    /// Cancels one operation. A waiting operation is removed at once; it
    /// reports `Finished(Err(Aborted))` without having started.
    pub fn cancel(&self, id: OperationId) {
        let mut inner = self.lock();
        let Some(waiting) = Self::item_mut(&mut inner, id).map(|item| item.pending.is_some())
        else {
            return;
        };
        if waiting {
            self.send(ManagerEvent::Operation(
                id,
                OperationEvent::Finished(Err(OpError::Aborted)),
            ));
            self.remove(&mut inner, id);
        } else if let Some(control) = Self::find_control(&inner, id) {
            control.cancel();
        }
    }

    fn find_control(inner: &Inner, id: OperationId) -> Option<Control> {
        inner
            .queues
            .values()
            .flat_map(|q| q.items.iter())
            .find(|item| item.id == id)
            .map(|item| item.control.clone())
    }

    /// The control of one operation (pause/resume a single running one).
    pub fn control(&self, id: OperationId) -> Option<Control> {
        Self::find_control(&self.lock(), id)
    }

    /// `TOperationsManagerQueue.Pause`.
    pub fn pause_queue(&self, queue: QueueId) {
        let mut inner = self.lock();
        let Some(q) = inner.queues.get_mut(&queue) else {
            return;
        };
        match queue {
            QueueId::Free => q.items.iter().for_each(|item| item.control.pause()),
            QueueId::Numbered(_) => {
                q.paused = true;
                if let Some(head) = q.items.front() {
                    head.control.pause();
                }
            }
        }
    }

    /// `TOperationsManagerQueue.UnPause`: resume the running head, or start
    /// the waiting one.
    pub fn resume_queue(&self, queue: QueueId) {
        let mut inner = self.lock();
        let Some(q) = inner.queues.get_mut(&queue) else {
            return;
        };
        q.paused = false;
        let mut start = None;
        match queue {
            QueueId::Free => q.items.iter().for_each(|item| item.control.resume()),
            QueueId::Numbered(_) => {
                if let Some(head) = q.items.front() {
                    if head.pending.is_some() {
                        start = Some(head.id);
                    } else {
                        head.control.resume();
                    }
                }
            }
        }
        if let Some(id) = start {
            self.start(&mut inner, queue, id);
        }
    }

    /// Cancels everything (`StopAll`): waiting operations are removed,
    /// running ones are cancelled.
    pub fn cancel_all(&self) {
        let ids: Vec<_> = self
            .lock()
            .queues
            .values()
            .flat_map(|q| q.items.iter().map(|item| item.id))
            .collect();
        // Waiting ones first, so the cancelled heads do not start them.
        for id in ids.iter().rev() {
            self.cancel(*id);
        }
    }

    /// The queues and their operations.
    pub fn snapshot(&self) -> Vec<QueueInfo> {
        self.lock()
            .queues
            .iter()
            .map(|(id, q)| QueueInfo {
                id: *id,
                paused: q.paused,
                items: q
                    .items
                    .iter()
                    .map(|item| ItemInfo {
                        id: item.id,
                        name: item.name.clone(),
                        started: item.pending.is_none(),
                    })
                    .collect(),
            })
            .collect()
    }

    /// Whether no operation is left.
    pub fn is_idle(&self) -> bool {
        self.lock().queues.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ask::{Answer, Choice, Question},
        operation::OpOutcome,
    };
    use std::{
        sync::mpsc::RecvTimeoutError,
        time::{Duration, Instant},
    };

    /// Runs until released through its channel, checking pause/cancel.
    struct Gate {
        release: Receiver<()>,
    }

    impl Operation for Gate {
        fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
            loop {
                ctx.check()?;
                match self.release.recv_timeout(Duration::from_millis(5)) {
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                        return Ok(OpOutcome { complete: true });
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                }
            }
        }
    }

    fn gate() -> (Box<dyn Operation>, Sender<()>) {
        let (tx, release) = mpsc::channel();
        (Box::new(Gate { release }), tx)
    }

    fn no_asker() -> Box<dyn Asker> {
        Box::new(|q: &Question| -> Answer {
            panic!("unexpected question: {q:?}");
        })
    }

    /// Waits for an event matching `f`, collecting what came before.
    fn wait_for(
        events: &Receiver<ManagerEvent>,
        mut f: impl FnMut(&ManagerEvent) -> bool,
    ) -> ManagerEvent {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let event = events.recv_timeout(left).expect("event did not come");
            if f(&event) {
                return event;
            }
        }
    }

    fn started(info: &[QueueInfo], queue: QueueId) -> Vec<bool> {
        info.iter()
            .find(|q| q.id == queue)
            .map(|q| q.items.iter().map(|i| i.started).collect())
            .unwrap_or_default()
    }

    #[test]
    fn numbered_queue_runs_one_after_another() {
        let (manager, events) = OperationManager::new();
        let q = QueueId::Numbered(1);
        let (first, release_first) = gate();
        let (second, release_second) = gate();
        let a = manager.add("a", first, no_asker(), q);
        let b = manager.add("b", second, no_asker(), q);
        assert_eq!(started(&manager.snapshot(), q), vec![true, false]);
        release_first.send(()).unwrap();
        wait_for(
            &events,
            |e| matches!(e, ManagerEvent::Removed(id) if *id == a),
        );
        wait_for(
            &events,
            |e| matches!(e, ManagerEvent::Started(id) if *id == b),
        );
        release_second.send(()).unwrap();
        wait_for(
            &events,
            |e| matches!(e, ManagerEvent::Removed(id) if *id == b),
        );
        assert!(manager.is_idle());
    }

    #[test]
    fn free_queue_runs_in_parallel() {
        let (manager, _events) = OperationManager::new();
        let (first, _r1) = gate();
        let (second, _r2) = gate();
        manager.add("a", first, no_asker(), QueueId::Free);
        manager.add("b", second, no_asker(), QueueId::Free);
        assert_eq!(
            started(&manager.snapshot(), QueueId::Free),
            vec![true, true]
        );
        manager.cancel_all();
    }

    #[test]
    fn paused_queue_holds_the_next_operation() {
        let (manager, events) = OperationManager::new();
        let q = QueueId::Numbered(2);
        let (first, release_first) = gate();
        let (second, _release_second) = gate();
        let a = manager.add("a", first, no_asker(), q);
        let b = manager.add("b", second, no_asker(), q);
        manager.pause_queue(q);
        wait_for(
            &events,
            |e| matches!(e, ManagerEvent::Operation(id, OperationEvent::State(OperationState::Paused)) if *id == a),
        );
        // Let a finish on its own while the queue stays paused: b must wait.
        release_first.send(()).unwrap();
        manager.control(a).unwrap().resume();
        wait_for(
            &events,
            |e| matches!(e, ManagerEvent::Removed(id) if *id == a),
        );
        assert_eq!(started(&manager.snapshot(), q), vec![false]);
        manager.resume_queue(q);
        wait_for(
            &events,
            |e| matches!(e, ManagerEvent::Started(id) if *id == b),
        );
        manager.cancel(b);
        wait_for(
            &events,
            |e| matches!(e, ManagerEvent::Operation(id, OperationEvent::Finished(Err(OpError::Aborted))) if *id == b),
        );
    }

    #[test]
    fn cancelling_a_waiting_operation_removes_it_without_starting() {
        let (manager, events) = OperationManager::new();
        let q = QueueId::Numbered(3);
        let (first, release_first) = gate();
        let (second, _r) = gate();
        let a = manager.add("a", first, no_asker(), q);
        let b = manager.add("b", second, no_asker(), q);
        manager.cancel(b);
        wait_for(
            &events,
            |e| matches!(e, ManagerEvent::Removed(id) if *id == b),
        );
        release_first.send(()).unwrap();
        wait_for(
            &events,
            |e| matches!(e, ManagerEvent::Removed(id) if *id == a),
        );
        assert!(manager.is_idle());
    }

    #[test]
    fn questions_reach_the_asker_of_their_operation() {
        struct AskOnce;
        impl Operation for AskOnce {
            fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
                let answer = ctx.ask(Question::same_file("/x".into()));
                Ok(OpOutcome {
                    complete: answer.choice == Choice::Skip,
                })
            }
        }
        let (manager, events) = OperationManager::new();
        let id = manager.add(
            "ask",
            Box::new(AskOnce),
            Box::new(|_: &Question| Answer::from(Choice::Skip)),
            QueueId::Free,
        );
        match wait_for(
            &events,
            |e| matches!(e, ManagerEvent::Operation(i, OperationEvent::Finished(_)) if *i == id),
        ) {
            ManagerEvent::Operation(_, OperationEvent::Finished(Ok(outcome))) => {
                assert!(outcome.complete);
            }
            other => panic!("{other:?}"),
        }
    }

    fn state_of(
        events: &Receiver<ManagerEvent>,
        op: OperationId,
        state: OperationState,
    ) -> ManagerEvent {
        wait_for(
            events,
            |e| matches!(e, ManagerEvent::Operation(id, OperationEvent::State(s)) if *id == op && *s == state),
        )
    }

    fn order(info: &[QueueInfo], queue: QueueId) -> Vec<OperationId> {
        info.iter()
            .find(|q| q.id == queue)
            .map(|q| q.items.iter().map(|i| i.id).collect())
            .unwrap_or_default()
    }

    #[test]
    fn moving_a_waiting_operation_to_the_top_pauses_the_head() {
        let (manager, events) = OperationManager::new();
        let q = QueueId::Numbered(1);
        let (first, release_first) = gate();
        let (second, release_second) = gate();
        let a = manager.add("a", first, no_asker(), q);
        let b = manager.add("b", second, no_asker(), q);
        state_of(&events, a, OperationState::Running);
        assert!(manager.move_to(b, Place::Top));
        assert_eq!(order(&manager.snapshot(), q), vec![b, a]);
        // Started is sent by move_to itself, a's Paused later by a's thread.
        wait_for(
            &events,
            |e| matches!(e, ManagerEvent::Started(id) if *id == b),
        );
        state_of(&events, a, OperationState::Paused);
        // b ends: a is the head again and resumes.
        release_second.send(()).unwrap();
        wait_for(
            &events,
            |e| matches!(e, ManagerEvent::Removed(id) if *id == b),
        );
        state_of(&events, a, OperationState::Running);
        release_first.send(()).unwrap();
        wait_for(
            &events,
            |e| matches!(e, ManagerEvent::Removed(id) if *id == a),
        );
        assert!(manager.is_idle());
    }

    #[test]
    fn moving_to_a_new_queue_starts_at_once() {
        let (manager, events) = OperationManager::new();
        let q = QueueId::Numbered(1);
        let (first, _r1) = gate();
        let (second, _r2) = gate();
        manager.add("a", first, no_asker(), q);
        let b = manager.add("b", second, no_asker(), q);
        assert_eq!(manager.move_to_new_queue(b), Some(QueueId::Numbered(2)));
        wait_for(
            &events,
            |e| matches!(e, ManagerEvent::Started(id) if *id == b),
        );
        assert_eq!(
            started(&manager.snapshot(), QueueId::Numbered(2)),
            vec![true]
        );
        manager.cancel_all();
    }

    #[test]
    fn a_running_operation_moved_behind_a_head_is_paused() {
        let (manager, events) = OperationManager::new();
        let q = QueueId::Numbered(4);
        let (head, _r1) = gate();
        let (free, release_free) = gate();
        let a = manager.add("a", head, no_asker(), q);
        let b = manager.add("b", free, no_asker(), QueueId::Free);
        state_of(&events, b, OperationState::Running);
        assert!(manager.move_to(b, Place::After(a)));
        state_of(&events, b, OperationState::Paused);
        assert_eq!(order(&manager.snapshot(), q), vec![a, b]);
        assert!(!manager.snapshot().iter().any(|q| q.id == QueueId::Free));
        // Back to the free queue: it runs again.
        assert!(manager.move_to(b, Place::EndOf(QueueId::Free)));
        state_of(&events, b, OperationState::Running);
        release_free.send(()).unwrap();
        wait_for(
            &events,
            |e| matches!(e, ManagerEvent::Removed(id) if *id == b),
        );
        manager.cancel_all();
    }

    #[test]
    fn before_and_after_reorder_waiting_operations() {
        let (manager, _events) = OperationManager::new();
        let q = QueueId::Numbered(5);
        // Keep the release senders: a dropped one lets its gate finish.
        let mut releases = Vec::new();
        let ids: Vec<_> = (0..4)
            .map(|i| {
                let (op, release) = gate();
                releases.push(release);
                manager.add(format!("{i}"), op, no_asker(), q)
            })
            .collect();
        let [a, b, c, d] = ids[..] else {
            unreachable!()
        };
        assert!(manager.move_to(d, Place::Before(b)));
        assert_eq!(order(&manager.snapshot(), q), vec![a, d, b, c]);
        assert!(manager.move_to(a, Place::After(c)));
        assert_eq!(order(&manager.snapshot(), q), vec![d, b, c, a]);
        assert!(manager.move_to(c, Place::Bottom));
        assert_eq!(order(&manager.snapshot(), q), vec![d, b, a, c]);
        assert!(!manager.move_to(b, Place::Before(b)));
        assert!(!manager.move_to(999, Place::Top));
        manager.cancel_all();
    }
}
