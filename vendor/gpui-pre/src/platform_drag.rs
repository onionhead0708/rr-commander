//! Outbound OS drag sessions started directly by the application.
//!
//! Added by the dblcmdr fork (see `vendor/README.md`). Unlike GPUI's built-in
//! `external_drag_payload` (which promotes an in-app drag to a platform drag
//! once the pointer leaves the window), this API starts the OS drag *at once*,
//! from inside the input handler that decided a drag begins. The platform drag
//! session is then the only drag: in-window drops arrive back as ordinary
//! platform drops.
//!
//! The data model is MIME based: the caller lists the formats it offers and is
//! asked to write the bytes for one of them only when a drop target requests
//! it. This is how Wayland (`wl_data_source`) and X11 (XDND) work. macOS drags
//! files one by one instead and can ask for a file that does not exist yet:
//! it uses [`DragSourceRequest::files`].

use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::Arc,
};

bitflags::bitflags! {
    /// The set of actions a drag source allows.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct DragActions: u8 {
        /// The target may copy the data.
        const COPY = 1 << 0;
        /// The target may move the data.
        const MOVE = 1 << 1;
        /// The target should ask the user which action to perform.
        const ASK = 1 << 2;
    }
}

/// A single drag action, as negotiated between source, target and compositor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DragAction {
    /// Copy.
    Copy,
    /// Move.
    Move,
    /// Ask the user.
    Ask,
}

/// Something that happened to a drag session started with
/// [`crate::Window::start_platform_drag`]. Events are delivered on the main
/// thread, in order. Exactly one of [`DragSourceEvent::Finished`] or
/// [`DragSourceEvent::Cancelled`] is the last event of a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DragSourceEvent {
    /// The target under the pointer accepts this MIME type (`None`: it accepts
    /// nothing). Like [`DragSourceEvent::ActionChanged`], reported only when it changes.
    TargetAccepted(Option<String>),
    /// The action that would be performed if the drop happened now.
    ActionChanged(Option<DragAction>),
    /// The user released the button over a target that accepts the drag. The
    /// target may still be reading data.
    Dropped,
    /// The target finished the drop with this action. For [`DragAction::Move`]
    /// the *target* has already moved the data; the source must not delete anything.
    Finished(Option<DragAction>),
    /// The drag was cancelled, refused or replaced by another drag.
    Cancelled,
}

/// Callback that writes the data for one MIME type into `sink` and then drops it.
///
/// It runs on the main thread. `sink` is in blocking mode; when the data may
/// not fit in a pipe buffer (~64 KiB), move it to a background thread before
/// writing, otherwise a slow reader stalls the UI.
pub type DragDataWriter = Box<dyn FnMut(&str, File) + 'static>;

/// Callback that receives [`DragSourceEvent`]s.
pub type DragEventHandler = Box<dyn FnMut(DragSourceEvent) + 'static>;

/// An image shown under the pointer for the duration of a drag.
///
/// One image pixel is shown per logical pixel of the window the drag starts in.
#[derive(Clone, PartialEq, Eq)]
pub struct DragIcon {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Straight (not premultiplied) RGBA, 8 bits per channel, row-major,
    /// `width * height * 4` bytes.
    pub rgba: Vec<u8>,
    /// The pixel of the image that sits under the pointer hotspot.
    pub hotspot: (i32, i32),
}

impl DragIcon {
    /// Whether `rgba` has the size `width` and `height` call for.
    pub fn is_valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.rgba.len() as u64 == u64::from(self.width) * u64::from(self.height) * 4
    }

    /// The pixels as premultiplied 32-bit ARGB in native byte order
    /// (Wayland `wl_shm` ARGB8888 and X11 depth-32 TrueColor images).
    pub fn to_premultiplied_argb(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.rgba.len());
        for pixel in self.rgba.chunks_exact(4) {
            let alpha = u32::from(pixel[3]);
            let premultiply = |channel: u8| (u32::from(channel) * alpha + 127) / 255;
            let argb = (alpha << 24)
                | (premultiply(pixel[0]) << 16)
                | (premultiply(pixel[1]) << 8)
                | premultiply(pixel[2]);
            out.extend_from_slice(&argb.to_ne_bytes());
        }
        out
    }
}

impl std::fmt::Debug for DragIcon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DragIcon")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("hotspot", &self.hotspot)
            .finish_non_exhaustive()
    }
}

/// One dragged file, for platforms that drag files rather than formats.
#[derive(Clone)]
pub enum DragFile {
    /// An existing file or directory, by its absolute path.
    Path(PathBuf),
    /// A file or directory that is written once a target takes it.
    Promise(DragFilePromise),
}

/// A file that does not exist yet.
#[derive(Clone)]
pub struct DragFilePromise {
    /// The file name: one path component.
    pub name: String,
    /// Whether `write` makes a directory.
    pub is_dir: bool,
    /// Writes the file or directory at the path it is given. Called on a
    /// background thread, possibly after the drag has ended. The error is
    /// what the target is told.
    pub write: Arc<dyn Fn(&Path) -> Result<(), String> + Send + Sync>,
}

impl std::fmt::Debug for DragFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Path(path) => f.debug_tuple("Path").field(path).finish(),
            Self::Promise(promise) => f.debug_tuple("Promise").field(&promise.name).finish(),
        }
    }
}

/// A request to start an outbound OS drag.
pub struct DragSourceRequest {
    /// The offered MIME types, most preferred first.
    pub mime_types: Vec<String>,
    /// The actions the target may choose from. Must not be empty.
    pub actions: DragActions,
    /// The same files one by one, for platforms that drag files (macOS). There
    /// `mime_types` only serve the app's own windows. Platforms with MIME
    /// based drags ignore it.
    pub files: Vec<DragFile>,
    /// Writes the data for a requested MIME type.
    pub write_data: DragDataWriter,
    /// Receives session events.
    pub on_event: DragEventHandler,
    /// The image shown under the pointer, if any. Without one the platform
    /// shows only the drag cursor.
    pub icon: Option<DragIcon>,
    /// Whether the app's own windows read the file list (`text/uri-list`)
    /// when this drag is over them. When `false`, their `FileDropEvent`s for
    /// this drag carry no paths, and the app identifies what is dragged from
    /// the formats it asked for with `Window::set_platform_drop_formats`. For
    /// drags whose file list is expensive to produce (files created on
    /// demand), which the app can handle in memory.
    pub self_drop_reads_file_list: bool,
}

impl std::fmt::Debug for DragSourceRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DragSourceRequest")
            .field("mime_types", &self.mime_types)
            .field("files", &self.files)
            .field("actions", &self.actions)
            .field("icon", &self.icon)
            .field("self_drop_reads_file_list", &self.self_drop_reads_file_list)
            .finish_non_exhaustive()
    }
}

/// Why a platform drag could not be started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartDragError {
    /// The platform (or this backend) does not implement outbound drags yet.
    Unsupported,
    /// The request offers no MIME types or allows no actions.
    EmptyRequest,
    /// No pointer button press is known to start the drag from. On Wayland a
    /// drag must carry the serial of the press that started it.
    NoInputEvent,
    /// The platform refused to start the drag.
    Platform(String),
}

impl std::fmt::Display for StartDragError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => f.write_str("outbound drag is not supported on this platform"),
            Self::EmptyRequest => f.write_str("drag request offers no data or no actions"),
            Self::NoInputEvent => f.write_str("no pointer press to start the drag from"),
            Self::Platform(message) => write!(f, "platform refused the drag: {message}"),
        }
    }
}

impl std::error::Error for StartDragError {}

/// Data of an inbound platform drag in formats beyond the file list.
///
/// A window declares the extra MIME types it wants with
/// [`crate::Window::set_platform_drop_formats`]. When a platform drag enters
/// the window and offers some of them, the platform reads them together with
/// the file list, before the drag is reported as entered. Use
/// [`crate::Window::platform_drop_data`] while the drag is over the window,
/// including from the drop handler, to get them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlatformDropData {
    formats: Vec<(String, Vec<u8>)>,
}

impl PlatformDropData {
    /// Records the bytes read for `mime_type`, replacing earlier data for it.
    pub fn insert(&mut self, mime_type: impl Into<String>, data: Vec<u8>) {
        let mime_type = mime_type.into();
        self.formats.retain(|(existing, _)| *existing != mime_type);
        self.formats.push((mime_type, data));
    }

    /// The bytes read for `mime_type`, if the drag offered it.
    pub fn get(&self, mime_type: &str) -> Option<&[u8]> {
        self.formats
            .iter()
            .find(|(existing, _)| existing == mime_type)
            .map(|(_, data)| data.as_slice())
    }

    /// Whether no extra format was read.
    pub fn is_empty(&self) -> bool {
        self.formats.is_empty()
    }

    /// The MIME types that were read.
    pub fn mime_types(&self) -> impl Iterator<Item = &str> {
        self.formats.iter().map(|(mime_type, _)| mime_type.as_str())
    }
}
