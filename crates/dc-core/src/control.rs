// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Pause and cancel, shared between an operation and whoever controls it.

use std::sync::{Arc, Condvar, Mutex};

/// The operation was cancelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("cancelled")]
pub struct Aborted;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Desired {
    Run,
    Pause,
    Cancel,
}

/// Cheap to clone; all clones control the same operation.
#[derive(Clone, Debug)]
pub struct Control {
    inner: Arc<(Mutex<Desired>, Condvar)>,
}

impl Default for Control {
    fn default() -> Self {
        Self {
            inner: Arc::new((Mutex::new(Desired::Run), Condvar::new())),
        }
    }
}

impl Control {
    /// A control in the running state.
    pub fn new() -> Self {
        Self::default()
    }

    fn set(&self, desired: Desired) {
        let (lock, condvar) = &*self.inner;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        // Cancel is final.
        if *state != Desired::Cancel {
            *state = desired;
        }
        condvar.notify_all();
    }

    fn get(&self) -> Desired {
        *self.inner.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Asks the operation to pause at its next check.
    pub fn pause(&self) {
        self.set(Desired::Pause);
    }

    /// Lets a paused operation go on.
    pub fn resume(&self) {
        self.set(Desired::Run);
    }

    /// Asks the operation to stop at its next check. Also wakes it if paused.
    pub fn cancel(&self) {
        self.set(Desired::Cancel);
    }

    /// Whether [`Control::cancel`] was called.
    pub fn is_cancelled(&self) -> bool {
        self.get() == Desired::Cancel
    }

    /// Whether the operation is asked to pause.
    pub fn is_paused(&self) -> bool {
        self.get() == Desired::Pause
    }

    /// Returns at once while running; blocks while paused; `Err` once
    /// cancelled. `on_pause` runs once when this call starts waiting.
    pub fn check_with(&self, on_pause: impl FnOnce()) -> Result<(), Aborted> {
        let (lock, condvar) = &*self.inner;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut on_pause = Some(on_pause);
        loop {
            match *state {
                Desired::Run => return Ok(()),
                Desired::Cancel => return Err(Aborted),
                Desired::Pause => {
                    if let Some(f) = on_pause.take() {
                        drop(state);
                        f();
                        state = lock.lock().unwrap_or_else(|e| e.into_inner());
                        continue;
                    }
                    state = condvar.wait(state).unwrap_or_else(|e| e.into_inner());
                }
            }
        }
    }

    /// [`Control::check_with`] without a pause callback.
    pub fn check(&self) -> Result<(), Aborted> {
        self.check_with(|| {})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{thread, time::Duration};

    #[test]
    fn cancel_is_final_and_wakes_a_paused_check() {
        let control = Control::new();
        control.pause();
        let waiter = {
            let control = control.clone();
            thread::spawn(move || control.check())
        };
        thread::sleep(Duration::from_millis(50));
        control.cancel();
        assert_eq!(waiter.join().unwrap(), Err(Aborted));
        control.resume();
        assert!(control.is_cancelled());
    }

    #[test]
    fn resume_releases_a_paused_check() {
        let control = Control::new();
        control.pause();
        let waiter = {
            let control = control.clone();
            thread::spawn(move || control.check())
        };
        thread::sleep(Duration::from_millis(50));
        control.resume();
        assert_eq!(waiter.join().unwrap(), Ok(()));
    }
}
