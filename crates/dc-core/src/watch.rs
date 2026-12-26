// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Watching a directory for changes (upstream `TFileSourceWatcher`,
//! `doublecmd/src/filesources/ufilesourcewatcher.pas`).
//!
//! A file source that can watch returns a [`Watch`] from
//! [`FileSource::watch`](crate::source::FileSource::watch); dropping it stops
//! the watch. Changes arrive on a background thread in batches: events that
//! come close together are merged by [`Coalescer`] and delivered once per
//! [`BATCH_WINDOW`], so a panel refreshes once for a burst of changes.

use std::{
    ffi::OsString,
    sync::mpsc::{self, RecvTimeoutError, Sender},
    thread,
    time::{Duration, Instant},
};

bitflags::bitflags! {
    /// What to watch (upstream `TFSWatchFilter`).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct WatchFilter: u8 {
        /// Entries created, deleted or renamed (`wfFileNameChange`).
        const NAMES = 1 << 0;
        /// Contents, size, times or attributes changed (`wfAttributesChange`).
        const ATTRIBUTES = 1 << 1;
    }
}

/// One change in a watched directory (upstream `TFSWatcherEventType`).
/// Names are entry names inside the watched directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchEvent {
    /// `fswFileCreated`.
    Created(OsString),
    /// `fswFileChanged`: contents or attributes.
    Changed(OsString),
    /// `fswFileDeleted`.
    Deleted(OsString),
    /// `fswFileRenamed` within the directory.
    Renamed {
        /// Old name.
        from: OsString,
        /// New name.
        to: OsString,
    },
    /// `fswSelfDeleted`: the watched directory itself is gone or moved.
    SelfDeleted,
    /// `fswNeedReload` / `fswUnknownChange`: something changed that cannot
    /// be told entry by entry (queue overflow, unknown event); list again.
    NeedReload,
}

/// Receives batches of changes, on the watcher's thread.
pub type WatchSink = Box<dyn FnMut(Vec<WatchEvent>) + Send>;

/// An active watch; dropping it stops watching.
pub trait Watch: Send {}

/// How long events are collected before a batch is delivered.
pub const BATCH_WINDOW: Duration = Duration::from_millis(100);

/// More events than this in one batch become one [`WatchEvent::NeedReload`]:
/// listing again is cheaper than applying them one by one.
pub const MAX_BATCH: usize = 1000;

/// Merges a burst of events into the shortest list with the same effect:
/// repeated changes of one entry become one, an entry created and deleted
/// in the same burst disappears, and a reload or the watched directory
/// going away replaces everything else.
#[derive(Debug, Default)]
pub struct Coalescer {
    events: Vec<WatchEvent>,
    reload: bool,
    self_deleted: bool,
}

impl Coalescer {
    /// Adds one event.
    pub fn push(&mut self, event: WatchEvent) {
        if self.self_deleted || self.reload {
            // Already the strongest outcome (SelfDeleted beats NeedReload).
            if event == WatchEvent::SelfDeleted {
                self.self_deleted = true;
            }
            return;
        }
        match event {
            WatchEvent::SelfDeleted => self.self_deleted = true,
            WatchEvent::NeedReload => self.reload = true,
            WatchEvent::Changed(ref name) => {
                let known = self.events.iter().any(|e| match e {
                    WatchEvent::Changed(n) | WatchEvent::Created(n) => n == name,
                    WatchEvent::Renamed { to, .. } => to == name,
                    _ => false,
                });
                if !known {
                    self.events.push(event);
                }
            }
            WatchEvent::Deleted(ref name) => {
                let created = self
                    .events
                    .iter()
                    .position(|e| matches!(e, WatchEvent::Created(n) if n == name));
                self.events
                    .retain(|e| !matches!(e, WatchEvent::Changed(n) if n == name));
                match created {
                    // Came and went within the burst: nothing to show.
                    Some(_) => self
                        .events
                        .retain(|e| !matches!(e, WatchEvent::Created(n) if n == name)),
                    None => self.events.push(event),
                }
            }
            WatchEvent::Created(ref name) => {
                // Deleted and created again: the entry is still there but
                // may be different.
                if let Some(i) = self
                    .events
                    .iter()
                    .position(|e| matches!(e, WatchEvent::Deleted(n) if n == name))
                {
                    self.events[i] = WatchEvent::Changed(name.clone());
                } else {
                    self.events.push(event);
                }
            }
            WatchEvent::Renamed { ref from, ref to } => {
                // Backends that report a rename as "old name gone" and "new
                // name appeared" before the paired rename (inotify via
                // notify): keep only the rename.
                self.events.retain(|e| match e {
                    WatchEvent::Deleted(n) => n != from,
                    WatchEvent::Created(n) => n != to,
                    _ => true,
                });
                self.events.push(event);
            }
        }
        if self.events.len() > MAX_BATCH {
            self.reload = true;
        }
    }

    /// Whether nothing is pending.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty() && !self.reload && !self.self_deleted
    }

    /// The merged events, emptying the coalescer.
    pub fn take(&mut self) -> Vec<WatchEvent> {
        let events = std::mem::take(&mut self.events);
        let reload = std::mem::take(&mut self.reload);
        if std::mem::take(&mut self.self_deleted) {
            vec![WatchEvent::SelfDeleted]
        } else if reload {
            vec![WatchEvent::NeedReload]
        } else {
            events
        }
    }
}

/// Starts a thread that batches events sent to the returned sender and
/// passes each merged batch to `sink`, at most once per `window` after the
/// first event of a burst. The thread ends when all senders are dropped,
/// after delivering what is pending.
pub fn spawn_batcher(window: Duration, mut sink: WatchSink) -> Sender<WatchEvent> {
    let (tx, rx) = mpsc::channel::<WatchEvent>();
    let spawned = thread::Builder::new()
        .name("watch-batch".into())
        .spawn(move || {
            let mut pending = Coalescer::default();
            while let Ok(first) = rx.recv() {
                pending.push(first);
                let deadline = Instant::now() + window;
                let mut open = true;
                loop {
                    let left = deadline.saturating_duration_since(Instant::now());
                    match rx.recv_timeout(left) {
                        Ok(event) => pending.push(event),
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => {
                            open = false;
                            break;
                        }
                    }
                }
                if !pending.is_empty() {
                    sink(pending.take());
                }
                if !open {
                    break;
                }
            }
        });
    if let Err(err) = spawned {
        tracing::warn!("cannot start the watch batcher: {err}");
    }
    tx
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn n(s: &str) -> OsString {
        s.into()
    }

    fn merged(events: impl IntoIterator<Item = WatchEvent>) -> Vec<WatchEvent> {
        let mut c = Coalescer::default();
        events.into_iter().for_each(|e| c.push(e));
        c.take()
    }

    #[test]
    fn repeated_changes_become_one() {
        use WatchEvent::*;
        assert_eq!(
            merged([Changed(n("a")), Changed(n("a")), Changed(n("b"))]),
            vec![Changed(n("a")), Changed(n("b"))]
        );
        assert_eq!(
            merged([Created(n("a")), Changed(n("a"))]),
            vec![Created(n("a"))]
        );
    }

    #[test]
    fn created_then_deleted_disappears() {
        use WatchEvent::*;
        assert_eq!(
            merged([Created(n("tmp")), Changed(n("tmp")), Deleted(n("tmp"))]),
            vec![]
        );
        assert_eq!(
            merged([Changed(n("a")), Deleted(n("a"))]),
            vec![Deleted(n("a"))]
        );
    }

    #[test]
    fn deleted_then_created_is_a_change() {
        use WatchEvent::*;
        // Editors save by writing a new file over the old one.
        assert_eq!(
            merged([Deleted(n("a")), Created(n("a"))]),
            vec![Changed(n("a"))]
        );
    }

    #[test]
    fn a_paired_rename_replaces_its_halves() {
        use WatchEvent::*;
        let renamed = Renamed {
            from: n("a"),
            to: n("b"),
        };
        assert_eq!(
            merged([Deleted(n("a")), Created(n("b")), renamed.clone()]),
            vec![renamed]
        );
    }

    #[test]
    fn reload_and_self_deleted_win() {
        use WatchEvent::*;
        assert_eq!(merged([Created(n("a")), NeedReload]), vec![NeedReload]);
        assert_eq!(
            merged([NeedReload, Created(n("a")), SelfDeleted]),
            vec![SelfDeleted]
        );
        let many = (0..=MAX_BATCH).map(|i| Created(n(&i.to_string())));
        assert_eq!(merged(many), vec![NeedReload]);
    }

    #[test]
    fn batcher_delivers_one_merged_batch_per_burst() {
        let batches = Arc::new(Mutex::new(Vec::new()));
        let seen = batches.clone();
        let tx = spawn_batcher(
            Duration::from_millis(50),
            Box::new(move |b| seen.lock().unwrap().push(b)),
        );
        for _ in 0..10 {
            tx.send(WatchEvent::Changed(n("a"))).unwrap();
        }
        thread::sleep(Duration::from_millis(200));
        tx.send(WatchEvent::Deleted(n("a"))).unwrap();
        drop(tx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while batches.lock().unwrap().len() < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            *batches.lock().unwrap(),
            vec![
                vec![WatchEvent::Changed(n("a"))],
                vec![WatchEvent::Deleted(n("a"))]
            ]
        );
    }
}
