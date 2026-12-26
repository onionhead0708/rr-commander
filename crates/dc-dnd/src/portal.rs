// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! `org.freedesktop.portal.FileTransfer`: lets sandboxed (Flatpak) targets
//! receive dragged files.
//!
//! Behaviour follows `doublecmd/src/platform/unix/ufiletransferportal.pas`:
//! files are added as `O_PATH` descriptors in batches of 16, the transfer is
//! read-only and auto-stops, and the previous transfer is stopped when a new
//! one starts. Unlike upstream, nothing here blocks the caller: the drag must
//! start synchronously, so registration runs on a thread and the key is
//! written to the target once it is ready.

use std::{
    fs::File,
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

use ashpd::documents::file_transfer::{AddFilesOptions, FileTransfer, StartTransferOptions};

/// The session bus limits how many descriptors fit in one message
/// (`ufiletransferportal.pas:83`).
const MAX_FILES_PER_MESSAGE: usize = 16;

/// How long a target waits for the key before it gets nothing.
pub const KEY_TIMEOUT: Duration = Duration::from_secs(2);

const UNKNOWN: u8 = 0;
const AVAILABLE: u8 = 1;
const UNAVAILABLE: u8 = 2;
static STATE: AtomicU8 = AtomicU8::new(UNKNOWN);
static LAST_KEY: Mutex<Option<String>> = Mutex::new(None);

/// Checks in the background whether the portal works. Call once at startup.
pub fn probe_in_background() {
    std::thread::Builder::new()
        .name("portal-probe".into())
        .spawn(|| {
            let ok = futures::executor::block_on(probe());
            STATE.store(if ok { AVAILABLE } else { UNAVAILABLE }, Ordering::Release);
            tracing::info!(available = ok, "file transfer portal probed");
        })
        .ok();
}

/// Whether [`probe_in_background`] found a working portal.
///
/// The portal format is offered only then: a sandboxed target that takes the
/// portal format and then fails gets nothing at all.
pub fn is_available() -> bool {
    STATE.load(Ordering::Acquire) == AVAILABLE
}

async fn probe() -> bool {
    let Ok(portal) = FileTransfer::new().await else {
        return false;
    };
    match portal.start_transfer(StartTransferOptions::default()).await {
        Ok(key) => {
            portal.stop_transfer(&key).await.ok();
            true
        }
        Err(err) => {
            tracing::debug!("file transfer portal unavailable: {err}");
            false
        }
    }
}

/// A transfer being registered on a background thread.
#[derive(Clone)]
pub struct PendingTransfer {
    key: Arc<(Mutex<Option<Option<String>>>, Condvar)>,
}

impl PendingTransfer {
    /// Starts registering `paths` with the portal.
    pub fn start(paths: Vec<PathBuf>) -> Self {
        let this = Self {
            key: Arc::new((Mutex::new(None), Condvar::new())),
        };
        let shared = this.key.clone();
        let spawned = std::thread::Builder::new()
            .name("portal-transfer".into())
            .spawn(move || {
                let key = futures::executor::block_on(register(paths));
                let (lock, ready) = &*shared;
                *lock.lock().unwrap_or_else(|e| e.into_inner()) = Some(key);
                ready.notify_all();
            });
        if spawned.is_err() {
            *this.key.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(None);
        }
        this
    }

    /// Waits up to `timeout` for the transfer key; `None` if registration
    /// failed or took too long.
    pub fn wait_key(&self, timeout: Duration) -> Option<String> {
        let deadline = Instant::now() + timeout;
        let (lock, ready) = &*self.key;
        let mut key = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(key) = key.as_ref() {
                return key.clone();
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            key = ready
                .wait_timeout(key, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

async fn register(paths: Vec<PathBuf>) -> Option<String> {
    let portal = FileTransfer::new()
        .await
        .inspect_err(|err| tracing::warn!("file transfer portal: {err}"))
        .ok()?;

    // Stop the previous transfer here rather than when its drag ended, so a
    // target that retrieves files only after accepting the drop still can.
    let previous = LAST_KEY.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(previous) = previous {
        portal.stop_transfer(&previous).await.ok();
    }

    let options = StartTransferOptions::default()
        .set_writeable(false)
        .set_auto_stop(true);
    let key = portal
        .start_transfer(options)
        .await
        .inspect_err(|err| tracing::warn!("file transfer portal: StartTransfer: {err}"))
        .ok()?;

    let mut added = 0;
    for batch in paths.chunks(MAX_FILES_PER_MESSAGE) {
        let files: Vec<File> = batch
            .iter()
            .map(PathBuf::as_path)
            .filter_map(open_path)
            .collect();
        if files.is_empty() {
            continue;
        }
        if let Err(err) = portal
            .add_files(&key, &files, AddFilesOptions::default())
            .await
        {
            tracing::warn!("file transfer portal: AddFiles: {err}");
            portal.stop_transfer(&key).await.ok();
            return None;
        }
        added += files.len();
    }
    if added == 0 {
        portal.stop_transfer(&key).await.ok();
        return None;
    }
    *LAST_KEY.lock().unwrap_or_else(|e| e.into_inner()) = Some(key.clone());
    Some(key)
}

/// Opens a path descriptor: the portal needs no read permission on the file.
fn open_path(path: &Path) -> Option<File> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
        .open(path)
        .inspect_err(|err| tracing::debug!(?path, "portal: cannot open: {err}"))
        .ok()
}
