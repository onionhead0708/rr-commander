//! Outbound drag sessions started with `Window::start_platform_drag`.
//!
//! Added by the dblcmdr fork (see `vendor/README.md`). This is a child module
//! of `client` so it can reach the client state without widening visibility.
//!
//! Protocol notes (wayland.xml, `wl_data_device_manager` v3):
//! - `start_drag` must carry the serial of the *button press* that started the
//!   drag, or the compositor silently ignores the request.
//! - `set_actions` must be called before `start_drag`.
//! - The session ends with exactly one of `dnd_finished` or `cancelled`; the
//!   source is destroyed afterwards.
//! - The drag icon is a plain `wl_surface` with an shm buffer. Its offset from
//!   the pointer hotspot is set by `attach(x, y)` before `wl_surface` v5 and by
//!   `wl_surface.offset` from v5 on (where a non-zero `attach` offset is a
//!   protocol error).
//!
//! The inbound side lives here too: reading the extra formats a window asked
//! for with `Window::set_platform_drop_formats`.

use std::{
    ffi::CStr,
    fs::File,
    io::Write as _,
    os::fd::{AsFd as _, AsRawFd as _, FromRawFd as _, OwnedFd},
};

use filedescriptor::{FileDescriptor, Pipe};
use gpui::{
    DragAction, DragActions, DragDataWriter, DragEventHandler, DragIcon, DragSourceEvent,
    DragSourceRequest, FileDropEvent, PlatformDropData, PlatformInput, StartDragError,
};
use wayland_backend::protocol::WEnum;
use wayland_client::Proxy as _;
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_data_device_manager::DndAction, wl_data_offer::WlDataOffer,
    wl_data_source::WlDataSource, wl_shm, wl_shm_pool::WlShmPool, wl_surface::WlSurface,
};

use super::{DataSourceKind, Globals, SerialKind, WaylandClientStatePtr, get_window};
use crate::linux::{
    PIPE_READ_TIMEOUT, read_fd_with_timeout, wayland::clipboard::DataOffer,
    wayland::window::WaylandWindowStatePtr,
};

pub(crate) struct PlatformDrag {
    source: WlDataSource,
    window: WaylandWindowStatePtr,
    write_data: DragDataWriter,
    on_event: DragEventHandler,
    /// The last action announced by the compositor (`wl_data_source.action`).
    last_action: Option<DragAction>,
    /// The last accepted MIME type reported. GTK targets repeat `accept` on
    /// every motion; only changes are reported.
    last_target: Option<Option<String>>,
    icon: Option<IconSurface>,
    self_drop_reads_file_list: bool,
}

impl PlatformDrag {
    /// Whether our own windows read the file list of this drag.
    pub(super) fn self_drop_reads_file_list(&self) -> bool {
        self.self_drop_reads_file_list
    }
}

impl PlatformDrag {
    fn destroy(self) {
        self.source.destroy();
        if let Some(icon) = self.icon {
            icon.destroy();
        }
    }
}

/// The surface the compositor moves with the pointer during the drag.
struct IconSurface {
    surface: WlSurface,
    buffer: WlBuffer,
    pool: WlShmPool,
}

impl IconSurface {
    fn new(globals: &Globals, icon: &DragIcon) -> std::io::Result<Self> {
        let pixels = icon.to_premultiplied_argb();
        let size = i32::try_from(pixels.len())
            .map_err(|_| std::io::Error::other("drag icon too large"))?;
        let (width, height) = (icon.width as i32, icon.height as i32);
        let mut file = memfd(c"gpui-drag-icon")?;
        file.write_all(&pixels)?;

        let qh = &globals.qh;
        let pool = globals.shm.create_pool(file.as_fd(), size, qh, ());
        let buffer = pool.create_buffer(
            0,
            width,
            height,
            width * 4,
            wl_shm::Format::Argb8888,
            qh,
            (),
        );
        let surface = globals.compositor.create_surface(qh, ());
        let (dx, dy) = (-icon.hotspot.0, -icon.hotspot.1);
        if surface.version() >= 5 {
            surface.attach(Some(&buffer), 0, 0);
            surface.offset(dx, dy);
        } else {
            surface.attach(Some(&buffer), dx, dy);
        }
        surface.damage_buffer(0, 0, width, height);
        surface.commit();
        Ok(Self {
            surface,
            buffer,
            pool,
        })
    }

    fn destroy(self) {
        self.surface.destroy();
        self.buffer.destroy();
        self.pool.destroy();
    }
}

/// An anonymous shared-memory file for an shm pool.
fn memfd(name: &CStr) -> std::io::Result<File> {
    // SAFETY: `name` is a valid NUL-terminated string; the returned descriptor
    // is checked and then owned by the `File`.
    unsafe {
        let fd = libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(File::from_raw_fd(fd))
    }
}

/// Asks the drag offer for the extra formats `wanted` that it offers, and
/// returns the read ends of the pipes. Called on drag enter.
pub(super) fn receive_drop_formats(
    data_offers: &[DataOffer<WlDataOffer>],
    offer: &WlDataOffer,
    wanted: &[String],
) -> Vec<(String, FileDescriptor)> {
    if wanted.is_empty() {
        return Vec::new();
    }
    let Some(offered) = data_offers
        .iter()
        .find(|known| known.inner.id() == offer.id())
        .map(|known| known.mime_types())
    else {
        return Vec::new();
    };
    wanted
        .iter()
        .filter(|mime_type| offered.contains(mime_type))
        .filter_map(|mime_type| {
            let pipe = Pipe::new().ok()?;
            offer.receive(mime_type.clone(), pipe.write.as_fd());
            Some((mime_type.clone(), pipe.read))
        })
        .collect()
}

/// Reads the pipes from [`receive_drop_formats`]. Blocks: run it off the main thread.
pub(super) fn read_drop_formats(fds: Vec<(String, FileDescriptor)>) -> PlatformDropData {
    let mut data = PlatformDropData::default();
    for (mime_type, fd) in fds {
        match read_fd_with_timeout(fd, PIPE_READ_TIMEOUT) {
            Ok(bytes) => data.insert(mime_type, bytes),
            Err(err) => log::warn!("drag and drop: cannot read {mime_type}: {err:?}"),
        }
    }
    data
}

impl WaylandClientStatePtr {
    pub fn start_platform_drag(
        &self,
        surface: &WlSurface,
        request: DragSourceRequest,
    ) -> Result<(), StartDragError> {
        let client = self.get_client();
        let mut state = client.borrow_mut();

        let Some(window) = get_window(&mut state, &surface.id()) else {
            return Err(StartDragError::Platform("unknown surface".into()));
        };
        let (Some(manager), Some(data_device)) = (
            state.globals.data_device_manager.clone(),
            state.data_device.clone(),
        ) else {
            return Err(StartDragError::Unsupported);
        };
        let serial = state.serial_tracker.get(SerialKind::MousePress).as_raw();
        if serial == 0 {
            return Err(StartDragError::NoInputEvent);
        }

        let source = manager.create_data_source(&state.globals.qh, DataSourceKind::PlatformDrag);
        for mime_type in &request.mime_types {
            source.offer(mime_type.clone());
        }
        source.set_actions(to_dnd_actions(request.actions));
        let icon = request
            .icon
            .as_ref()
            .filter(|icon| icon.is_valid())
            .and_then(|icon| match IconSurface::new(&state.globals, icon) {
                Ok(icon) => Some(icon),
                Err(err) => {
                    log::warn!("platform drag: no drag icon: {err}");
                    None
                }
            });
        data_device.start_drag(
            Some(&source),
            surface,
            icon.as_ref().map(|icon| &icon.surface),
            serial,
        );
        log::debug!(
            "platform drag started: serial={serial}, mime_types={:?}",
            request.mime_types
        );

        let previous = state.platform_drag.replace(PlatformDrag {
            source,
            window,
            write_data: request.write_data,
            on_event: request.on_event,
            last_action: None,
            last_target: None,
            icon,
            self_drop_reads_file_list: request.self_drop_reads_file_list,
        });
        drop(state);
        if let Some(previous) = previous {
            let mut on_event = previous.on_event;
            previous.source.destroy();
            if let Some(icon) = previous.icon {
                icon.destroy();
            }
            on_event(DragSourceEvent::Cancelled);
        }
        Ok(())
    }
}

/// Handles an event for a source created with [`DataSourceKind::PlatformDrag`].
pub(super) fn handle_source_event(
    this: &WaylandClientStatePtr,
    data_source: &WlDataSource,
    event: wayland_client::protocol::wl_data_source::Event,
) {
    use wayland_client::protocol::wl_data_source::Event;

    let client = this.get_client();
    let mut state = client.borrow_mut();
    let is_current = state
        .platform_drag
        .as_ref()
        .is_some_and(|drag| drag.source == *data_source);
    if !is_current {
        // A stale source, e.g. one replaced by a newer drag.
        if matches!(
            event,
            Event::Send { .. } | Event::Cancelled | Event::DndFinished
        ) {
            data_source.destroy();
        }
        return;
    }
    let mut drag = state.platform_drag.take().expect("checked above");
    // Run callbacks without holding the client borrow: they may call back into GPUI.
    drop(state);

    let mut ended = false;
    match event {
        Event::Target { mime_type } => {
            if drag.last_target.as_ref() != Some(&mime_type) {
                drag.last_target = Some(mime_type.clone());
                (drag.on_event)(DragSourceEvent::TargetAccepted(mime_type));
            }
        }
        Event::Send { mime_type, fd } => match into_blocking_file(fd) {
            Ok(file) => (drag.write_data)(&mime_type, file),
            Err(err) => log::error!("platform drag: cannot prepare fd for {mime_type}: {err}"),
        },
        Event::Action { dnd_action } => {
            let action = from_dnd_action(dnd_action);
            if action != drag.last_action {
                drag.last_action = action;
                (drag.on_event)(DragSourceEvent::ActionChanged(action));
            }
        }
        Event::DndDropPerformed => (drag.on_event)(DragSourceEvent::Dropped),
        Event::DndFinished => {
            // The last `action` event names the action the target performed.
            (drag.on_event)(DragSourceEvent::Finished(drag.last_action));
            ended = true;
        }
        Event::Cancelled => {
            (drag.on_event)(DragSourceEvent::Cancelled);
            ended = true;
        }
        _ => {}
    }

    if ended {
        let window = drag.window.clone();
        drag.destroy();
        // The compositor held the pointer grab, so the window never saw the
        // button release. Reset GPUI's drag/pointer state.
        window.handle_input(PlatformInput::FileDrop(FileDropEvent::Ended));
        return;
    }
    let mut state = client.borrow_mut();
    if state.platform_drag.is_none() {
        state.platform_drag = Some(drag);
    } else {
        // A callback started a new drag; this one is over.
        drop(state);
        let mut on_event = std::mem::replace(&mut drag.on_event, Box::new(|_| {}));
        drag.destroy();
        on_event(DragSourceEvent::Cancelled);
    }
}

fn to_dnd_actions(actions: DragActions) -> DndAction {
    let mut result = DndAction::empty();
    if actions.contains(DragActions::COPY) {
        result |= DndAction::Copy;
    }
    if actions.contains(DragActions::MOVE) {
        result |= DndAction::Move;
    }
    if actions.contains(DragActions::ASK) {
        result |= DndAction::Ask;
    }
    result
}

fn from_dnd_action(action: WEnum<DndAction>) -> Option<DragAction> {
    let WEnum::Value(action) = action else {
        return None;
    };
    if action.contains(DndAction::Ask) {
        Some(DragAction::Ask)
    } else if action.contains(DndAction::Move) {
        Some(DragAction::Move)
    } else if action.contains(DndAction::Copy) {
        Some(DragAction::Copy)
    } else {
        None
    }
}

/// The receiving client creates the pipe and may have made our end non-blocking.
fn into_blocking_file(fd: OwnedFd) -> std::io::Result<File> {
    let raw = fd.as_raw_fd();
    // SAFETY: `raw` is a valid descriptor owned by `fd` for the duration of these calls.
    unsafe {
        let flags = libc::fcntl(raw, libc::F_GETFL);
        if flags < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if flags & libc::O_NONBLOCK != 0
            && libc::fcntl(raw, libc::F_SETFL, flags & !libc::O_NONBLOCK) < 0
        {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(File::from(fd))
}
