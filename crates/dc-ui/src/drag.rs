// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Drag and drop of panel entries (PLAN.md §5). Every drag is an OS drag
//! started in the mouse handler; archive entries are file promises. Drops
//! from our own process are recognised by the session format and done as
//! ordinary operations from the source location, never through the
//! promise files.

use std::{
    collections::HashMap,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use dc_dnd::{Cancel, DragItem, DragPayload, DragSource, FilePromise, Staging, formats};
use gpui::{
    DragActions, DragFile, DragFilePromise, DragIcon, DragSourceEvent, DragSourceRequest,
    ExternalPaths, Modifiers, MouseButton, Window,
};

use crate::git_tree::GitPromise;
use crate::location::Location;

/// Pointer travel (logical pixels) before a press becomes a drag.
pub const DRAG_THRESHOLD: f32 = 4.0;

/// Staged promise files older than this are removed at start-up.
const STAGING_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// What one of our drags carries besides the OS formats.
#[derive(Clone, Debug)]
pub struct DragInfo {
    /// Where the entries are.
    pub source: Location,
    /// Their names in `source`.
    pub names: Vec<OsString>,
    /// The button that started it (right: ask on drop).
    pub button: MouseButton,
}

fn sessions() -> &'static Mutex<HashMap<uuid::Uuid, DragInfo>> {
    static SESSIONS: OnceLock<Mutex<HashMap<uuid::Uuid, DragInfo>>> = OnceLock::new();
    SESSIONS.get_or_init(Mutex::default)
}

/// Process start-up: probe the file transfer portal, clear old staging.
pub fn init() {
    #[cfg(target_os = "linux")]
    dc_dnd::portal::probe_in_background();
    std::thread::spawn(|| {
        let staging = Staging::default_location();
        match staging.remove_stale(STAGING_MAX_AGE) {
            Ok(0) => {}
            Ok(removed) => tracing::info!(removed, "removed stale staged drag files"),
            Err(err) => tracing::warn!(root = ?staging.root(), "staged drag files: {err}"),
        }
    });
}

/// The formats a window reads on drops beyond the file list.
pub fn drop_formats() -> Vec<String> {
    vec![formats::SESSION.to_owned()]
}

/// An archive entry, written when a target asks for it.
struct ArchivePromise {
    archive: PathBuf,
    /// Path inside the archive.
    path: String,
    name: String,
    is_dir: bool,
    size: u64,
}

impl FilePromise for ArchivePromise {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_dir(&self) -> bool {
        self.is_dir
    }

    fn size_hint(&self) -> Option<u64> {
        (!self.is_dir).then_some(self.size)
    }

    fn write_to(&self, dest: &Path, cancel: &Cancel) -> io::Result<()> {
        crate::archives::extract_entry(&self.archive, &self.path, dest, &|| cancel.is_cancelled())
    }
}

/// An entry of a server or plugin, downloaded when a target asks for it.
struct RemotePromise {
    place: RemotePlace,
    path: PathBuf,
    name: String,
    is_dir: bool,
    size: u64,
}

enum RemotePlace {
    Server(dc_vfs_net::Server),
    Plugin(dc_plugins::wfx::WfxSession),
}

impl FilePromise for RemotePromise {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_dir(&self) -> bool {
        self.is_dir
    }

    fn size_hint(&self) -> Option<u64> {
        // Plugins list 0 when they do not know.
        let unknown = self.size == 0 && matches!(self.place, RemotePlace::Plugin(_));
        (!self.is_dir && !unknown).then_some(self.size)
    }

    fn write_to(&self, dest: &Path, cancel: &Cancel) -> io::Result<()> {
        let control = dc_core::Control::new();
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            // The download waits inside the network or plugin code, which
            // knows only its own control.
            scope.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::Acquire) {
                    if cancel.is_cancelled() {
                        control.cancel();
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            });
            let result = match &self.place {
                RemotePlace::Server(server) => {
                    let network = dc_vfs_net::Network::global();
                    dc_vfs_net::download(network, server, &self.path, dest, &control)
                }
                RemotePlace::Plugin(session) => {
                    dc_plugins::wfx::download_file(session, &self.path, dest, &control)
                }
            };
            done.store(true, std::sync::atomic::Ordering::Release);
            result
        })
    }
}

/// One entry to drag.
pub struct DragEntry {
    pub name: OsString,
    pub is_dir: bool,
    pub size: u64,
}

fn remote_items(
    dir: &Path,
    entries: &[DragEntry],
    place: impl Fn() -> RemotePlace,
) -> Vec<DragItem> {
    let item = |e: &DragEntry| {
        // A flat view's names are paths.
        let name = Path::new(&e.name).file_name().unwrap_or(&e.name);
        DragItem::Promise(Arc::new(RemotePromise {
            place: place(),
            path: dir.join(&e.name),
            name: name.to_string_lossy().into_owned(),
            is_dir: e.is_dir,
            size: e.size,
        }))
    };
    entries.iter().map(item).collect()
}

/// `entries` of `location` as drags carry them.
fn items(location: &Location, entries: &[DragEntry]) -> Result<Vec<DragItem>, String> {
    Ok(match location {
        Location::Local(dir) => entries
            .iter()
            .map(|e| DragItem::Path(dir.join(&e.name)))
            .collect(),
        Location::Archive { archive, inner } => {
            let base = dc_vfs_archive::source::inner_path(inner);
            entries
                .iter()
                .map(|e| {
                    let name = e.name.to_string_lossy().into_owned();
                    DragItem::Promise(Arc::new(ArchivePromise {
                        archive: archive.clone(),
                        path: dc_vfs_archive::index::join(&base, &name),
                        name,
                        is_dir: e.is_dir,
                        size: e.size,
                    }))
                })
                .collect()
        }
        Location::Remote { server, path } => {
            remote_items(path, entries, || RemotePlace::Server(server.clone()))
        }
        Location::Git { version, path } => entries
            .iter()
            .map(|e| {
                let name = Path::new(&e.name).file_name().unwrap_or(&e.name);
                DragItem::Promise(Arc::new(GitPromise {
                    version: version.clone(),
                    path: path.join(&e.name),
                    name: name.to_string_lossy().into_owned(),
                    is_dir: e.is_dir,
                }))
            })
            .collect(),
        Location::Plugin { name, path } => {
            // As with archives, nobody is asked anything during a drag.
            let session =
                crate::file_systems::session(name)?.with_prompts(Arc::new(dc_plugins::NoPrompts));
            remote_items(path, entries, || RemotePlace::Plugin(session.clone()))
        }
    })
}

/// What writes `entry` of `location`, which must not be a local folder.
pub fn promise(location: &Location, entry: &DragEntry) -> Result<Arc<dyn FilePromise>, String> {
    match items(location, std::slice::from_ref(entry))?.pop() {
        Some(DragItem::Promise(promise)) => Ok(promise),
        _ => Err("not a file that has to be copied".into()),
    }
}

/// The files of `source` one by one, for platforms that drag files (macOS).
fn files(source: &DragSource) -> Vec<DragFile> {
    let file = |(index, item): (usize, &DragItem)| match item {
        DragItem::Path(path) => Some(DragFile::Path(path.clone())),
        DragItem::Promise(promise) => {
            // The target makes a path of the name.
            if let Err(err) = dc_dnd::promise::checked_file_name(promise.name()) {
                tracing::warn!("drag: {err}");
                return None;
            }
            let source = source.clone();
            Some(DragFile::Promise(DragFilePromise {
                name: promise.name().to_owned(),
                is_dir: promise.is_dir(),
                write: Arc::new(move |dest| {
                    source
                        .write_promise(index, dest)
                        .map_err(|err| err.to_string())
                }),
            }))
        }
    };
    let items = source.payload().items.iter().enumerate();
    items.filter_map(file).collect()
}

/// Starts an OS drag of `entries` of `location`. Call it from the mouse
/// handler that crossed the threshold.
pub fn start(
    window: &mut Window,
    location: &Location,
    entries: &[DragEntry],
    button: MouseButton,
) -> Result<(), String> {
    let Some(first) = entries.first() else {
        return Err("nothing to drag".into());
    };
    let items = items(location, entries)?;
    let source = DragSource::new(DragPayload::new(items));
    let session_id = source.payload().session_id;
    let image = dc_dnd::icon::render(entries.len(), first.is_dir);
    let icon = DragIcon {
        width: image.width,
        height: image.height,
        rgba: image.rgba,
        hotspot: image.hotspot,
    };
    // Virtual entries can only be copied out; the right button asks.
    let mut actions = match location {
        Location::Local(_) => DragActions::COPY | DragActions::MOVE,
        _ => DragActions::COPY,
    };
    if button == MouseButton::Right {
        actions |= DragActions::ASK;
    }
    let writer = source.clone();
    let ender = source.clone();
    let request = DragSourceRequest {
        mime_types: source.mime_types().map(str::to_owned).collect(),
        actions,
        files: files(&source),
        write_data: Box::new(move |mime_type, sink| writer.write(mime_type, sink)),
        on_event: Box::new(move |event| {
            tracing::debug!(?event, "drag");
            let ended = match event {
                DragSourceEvent::Finished(_) => Some(true),
                DragSourceEvent::Cancelled => Some(false),
                _ => None,
            };
            if let Some(dropped) = ended {
                ender.ended(dropped);
                if let Ok(mut sessions) = sessions().lock() {
                    sessions.remove(&session_id);
                }
            }
        }),
        icon: Some(icon),
        // Our own windows take the drag from the session format: reading the
        // file list would write the promises for nothing.
        self_drop_reads_file_list: false,
    };
    if let Ok(mut sessions) = sessions().lock() {
        sessions.insert(
            session_id,
            DragInfo {
                source: location.clone(),
                names: entries.iter().map(|e| e.name.clone()).collect(),
                button,
            },
        );
    }
    window.start_platform_drag(request).map_err(|err| {
        if let Ok(mut sessions) = sessions().lock() {
            sessions.remove(&session_id);
        }
        err.to_string()
    })
}

/// What was dropped.
#[derive(Clone, Debug)]
pub enum Dropped {
    /// One of our drags.
    Own(DragInfo),
    /// Files from another program.
    External(Vec<PathBuf>),
}

/// Reads a drop on `window`.
pub fn read_drop(window: &Window, paths: &ExternalPaths) -> Dropped {
    let own = window
        .platform_drop_data()
        .and_then(|data| data.get(formats::SESSION).map(<[u8]>::to_vec))
        .and_then(|data| DragSource::from_session_data(&data))
        .and_then(|source| {
            sessions()
                .lock()
                .ok()?
                .get(&source.payload().session_id)
                .cloned()
        });
    match own {
        Some(info) => Dropped::Own(info),
        None => Dropped::External(paths.paths().to_vec()),
    }
}

/// What a drop does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Copy,
    Move,
    Ask,
    Link,
    Nothing,
}

/// Upstream `GetDropEffectByKey` (`doublecmd/src/platform/udragdropex.pas:499`):
/// no key gives the default (copy when `drop_copies`), Shift or Ctrl the
/// other one, Alt asks, Ctrl+Shift links; a right-button drag asks.
pub fn effect(modifiers: &Modifiers, button: MouseButton, drop_copies: bool) -> Effect {
    if button == MouseButton::Right {
        return Effect::Ask;
    }
    let (default, other) = if drop_copies {
        (Effect::Copy, Effect::Move)
    } else {
        (Effect::Move, Effect::Copy)
    };
    match (modifiers.secondary(), modifiers.shift, modifiers.alt) {
        (false, false, false) => default,
        (true, false, false) | (false, true, false) => other,
        (false, false, true) => Effect::Ask,
        (true, true, false) => Effect::Link,
        _ => Effect::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Named(&'static str);

    impl FilePromise for Named {
        fn name(&self) -> &str {
            self.0
        }

        fn is_dir(&self) -> bool {
            false
        }

        fn write_to(&self, dest: &Path, _cancel: &Cancel) -> io::Result<()> {
            std::fs::write(dest, self.0)
        }
    }

    #[test]
    fn promised_files_are_written_where_the_target_wants_them() {
        let dir = tempfile::tempdir().unwrap();
        let source = DragSource::new(DragPayload::new([
            DragItem::Path("/tmp/real".into()),
            DragItem::Promise(Arc::new(Named("../evil"))),
            DragItem::Promise(Arc::new(Named("b.txt"))),
        ]));
        let files = files(&source);
        // The unsafe name is left out; the others keep their own content.
        let [DragFile::Path(path), DragFile::Promise(promise)] = &files[..] else {
            panic!("{files:?}");
        };
        assert_eq!(path, Path::new("/tmp/real"));
        assert_eq!(promise.name, "b.txt");
        let dest = dir.path().join("b 2.txt");
        (promise.write)(&dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"b.txt");
    }

    #[test]
    fn effects_follow_upstream() {
        let m = |control, shift, alt| Modifiers {
            control,
            shift,
            alt,
            ..Modifiers::default()
        };
        let left = MouseButton::Left;
        assert_eq!(effect(&m(false, false, false), left, true), Effect::Copy);
        assert_eq!(effect(&m(false, true, false), left, true), Effect::Move);
        assert_eq!(effect(&m(true, false, false), left, true), Effect::Move);
        assert_eq!(effect(&m(false, false, true), left, true), Effect::Ask);
        assert_eq!(effect(&m(true, true, false), left, true), Effect::Link);
        assert_eq!(effect(&m(true, true, true), left, true), Effect::Nothing);
        assert_eq!(
            effect(&m(false, false, false), MouseButton::Right, true),
            Effect::Ask
        );
        assert_eq!(effect(&m(false, false, false), left, false), Effect::Move);
        assert_eq!(effect(&m(false, true, false), left, false), Effect::Copy);
    }
}
