// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! One lasting helper shared by many callers, which take turns in the order
//! they asked (ADR-000070). What differs between the kinds of plugins is
//! kept in `T`, under the same lock.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crate::{helper::Helper, plugin::PluginError};

/// How often a waiting call looks whether it was cancelled.
const POLL: Duration = Duration::from_millis(25);

/// The helper and those who wait for it.
#[derive(Default)]
pub(crate) struct Turns<T> {
    state: Mutex<State<T>>,
    changed: Condvar,
}

#[derive(Default)]
pub(crate) struct State<T> {
    /// Those who wait for a turn.
    queue: VecDeque<u64>,
    last_ticket: u64,
    /// Someone has the turn, and may be told to stop.
    running: Option<Arc<AtomicBool>>,
    /// The helper between two turns.
    helper: Option<Helper>,
    /// Whether the helper lives, also during a turn.
    alive: Option<Arc<AtomicBool>>,
    /// Counts the helpers.
    generation: u64,
    /// Counts the shutdowns.
    pub epoch: u64,
    /// What the kind of plugin needs besides.
    pub own: T,
}

/// The right to use the helper; passed on when dropped.
pub(crate) struct Turn<'a, T> {
    turns: &'a Turns<T>,
    /// Ends the running call, and the helper after the turn.
    pub stop: Arc<AtomicBool>,
    pub helper: Option<Helper>,
    /// Which helper it is.
    pub generation: u64,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl<T> Turns<T> {
    pub fn state(&self) -> MutexGuard<'_, State<T>> {
        lock(&self.state)
    }

    /// Whether there is a helper process.
    pub fn is_running(&self) -> bool {
        let alive = self.state().alive.clone();
        alive.is_some_and(|alive| alive.load(Ordering::Relaxed))
    }

    /// Waits for a turn. `epoch` is that of the operation it is for: none
    /// after a shutdown.
    pub fn turn(
        &self,
        cancelled: &dyn Fn() -> bool,
        epoch: Option<u64>,
    ) -> Result<Turn<'_, T>, PluginError> {
        let mut state = self.state();
        let epoch = epoch.unwrap_or(state.epoch);
        state.last_ticket += 1;
        let ticket = state.last_ticket;
        state.queue.push_back(ticket);
        loop {
            if state.epoch != epoch || cancelled() {
                state.queue.retain(|t| *t != ticket);
                self.changed.notify_all();
                return Err(PluginError::Cancelled);
            }
            if state.running.is_none() && state.queue.front() == Some(&ticket) {
                state.queue.pop_front();
                return Ok(self.begin(&mut state));
            }
            state = self.wait(state);
        }
    }

    /// Gives the turn to the caller if nobody has it, whoever waits.
    pub fn turn_if_idle(&self, mut state: MutexGuard<'_, State<T>>) -> Option<Turn<'_, T>> {
        state.running.is_none().then(|| self.begin(&mut state))
    }

    /// Gives the turn to the caller; nobody may have it.
    fn begin(&self, state: &mut State<T>) -> Turn<'_, T> {
        let stop = Arc::new(AtomicBool::new(false));
        state.running = Some(stop.clone());
        Turn {
            turns: self,
            stop,
            helper: state.helper.take(),
            generation: state.generation,
        }
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State<T>>) -> MutexGuard<'a, State<T>> {
        self.changed
            .wait_timeout(state, POLL)
            .unwrap_or_else(|e| e.into_inner())
            .0
    }

    /// Cancels the waiting calls and stops the running one, for which it
    /// waits up to `limit`; its helper ends with it. If none runs the caller
    /// gets the turn, already stopped: the helper ends when it is dropped.
    pub fn shutdown(&self, limit: Duration) -> Option<Turn<'_, T>> {
        let mut state = self.state();
        state.epoch += 1;
        let Some(stop) = state.running.clone() else {
            let turn = self.begin(&mut state);
            turn.stop.store(true, Ordering::Relaxed);
            return Some(turn);
        };
        stop.store(true, Ordering::Relaxed);
        self.changed.notify_all();
        let start = Instant::now();
        while state
            .running
            .as_ref()
            .is_some_and(|s| Arc::ptr_eq(s, &stop))
            && start.elapsed() < limit
        {
            state = self.wait(state);
        }
        None
    }
}

impl<T> Turn<'_, T> {
    /// Whether there is a helper that takes calls; one that is gone is
    /// dropped.
    pub fn is_ready(&mut self) -> bool {
        self.helper.take_if(|helper| helper.is_gone());
        self.helper.is_some()
    }

    /// `helper` is a new one; `set` notes what is known of its plugin.
    pub fn install(&mut self, helper: Helper, set: impl FnOnce(&mut T)) {
        let mut state = self.turns.state();
        state.alive = Some(helper.alive());
        state.generation += 1;
        self.generation = state.generation;
        set(&mut state.own);
        self.helper = Some(helper);
    }
}

impl<T> Drop for Turn<'_, T> {
    fn drop(&mut self) {
        // May take a moment; whoever is next must not start another one
        // before.
        if self.stop.load(Ordering::Relaxed) || self.helper.as_ref().is_some_and(Helper::is_gone) {
            self.helper = None;
        }
        let mut state = self.turns.state();
        // One that was asked for in the meantime.
        if self.stop.load(Ordering::Relaxed)
            && let Some(helper) = self.helper.take()
        {
            drop(state);
            drop(helper);
            state = self.turns.state();
        }
        state.helper = self.helper.take();
        if state.helper.is_none() {
            state.alive = None;
        }
        state.running = None;
        self.turns.changed.notify_all();
    }
}

impl<T> Drop for Turns<T> {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        // The last user may be the UI thread, and the plugin slow to end.
        if let Some(helper) = state.helper.take() {
            let end = std::thread::Builder::new().name("plugin-helper-end".into());
            if let Err(err) = end.spawn(move || drop(helper)) {
                tracing::warn!("end the plugin helper: {err}");
            }
        }
    }
}
