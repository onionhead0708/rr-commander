// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! File promises: dragged items that exist only once they are written
//! (archive entries, remote files), ADR-000004 and ADR-000020.
//!
//! A [`FilePromise`] writes its file (or directory tree) to a path it is
//! given. Where the platform has no promise protocol (Wayland, and X11 targets
//! without XDS), [`Staging`] materialises the promises of a drag into a
//! private directory when a target first asks for the file list, and the drag
//! offers those real files.

use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

/// A file or directory that is written on demand.
///
/// Implementations do their own I/O and may be slow; they are only called on
/// background threads.
pub trait FilePromise: Send + Sync {
    /// The file name the target gets: one path component.
    fn name(&self) -> &str;

    /// Whether the promise writes a directory.
    fn is_dir(&self) -> bool;

    /// Size in bytes, if known up front (for progress).
    fn size_hint(&self) -> Option<u64> {
        None
    }

    /// Writes the file or directory tree at `dest`, which does not exist yet;
    /// its parent does. Checks `cancel` between chunks and returns
    /// [`Cancel::check`]'s error when it is set. A partial result is removed
    /// by the caller.
    fn write_to(&self, dest: &Path, cancel: &Cancel) -> io::Result<()>;
}

/// Cooperative cancellation of promise writes. Cheap to clone; all clones
/// share the flag.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    /// `Err(Interrupted)` once cancelled, for `?` in write loops.
    pub fn check(&self) -> io::Result<()> {
        if self.is_cancelled() {
            Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"))
        } else {
            Ok(())
        }
    }
}

/// Progress of materialising the promises of one drag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromiseEvent {
    /// A target asked for the files; `count` promises are being written.
    Started { count: usize },
    /// One promise is written at `path`.
    Written { name: String, path: PathBuf },
    /// One promise failed; the drag offers the others.
    Failed { name: String, error: String },
    /// All promises are done: `written` of them succeeded.
    Finished { written: usize, failed: usize },
    /// The drag ended without a drop while writing; nothing is offered.
    Cancelled,
}

/// Receives [`PromiseEvent`]s, on a background thread.
pub type PromiseEventHandler = Arc<dyn Fn(PromiseEvent) + Send + Sync>;

/// Checks that `name` is a single, ordinary path component, so a promise
/// cannot write outside its directory.
pub fn checked_file_name(name: &str) -> io::Result<&OsStr> {
    let invalid = name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\0')
        || (cfg!(windows) && name.contains('\\'));
    if invalid {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid file name {name:?}"),
        ));
    }
    Ok(OsStr::new(name))
}

/// Where promises are materialised: one directory per drag session.
#[derive(Clone, Debug)]
pub struct Staging {
    root: PathBuf,
}

impl Staging {
    /// `$XDG_CACHE_HOME/dblcmdr/drag` (or `~/.cache/…`; on Windows in
    /// `%LOCALAPPDATA%`), else under the temporary directory. A disk-backed cache, not `$XDG_RUNTIME_DIR`
    /// (often a small tmpfs): entries may be large.
    pub fn default_location() -> Self {
        let own = match cfg!(windows) {
            true => "LOCALAPPDATA",
            false => "XDG_CACHE_HOME",
        };
        let cache = std::env::var_os(own)
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .or_else(|| std::env::home_dir().map(|home| home.join(".cache")));
        let root = match cache {
            Some(cache) => cache.join("dblcmdr").join("drag"),
            None => std::env::temp_dir().join("dblcmdr-drag"),
        };
        Self { root }
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Directory of one drag session.
    pub fn session_dir(&self, session_id: uuid::Uuid) -> PathBuf {
        self.root.join(session_id.to_string())
    }

    /// Removes session directories not modified for `max_age`: the files of
    /// a finished drag stay until then, because the target may still be
    /// copying them. Blocking; run it on a background thread.
    pub fn remove_stale(&self, max_age: Duration) -> io::Result<usize> {
        let entries = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(err) => return Err(err),
        };
        let now = SystemTime::now();
        let mut removed = 0;
        for entry in entries.flatten() {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let age = metadata
                .modified()
                .ok()
                .and_then(|modified| now.duration_since(modified).ok());
            if metadata.is_dir()
                && age.is_some_and(|age| age > max_age)
                && std::fs::remove_dir_all(entry.path()).is_ok()
            {
                removed += 1;
            }
        }
        Ok(removed)
    }
}

/// Writes `promises` into `dir`, each in its own numbered subdirectory so
/// equal names cannot collide (`dir/<index>/<name>`). Returns the path of each
/// promise, `None` for those that failed. Stops early when cancelled and then
/// returns `None` for the rest.
pub(crate) fn materialise(
    dir: &Path,
    promises: &[(usize, Arc<dyn FilePromise>)],
    cancel: &Cancel,
    on_event: Option<&PromiseEventHandler>,
) -> Vec<Option<PathBuf>> {
    let emit = |event| {
        if let Some(on_event) = on_event {
            on_event(event);
        }
    };
    emit(PromiseEvent::Started {
        count: promises.len(),
    });
    let mut paths = Vec::with_capacity(promises.len());
    let (mut written, mut failed) = (0, 0);
    for (index, promise) in promises {
        if cancel.is_cancelled() {
            paths.push(None);
            continue;
        }
        let name = promise.name().to_owned();
        match write_one(dir, *index, promise.as_ref(), cancel) {
            Ok(path) => {
                written += 1;
                emit(PromiseEvent::Written {
                    name,
                    path: path.clone(),
                });
                paths.push(Some(path));
            }
            Err(err) => {
                paths.push(None);
                if cancel.is_cancelled() {
                    continue;
                }
                failed += 1;
                tracing::warn!(name, "drag: promise failed: {err}");
                emit(PromiseEvent::Failed {
                    name,
                    error: err.to_string(),
                });
            }
        }
    }
    if cancel.is_cancelled() {
        emit(PromiseEvent::Cancelled);
    } else {
        emit(PromiseEvent::Finished { written, failed });
    }
    paths
}

fn write_one(
    dir: &Path,
    index: usize,
    promise: &dyn FilePromise,
    cancel: &Cancel,
) -> io::Result<PathBuf> {
    let name = checked_file_name(promise.name())?;
    let parent = dir.join(index.to_string());
    std::fs::create_dir_all(&parent)?;
    let dest = parent.join(name);
    write_at(promise, &dest, cancel)?;
    Ok(dest)
}

/// Writes `promise` at `dest`; a partial result is removed.
pub(crate) fn write_at(promise: &dyn FilePromise, dest: &Path, cancel: &Cancel) -> io::Result<()> {
    if let Err(err) = promise.write_to(dest, cancel) {
        remove_any(dest);
        return Err(err);
    }
    if std::fs::symlink_metadata(dest).is_err() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "the promise wrote nothing",
        ));
    }
    Ok(())
}

fn remove_any(path: &Path) {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => std::fs::remove_dir_all(path).ok(),
        Ok(_) => std::fs::remove_file(path).ok(),
        Err(_) => None,
    };
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use super::*;

    /// A promise that writes `content`, or fails, or waits for cancellation.
    pub(crate) struct FakePromise {
        pub name: String,
        pub content: Result<Vec<u8>, ()>,
        pub block_until_cancelled: bool,
        pub writes: Mutex<usize>,
    }

    impl FakePromise {
        pub fn new(name: &str, content: &[u8]) -> Arc<Self> {
            Arc::new(Self {
                name: name.to_owned(),
                content: Ok(content.to_vec()),
                block_until_cancelled: false,
                writes: Mutex::new(0),
            })
        }

        pub fn failing(name: &str) -> Arc<Self> {
            Arc::new(Self {
                name: name.to_owned(),
                content: Err(()),
                block_until_cancelled: false,
                writes: Mutex::new(0),
            })
        }

        pub fn blocking(name: &str) -> Arc<Self> {
            Arc::new(Self {
                name: name.to_owned(),
                content: Ok(Vec::new()),
                block_until_cancelled: true,
                writes: Mutex::new(0),
            })
        }

        pub fn writes(&self) -> usize {
            *self.writes.lock().unwrap()
        }
    }

    impl FilePromise for FakePromise {
        fn name(&self) -> &str {
            &self.name
        }

        fn is_dir(&self) -> bool {
            false
        }

        fn write_to(&self, dest: &Path, cancel: &Cancel) -> io::Result<()> {
            *self.writes.lock().unwrap() += 1;
            let content = self
                .content
                .as_ref()
                .map_err(|()| io::Error::other("broken archive"))?;
            std::fs::write(dest, content)?;
            if self.block_until_cancelled {
                loop {
                    cancel.check()?;
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            Ok(())
        }
    }

    fn promises(list: &[Arc<FakePromise>]) -> Vec<(usize, Arc<dyn FilePromise>)> {
        list.iter()
            .enumerate()
            .map(|(index, promise)| (index, promise.clone() as Arc<dyn FilePromise>))
            .collect()
    }

    #[test]
    fn file_names_must_be_one_ordinary_component() {
        for bad in ["", ".", "..", "a/b", "/abs", "nul\0"] {
            assert!(checked_file_name(bad).is_err(), "{bad:?}");
        }
        for good in ["a.txt", "..hidden", "ünï cødé #1", "a\\b"] {
            if cfg!(windows) && good.contains('\\') {
                continue;
            }
            assert!(checked_file_name(good).is_ok(), "{good:?}");
        }
    }

    #[test]
    fn writes_each_promise_into_its_own_subdirectory() {
        let dir = tempfile::tempdir().unwrap();
        let list = [
            FakePromise::new("same.txt", b"1"),
            FakePromise::new("same.txt", b"2"),
        ];
        let paths = materialise(dir.path(), &promises(&list), &Cancel::new(), None);
        let paths: Vec<_> = paths.into_iter().map(Option::unwrap).collect();
        assert_ne!(paths[0], paths[1]);
        assert_eq!(std::fs::read(&paths[0]).unwrap(), b"1");
        assert_eq!(std::fs::read(&paths[1]).unwrap(), b"2");
        assert!(
            paths
                .iter()
                .all(|path| path.file_name().unwrap() == "same.txt")
        );
    }

    #[test]
    fn a_failed_promise_is_reported_and_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let handler: PromiseEventHandler = Arc::new(move |event| sink.lock().unwrap().push(event));
        let list = [
            FakePromise::failing("bad.txt"),
            FakePromise::new("good.txt", b"ok"),
        ];
        let paths = materialise(dir.path(), &promises(&list), &Cancel::new(), Some(&handler));
        assert!(paths[0].is_none());
        assert!(paths[1].is_some());
        assert!(!dir.path().join("0").join("bad.txt").exists());
        let events = events.lock().unwrap();
        assert!(matches!(events[1], PromiseEvent::Failed { .. }));
        assert_eq!(
            events.last(),
            Some(&PromiseEvent::Finished {
                written: 1,
                failed: 1
            })
        );
    }

    #[test]
    fn an_invalid_name_fails_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let list = [FakePromise::new("../escape.txt", b"x")];
        let paths = materialise(dir.path(), &promises(&list), &Cancel::new(), None);
        assert!(paths[0].is_none());
        assert_eq!(list[0].writes(), 0);
        assert!(!dir.path().join("escape.txt").exists());
    }

    #[test]
    fn cancelling_removes_the_partial_file_and_skips_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let list = [
            FakePromise::blocking("slow.bin"),
            FakePromise::new("next.txt", b"n"),
        ];
        let cancel = Cancel::new();
        let canceller = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            canceller.cancel();
        });
        let paths = materialise(dir.path(), &promises(&list), &cancel, None);
        assert_eq!(paths, vec![None, None]);
        assert!(!dir.path().join("0").join("slow.bin").exists());
        assert_eq!(list[1].writes(), 0);
    }

    #[test]
    fn remove_stale_keeps_recent_sessions() {
        let root = tempfile::tempdir().unwrap();
        let staging = Staging::at(root.path());
        let session = staging.session_dir(uuid::Uuid::new_v4());
        std::fs::create_dir_all(&session).unwrap();
        assert_eq!(staging.remove_stale(Duration::from_secs(3600)).unwrap(), 0);
        assert!(session.exists());
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(staging.remove_stale(Duration::from_millis(1)).unwrap(), 1);
        assert!(!session.exists());
    }

    #[test]
    fn remove_stale_without_root_is_fine() {
        let root = tempfile::tempdir().unwrap();
        let staging = Staging::at(root.path().join("missing"));
        assert_eq!(staging.remove_stale(Duration::ZERO).unwrap(), 0);
    }
}
