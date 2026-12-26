// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

use std::{
    collections::HashMap,
    fs::File,
    io::Write as _,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, MutexGuard, Weak},
};

use uuid::Uuid;

use crate::{
    DragItem, DragPayload, formats,
    promise::{self, Cancel, FilePromise, PromiseEventHandler, Staging},
};

/// Live drag sources of this process by session id, so a drop on one of our
/// own windows can find the payload from the session format (ADR-000005).
/// Entries are weak: a source is live while the platform drag holds it.
static SESSIONS: Mutex<Option<HashMap<Uuid, Weak<Inner>>>> = Mutex::new(None);

fn sessions() -> MutexGuard<'static, Option<HashMap<Uuid, Weak<Inner>>>> {
    SESSIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// How a [`DragSource`] handles file promises.
#[derive(Clone)]
pub struct DragSourceOptions {
    /// Where promises are written when a target asks for the file list.
    pub staging: Staging,
    /// Progress of writing the promises.
    pub on_promise_event: Option<PromiseEventHandler>,
}

impl Default for DragSourceOptions {
    fn default() -> Self {
        Self {
            staging: Staging::default_location(),
            on_promise_event: None,
        }
    }
}

/// The data side of an outbound drag: which formats are offered, and the
/// bytes for each. Cheap to clone; the platform asks for data lazily, possibly
/// several times (for example once on hover and once on drop).
///
/// Promises are written into the staging directory the first time a target
/// asks for a file format (uri-list, text, portal), on a background thread;
/// the writers of those formats wait for it (ADR-000020). The session format
/// never waits, so our own windows can take the drag without writing anything.
#[derive(Clone)]
pub struct DragSource {
    inner: Arc<Inner>,
}

struct Inner {
    payload: DragPayload,
    mime_types: Vec<&'static str>,
    options: DragSourceOptions,
    files: Mutex<Files>,
    files_ready: Condvar,
    cancel: Cancel,
    #[cfg(target_os = "linux")]
    portal: std::sync::OnceLock<Option<crate::portal::PendingTransfer>>,
    #[cfg(target_os = "linux")]
    portal_offered: bool,
}

/// The real files the drag offers to other apps.
enum Files {
    /// Promises not written yet; nobody asked.
    NotStarted,
    /// A background thread is writing the promises.
    Writing,
    /// Paths of the items, in order; failed or cancelled promises left out.
    Ready(Arc<Vec<PathBuf>>),
}

impl DragSource {
    /// Prepares the formats for `payload`. Does not block: the portal transfer
    /// (if the portal is available) is registered on a background thread.
    pub fn new(payload: DragPayload) -> Self {
        Self::with_options(payload, DragSourceOptions::default())
    }

    pub fn with_options(payload: DragPayload, options: DragSourceOptions) -> Self {
        let mut mime_types = vec![formats::SESSION];

        // Portal first, as GTK/Qt sources do: a sandboxed target that picks
        // the uri-list instead gets a host path it may not open
        // (`doublecmd/src/platform/udragdropqt.pas:169`).
        #[cfg(target_os = "linux")]
        let portal_offered = crate::portal::is_available();
        #[cfg(not(target_os = "linux"))]
        let portal_offered = false;
        if portal_offered {
            mime_types.push(formats::PORTAL_FILE_TRANSFER);
        }
        mime_types.extend([
            formats::URI_LIST,
            formats::TEXT_PLAIN_UTF8,
            formats::TEXT_PLAIN,
        ]);

        let files = if payload.has_promises() {
            Files::NotStarted
        } else {
            Files::Ready(Arc::new(payload.paths().cloned().collect()))
        };
        let session_id = payload.session_id;
        let inner = Arc::new(Inner {
            payload,
            mime_types,
            options,
            files: Mutex::new(files),
            files_ready: Condvar::new(),
            cancel: Cancel::new(),
            #[cfg(target_os = "linux")]
            portal: std::sync::OnceLock::new(),
            #[cfg(target_os = "linux")]
            portal_offered,
        });
        // Real files only: register them with the portal at once, so the key
        // is ready when a target asks.
        #[cfg(target_os = "linux")]
        if portal_offered && !inner.payload.has_promises() {
            let paths = inner.payload.paths().cloned().collect();
            inner
                .portal
                .get_or_init(|| Some(crate::portal::PendingTransfer::start(paths)));
        }
        sessions()
            .get_or_insert_with(HashMap::new)
            .insert(session_id, Arc::downgrade(&inner));
        Self { inner }
    }

    /// Finds the live drag source of this process that a drop's
    /// [`formats::SESSION`] data names. `None` when the data is malformed,
    /// comes from another process, or its drag has ended.
    pub fn from_session_data(data: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(data).ok()?;
        let (pid, session_id) = formats::parse_session(text)?;
        if pid != std::process::id() {
            return None;
        }
        let inner = sessions().as_ref()?.get(&session_id)?.upgrade()?;
        Some(Self { inner })
    }

    pub fn payload(&self) -> &DragPayload {
        &self.inner.payload
    }

    /// Offered MIME types, most preferred first.
    pub fn mime_types(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.inner.mime_types.iter().copied()
    }

    /// Encodes the data for `mime_type` without waiting: `None` if it is not
    /// offered, or (file formats) while promises are not written yet.
    ///
    /// Not available for [`formats::PORTAL_FILE_TRANSFER`], whose key may not
    /// be ready yet; [`DragSource::write`] handles it.
    pub fn encode(&self, mime_type: &str) -> Option<Vec<u8>> {
        if mime_type == formats::SESSION {
            return Some(self.session_data());
        }
        match &*lock(&self.inner.files) {
            Files::Ready(paths) => encode_files(mime_type, paths),
            Files::NotStarted | Files::Writing => None,
        }
    }

    /// Tells the source that the drag is over: `dropped` when a target took
    /// it. Without a drop, writing promises stops and their files are
    /// removed. After a drop they stay: the target may still be copying them
    /// ([`Staging::remove_stale`] removes them later).
    pub fn ended(&self, dropped: bool) {
        if dropped || !self.inner.payload.has_promises() {
            return;
        }
        self.inner.cancel.cancel();
        let mut files = lock(&self.inner.files);
        match &*files {
            Files::NotStarted => *files = Files::Ready(Arc::default()),
            // The writing thread sees the cancellation and cleans up.
            Files::Writing => {}
            Files::Ready(_) => {
                let dir = self.session_dir();
                spawn("drag-cleanup", move || remove_session_dir(&dir));
            }
        }
    }

    fn session_data(&self) -> Vec<u8> {
        formats::session(std::process::id(), self.inner.payload.session_id).into_bytes()
    }

    fn session_dir(&self) -> PathBuf {
        self.inner
            .options
            .staging
            .session_dir(self.inner.payload.session_id)
    }

    /// The files to offer, writing the promises first if no one has yet.
    /// Blocks until they are written: call it on a background thread.
    fn files_blocking(&self) -> Arc<Vec<PathBuf>> {
        let mut files = lock(&self.inner.files);
        loop {
            match &*files {
                Files::Ready(paths) => return paths.clone(),
                Files::Writing => {
                    files = self
                        .inner
                        .files_ready
                        .wait(files)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                Files::NotStarted => {
                    *files = Files::Writing;
                    let this = self.clone();
                    if !spawn("drag-promises", move || this.write_promises()) {
                        let paths = Arc::new(self.inner.payload.paths().cloned().collect());
                        *files = Files::Ready(paths);
                    }
                }
            }
        }
    }

    /// Writes the promise at `index` of the payload directly at `dest`, where
    /// the target wants it. For platforms that ask for each promised file
    /// (macOS); nothing is staged. Blocks: call it on a background thread.
    ///
    /// `dest` must not exist: what is there is never overwritten, and only
    /// our own partial file is removed after an error.
    pub fn write_promise(&self, index: usize, dest: &std::path::Path) -> std::io::Result<()> {
        use std::io::{Error, ErrorKind};
        let Some(DragItem::Promise(item)) = self.inner.payload.items.get(index) else {
            return Err(Error::new(ErrorKind::InvalidInput, "not a promised file"));
        };
        self.inner.cancel.check()?;
        if std::fs::symlink_metadata(dest).is_ok() {
            return Err(Error::new(ErrorKind::AlreadyExists, "the file exists"));
        }
        promise::write_at(item.as_ref(), dest, &self.inner.cancel)
    }

    fn write_promises(&self) {
        let promises: Vec<(usize, Arc<dyn FilePromise>)> = self
            .inner
            .payload
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| match item {
                DragItem::Promise(promise) => Some((index, promise.clone())),
                DragItem::Path(_) => None,
            })
            .collect();
        let dir = self.session_dir();
        let mut written = promise::materialise(
            &dir,
            &promises,
            &self.inner.cancel,
            self.inner.options.on_promise_event.as_ref(),
        )
        .into_iter();
        let paths: Vec<PathBuf> = if self.inner.cancel.is_cancelled() {
            remove_session_dir(&dir);
            Vec::new()
        } else {
            self.inner
                .payload
                .items
                .iter()
                .filter_map(|item| match item {
                    DragItem::Path(path) => Some(path.clone()),
                    DragItem::Promise(_) => written.next().flatten(),
                })
                .collect()
        };
        *lock(&self.inner.files) = Files::Ready(Arc::new(paths));
        self.inner.files_ready.notify_all();
    }

    /// Writes the data for `mime_type` into `sink` on a background thread, so a
    /// slow target never stalls the caller (the UI thread). Unknown formats
    /// close `sink` without writing.
    pub fn write(&self, mime_type: &str, sink: File) {
        let this = self.clone();
        let mime_type = mime_type.to_owned();
        spawn("drag-write", move || this.write_blocking(&mime_type, sink));
    }

    fn write_blocking(&self, mime_type: &str, mut sink: File) {
        let bytes = match mime_type {
            formats::SESSION => Some(self.session_data()),
            #[cfg(target_os = "linux")]
            formats::PORTAL_FILE_TRANSFER if self.inner.portal_offered => {
                let files = self.files_blocking();
                self.inner
                    .portal
                    .get_or_init(|| Some(crate::portal::PendingTransfer::start(files.to_vec())))
                    .as_ref()
                    .and_then(|portal| portal.wait_key(crate::portal::KEY_TIMEOUT))
                    .map(|key| formats::portal_key(&key))
            }
            formats::URI_LIST | formats::TEXT_PLAIN | formats::TEXT_PLAIN_UTF8 => {
                encode_files(mime_type, &self.files_blocking())
            }
            _ => None,
        };
        let Some(bytes) = bytes else {
            tracing::warn!(mime_type, "drag: no data for requested format");
            return;
        };
        match sink.write_all(&bytes) {
            Ok(()) => tracing::debug!(mime_type, len = bytes.len(), "drag: data sent"),
            // The target may close the pipe early (e.g. it only peeked).
            Err(err) => tracing::debug!(mime_type, "drag: write failed: {err}"),
        }
    }
}

fn encode_files(mime_type: &str, paths: &[PathBuf]) -> Option<Vec<u8>> {
    let text = match mime_type {
        formats::URI_LIST => formats::uri_list(paths),
        formats::TEXT_PLAIN | formats::TEXT_PLAIN_UTF8 => formats::text_plain(paths),
        _ => return None,
    };
    Some(text.into_bytes())
}

/// Runs `f` on a named thread; `false` if the thread cannot be created.
fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> bool {
    match std::thread::Builder::new().name(name.into()).spawn(f) {
        Ok(_) => true,
        Err(err) => {
            tracing::error!("drag: cannot spawn {name} thread: {err}");
            false
        }
    }
}

fn remove_session_dir(dir: &std::path::Path) {
    if let Err(err) = std::fs::remove_dir_all(dir)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(?dir, "drag: cannot remove staged files: {err}");
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(sessions) = sessions().as_mut() {
            let session_id = self.payload.session_id;
            // A new source cannot reuse the id, but only remove our own entry.
            if sessions
                .get(&session_id)
                .is_some_and(|entry| entry.strong_count() == 0)
            {
                sessions.remove(&session_id);
            }
        }
    }
}

impl std::fmt::Debug for DragSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DragSource")
            .field("payload", &self.inner.payload)
            .field("mime_types", &self.inner.mime_types)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::io::Read as _;

    use super::*;
    use crate::promise::tests::FakePromise;

    fn source() -> DragSource {
        DragSource::new(DragPayload::from_paths([
            "/tmp/a b".into(),
            "/tmp/c".into(),
        ]))
    }

    #[test]
    fn offers_session_first_and_uri_list() {
        let source = source();
        let mime_types: Vec<_> = source.mime_types().collect();
        assert_eq!(mime_types[0], formats::SESSION);
        assert!(mime_types.contains(&formats::URI_LIST));
        assert!(mime_types.contains(&formats::TEXT_PLAIN));
    }

    #[test]
    fn session_payload_names_this_process() {
        let source = source();
        let data = String::from_utf8(source.encode(formats::SESSION).unwrap()).unwrap();
        assert_eq!(
            formats::parse_session(&data),
            Some((std::process::id(), source.payload().session_id))
        );
    }

    #[test]
    fn own_session_data_finds_the_live_source() {
        let source = source();
        let data = source.encode(formats::SESSION).unwrap();
        let found = DragSource::from_session_data(&data).expect("live source");
        assert_eq!(found.payload(), source.payload());

        drop((found, source));
        assert!(DragSource::from_session_data(&data).is_none());
    }

    #[test]
    fn session_data_of_another_process_is_ignored() {
        let source = source();
        let data = formats::session(std::process::id() + 1, source.payload().session_id);
        assert!(DragSource::from_session_data(data.as_bytes()).is_none());
        assert!(DragSource::from_session_data(b"\xff garbage").is_none());
    }

    #[test]
    fn unknown_format_is_not_encoded() {
        assert_eq!(source().encode("image/png"), None);
    }

    fn promise_source(
        staging: &std::path::Path,
        items: Vec<DragItem>,
    ) -> (DragSource, Arc<Mutex<Vec<promise::PromiseEvent>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let options = DragSourceOptions {
            staging: Staging::at(staging),
            on_promise_event: Some(Arc::new(move |event| lock(&sink).push(event))),
        };
        (
            DragSource::with_options(DragPayload::new(items), options),
            events,
        )
    }

    #[cfg(unix)]
    fn read_format(source: &DragSource, mime_type: &str) -> String {
        let (mut reader, writer) = std::io::pipe().unwrap();
        source.write(mime_type, File::from(std::os::fd::OwnedFd::from(writer)));
        let mut data = String::new();
        reader.read_to_string(&mut data).unwrap();
        data
    }

    #[cfg(unix)]
    #[test]
    fn promises_are_written_once_when_a_file_format_is_read() {
        let staging = tempfile::tempdir().unwrap();
        let note = FakePromise::new("note.txt", b"virtual");
        let (source, events) = promise_source(
            staging.path(),
            vec![
                DragItem::Path("/tmp/real".into()),
                DragItem::Promise(note.clone()),
            ],
        );
        // The session format and a non-blocking encode write nothing.
        assert!(source.encode(formats::SESSION).is_some());
        assert_eq!(source.encode(formats::URI_LIST), None);
        assert_eq!(note.writes(), 0);

        let list = read_format(&source, formats::URI_LIST);
        let lines: Vec<&str> = list.split("\r\n").collect();
        assert_eq!(lines[0], "file:///tmp/real");
        let staged = url::Url::parse(lines[1]).unwrap().to_file_path().unwrap();
        assert!(staged.starts_with(staging.path()));
        assert_eq!(std::fs::read(&staged).unwrap(), b"virtual");

        // Hover and drop both read the list: still written once.
        assert_eq!(read_format(&source, formats::TEXT_PLAIN).lines().count(), 2);
        assert_eq!(note.writes(), 1);
        assert_eq!(
            lock(&events).last(),
            Some(&promise::PromiseEvent::Finished {
                written: 1,
                failed: 0
            })
        );

        // A drop keeps the files: the target may still be copying them.
        source.ended(true);
        assert!(staged.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_promise_is_left_out_of_the_list() {
        let staging = tempfile::tempdir().unwrap();
        let (source, _) = promise_source(
            staging.path(),
            vec![
                DragItem::Promise(FakePromise::failing("bad.txt")),
                DragItem::Path("/tmp/real".into()),
            ],
        );
        assert_eq!(read_format(&source, formats::URI_LIST), "file:///tmp/real");
    }

    #[test]
    fn a_promise_is_written_directly_and_never_over_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("staging");
        let items = vec![
            DragItem::Path("/tmp/real".into()),
            DragItem::Promise(FakePromise::new("a.txt", b"virtual")),
            DragItem::Promise(FakePromise::failing("bad.txt")),
        ];
        let (source, _) = promise_source(&staging, items);
        let dest = dir.path().join("a 2.txt");
        source.write_promise(1, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"virtual");
        assert!(!staging.exists());

        std::fs::write(&dest, b"mine").unwrap();
        assert!(source.write_promise(1, &dest).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"mine");

        let bad = dir.path().join("bad.txt");
        assert!(source.write_promise(0, &bad).is_err());
        assert!(source.write_promise(2, &bad).is_err());
        assert!(!bad.exists());

        source.ended(false);
        assert!(source.write_promise(1, &bad).is_err());
    }

    #[test]
    fn cancelling_before_any_request_writes_nothing() {
        let staging = tempfile::tempdir().unwrap();
        let note = FakePromise::new("note.txt", b"x");
        let (source, events) =
            promise_source(staging.path(), vec![DragItem::Promise(note.clone())]);
        source.ended(false);
        assert_eq!(&*source.files_blocking(), &Vec::<PathBuf>::new());
        assert_eq!(note.writes(), 0);
        assert!(lock(&events).is_empty());
    }

    #[test]
    fn cancelling_while_writing_removes_the_session_dir() {
        let staging = tempfile::tempdir().unwrap();
        let (source, events) = promise_source(
            staging.path(),
            vec![DragItem::Promise(FakePromise::blocking("slow.bin"))],
        );
        let reader = source.clone();
        let waiting = std::thread::spawn(move || reader.files_blocking());
        // Wait until the promise thread has started writing.
        while !lock(&events).contains(&promise::PromiseEvent::Started { count: 1 }) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        source.ended(false);
        assert!(waiting.join().unwrap().is_empty());
        assert!(!source.session_dir().exists());
        assert_eq!(
            lock(&events).last(),
            Some(&promise::PromiseEvent::Cancelled)
        );
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_after_writing_removes_the_files() {
        let staging = tempfile::tempdir().unwrap();
        let (source, _) = promise_source(
            staging.path(),
            vec![DragItem::Promise(FakePromise::new("note.txt", b"x"))],
        );
        read_format(&source, formats::URI_LIST);
        let dir = source.session_dir();
        assert!(dir.exists());
        source.ended(false);
        for _ in 0..200 {
            if !dir.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!dir.exists());
    }

    #[cfg(unix)]
    #[test]
    fn write_sends_uri_list_through_a_pipe() {
        let (mut reader, writer) = std::io::pipe().unwrap();
        source().write(
            formats::URI_LIST,
            File::from(std::os::fd::OwnedFd::from(writer)),
        );
        let mut data = String::new();
        reader.read_to_string(&mut data).unwrap();
        assert_eq!(data, "file:///tmp/a%20b\r\nfile:///tmp/c");
    }
}
