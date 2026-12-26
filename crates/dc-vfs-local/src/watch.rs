// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Watching a local directory (upstream `TFileSystemWatcher`,
//! `doublecmd/src/platform/ufilesystemwatcher.pas`), on the `notify` crate:
//! inotify on Linux, FSEvents on macOS, `ReadDirectoryChangesW` on Windows.
//!
//! Only the directory itself is watched, not its subdirectories. Events are
//! turned into [`WatchEvent`]s by [`translate`] and batched by
//! [`dc_core::watch::spawn_batcher`].

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Mutex, mpsc::Sender},
};

use dc_core::{
    source::SourceError,
    watch::{BATCH_WINDOW, Watch, WatchEvent, WatchFilter, WatchSink, spawn_batcher},
};
use notify::{
    Event, EventKind, RecursiveMode, Watcher,
    event::{Flag, ModifyKind, RenameMode},
};

/// A running local watch; dropping it stops the OS watch, then the batcher
/// delivers what is pending and ends.
pub struct LocalWatch {
    _watcher: notify::RecommendedWatcher,
}

impl Watch for LocalWatch {}

/// Where an event path is, relative to the watched directory.
enum Place {
    /// The watched directory itself.
    Itself,
    /// An entry directly inside it.
    Entry(OsString),
    /// Somewhere else (a deeper path, another directory).
    Outside,
}

/// The watched directory, as given and as resolved: FSEvents reports
/// resolved paths (`/private/var/...` for `/var/...`).
struct Dir {
    given: PathBuf,
    resolved: Option<PathBuf>,
}

impl Dir {
    fn new(dir: &Path) -> Self {
        let resolved = dunce::canonicalize(dir).ok().filter(|r| r != dir);
        Self {
            given: dir.to_path_buf(),
            resolved,
        }
    }

    fn is(&self, path: &Path) -> bool {
        path == self.given || self.resolved.as_deref() == Some(path)
    }

    fn place(&self, path: &Path) -> Place {
        if self.is(path) {
            return Place::Itself;
        }
        match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) if self.is(parent) => Place::Entry(name.to_owned()),
            _ => Place::Outside,
        }
    }
}

/// Turns one `notify` event into watch events for `dir`.
fn translate(dir: &Dir, filter: WatchFilter, event: &Event) -> Vec<WatchEvent> {
    if event.flag() == Some(Flag::Rescan) {
        return vec![WatchEvent::NeedReload];
    }
    let names = filter.contains(WatchFilter::NAMES);
    let attributes = filter.contains(WatchFilter::ATTRIBUTES);
    let mut out = Vec::new();
    let mut each = |f: &mut dyn FnMut(OsString) -> Option<WatchEvent>| {
        for path in &event.paths {
            match dir.place(path) {
                Place::Entry(name) => out.extend(f(name)),
                Place::Itself => {}
                Place::Outside => {}
            }
        }
    };
    let gone_self = || event.paths.iter().any(|p| dir.is(p));
    match &event.kind {
        EventKind::Access(_) => {}
        EventKind::Create(_) if names => each(&mut |n| Some(WatchEvent::Created(n))),
        EventKind::Remove(_) if gone_self() => return vec![WatchEvent::SelfDeleted],
        EventKind::Remove(_) if names => each(&mut |n| Some(WatchEvent::Deleted(n))),
        EventKind::Modify(ModifyKind::Name(mode)) => match mode {
            _ if gone_self() && *mode != RenameMode::To => return vec![WatchEvent::SelfDeleted],
            _ if !names => {}
            RenameMode::From => each(&mut |n| Some(WatchEvent::Deleted(n))),
            RenameMode::To => each(&mut |n| Some(WatchEvent::Created(n))),
            RenameMode::Both => {
                // The halves came as From and To; only a rename inside the
                // directory is worth reporting as one.
                if let [from, to] = &event.paths[..]
                    && let (Place::Entry(from), Place::Entry(to)) = (dir.place(from), dir.place(to))
                {
                    out.push(WatchEvent::Renamed { from, to });
                }
            }
            // FSEvents: one event per path, no pairing; tell by existence.
            RenameMode::Any | RenameMode::Other => {
                for path in &event.paths {
                    if let Place::Entry(name) = dir.place(path) {
                        out.push(if path.symlink_metadata().is_ok() {
                            WatchEvent::Created(name)
                        } else {
                            WatchEvent::Deleted(name)
                        });
                    }
                }
            }
        },
        EventKind::Modify(_) if attributes => each(&mut |n| Some(WatchEvent::Changed(n))),
        EventKind::Any | EventKind::Other => return vec![WatchEvent::NeedReload],
        _ => {}
    }
    out
}

/// Starts watching `dir`.
pub fn watch(dir: &Path, filter: WatchFilter, sink: WatchSink) -> Result<LocalWatch, SourceError> {
    let io_error = |err: notify::Error| SourceError::Io {
        path: dir.to_path_buf(),
        source: match err.kind {
            notify::ErrorKind::Io(io) => io,
            other => std::io::Error::other(format!("{other:?}")),
        },
    };
    let batch: Mutex<Sender<WatchEvent>> = Mutex::new(spawn_batcher(BATCH_WINDOW, sink));
    let watched = Dir::new(dir);
    let mut watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
        let events = match result {
            Ok(event) => translate(&watched, filter, &event),
            Err(err) => {
                tracing::debug!("watch error on {}: {err}", watched.given.display());
                vec![WatchEvent::NeedReload]
            }
        };
        let tx = batch.lock().unwrap_or_else(|e| e.into_inner());
        for event in events {
            let _ = tx.send(event);
        }
    })
    .map_err(io_error)?;
    watcher
        .watch(dir, RecursiveMode::NonRecursive)
        .map_err(io_error)?;
    Ok(LocalWatch { _watcher: watcher })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        sync::{
            Arc,
            mpsc::{self, Receiver},
        },
        time::{Duration, Instant},
    };

    fn start(dir: &Path, filter: WatchFilter) -> (LocalWatch, Receiver<Vec<WatchEvent>>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let w = watch(
            dir,
            filter,
            Box::new(move |batch| {
                let _ = tx.lock().unwrap().send(batch);
            }),
        )
        .unwrap();
        (w, rx)
    }

    /// Collects batches until `done` holds for everything seen so far.
    fn collect(
        rx: &Receiver<Vec<WatchEvent>>,
        done: impl Fn(&[WatchEvent]) -> bool,
    ) -> Vec<WatchEvent> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = Vec::new();
        while !done(&seen) {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(batch) => seen.extend(batch),
                Err(_) => panic!("timed out; seen so far: {seen:?}"),
            }
        }
        seen
    }

    fn n(s: &str) -> OsString {
        s.into()
    }

    #[test]
    fn reports_created_changed_and_deleted_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let (_w, rx) = start(tmp.path(), WatchFilter::all());
        fs::write(tmp.path().join("a"), b"1").unwrap();
        let seen = collect(&rx, |s| s.contains(&WatchEvent::Created(n("a"))));
        assert!(!seen.contains(&WatchEvent::NeedReload), "{seen:?}");
        // Let the creation's batch go out, so the change is not merged in.
        std::thread::sleep(BATCH_WINDOW * 2);
        fs::write(tmp.path().join("a"), b"22").unwrap();
        collect(&rx, |s| s.contains(&WatchEvent::Changed(n("a"))));
        fs::remove_file(tmp.path().join("a")).unwrap();
        collect(&rx, |s| s.contains(&WatchEvent::Deleted(n("a"))));
    }

    #[test]
    fn a_rename_inside_the_directory_is_one_event() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("old"), b"").unwrap();
        let (_w, rx) = start(tmp.path(), WatchFilter::NAMES);
        fs::rename(tmp.path().join("old"), tmp.path().join("new")).unwrap();
        let renamed = WatchEvent::Renamed {
            from: n("old"),
            to: n("new"),
        };
        let seen = collect(&rx, |s| {
            s.contains(&renamed)
                || (s.contains(&WatchEvent::Deleted(n("old")))
                    && s.contains(&WatchEvent::Created(n("new"))))
        });
        if cfg!(target_os = "linux") {
            assert_eq!(seen, vec![renamed]);
        }
    }

    #[test]
    fn moving_out_and_in_are_deleted_and_created() {
        let tmp = tempfile::tempdir().unwrap();
        let watched = tmp.path().join("w");
        let other = tmp.path().join("o");
        fs::create_dir(&watched).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(watched.join("out"), b"").unwrap();
        fs::write(other.join("in"), b"").unwrap();
        let (_w, rx) = start(&watched, WatchFilter::NAMES);
        fs::rename(watched.join("out"), other.join("out")).unwrap();
        fs::rename(other.join("in"), watched.join("in")).unwrap();
        collect(&rx, |s| {
            s.contains(&WatchEvent::Deleted(n("out"))) && s.contains(&WatchEvent::Created(n("in")))
        });
    }

    #[test]
    fn subdirectory_contents_are_not_reported() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("sub")).unwrap();
        let (_w, rx) = start(tmp.path(), WatchFilter::NAMES);
        fs::write(tmp.path().join("sub").join("deep"), b"").unwrap();
        fs::write(tmp.path().join("marker"), b"").unwrap();
        let seen = collect(&rx, |s| s.contains(&WatchEvent::Created(n("marker"))));
        assert!(!seen.contains(&WatchEvent::Created(n("deep"))), "{seen:?}");
    }

    #[test]
    fn removing_the_watched_directory_is_self_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("gone");
        fs::create_dir(&dir).unwrap();
        let (_w, rx) = start(&dir, WatchFilter::NAMES);
        fs::remove_dir(&dir).unwrap();
        collect(&rx, |s| s.contains(&WatchEvent::SelfDeleted));
    }

    #[test]
    fn dropping_the_watch_stops_events() {
        let tmp = tempfile::tempdir().unwrap();
        let count = Arc::new(Mutex::new(0usize));
        let seen = count.clone();
        let w = watch(
            tmp.path(),
            WatchFilter::all(),
            Box::new(move |b| *seen.lock().unwrap() += b.len()),
        )
        .unwrap();
        drop(w);
        fs::write(tmp.path().join("after"), b"").unwrap();
        std::thread::sleep(BATCH_WINDOW * 3);
        assert_eq!(*count.lock().unwrap(), 0);
    }

    #[test]
    fn watching_a_missing_directory_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let err = watch(
            &tmp.path().join("missing"),
            WatchFilter::all(),
            Box::new(|_| {}),
        );
        assert!(err.is_err());
    }
}
