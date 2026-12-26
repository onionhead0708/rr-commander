//! Outbound drag sessions started with `Window::start_platform_drag`: an XDND
//! source (<https://freedesktop.org/wiki/Specifications/XDND/>, version 5).
//!
//! Added by the dblcmdr fork (see `vendor/README.md`). This is a child module
//! of `client` so it can reach the client state without widening visibility.
//!
//! How a session runs:
//! - Start: own `XdndSelection` (with the time of the last pointer event, so
//!   conversions stamped with later event times are valid), publish the MIME
//!   types in `XdndTypeList`, grab the pointer and the keyboard, and show the
//!   icon in an override-redirect window.
//! - Motion: find the window under the pointer that has `XdndAware` (honouring
//!   `XdndProxy`), send `XdndLeave`/`XdndEnter` when it changes, then
//!   `XdndPosition` with the proposed action. At most one `XdndPosition` is in
//!   flight: newer positions wait for the target's `XdndStatus`.
//! - Release: `XdndDrop` if the target accepted, otherwise `XdndLeave` and a
//!   cancel. The session ends with the target's `XdndFinished` (or a timeout).
//! - Data: `SelectionRequest`s for `XdndSelection` call the writer with a
//!   pipe, read the pipe on a background thread and answer with the property
//!   once the data is complete. Data above the maximum request size would need
//!   the INCR protocol, which is not implemented: such requests are refused.
//! - Esc cancels; Shift proposes move, Ctrl copy (as GTK and Qt).
//!
//! Events are intercepted before GPUI's own handling while a session is
//! active, so the window sees neither the grabbed pointer nor the keys. When
//! the session ends the window gets `FileDropEvent::Ended`, as on Wayland,
//! because it never saw the button release.

use std::{
    fs::File,
    os::fd::{FromRawFd as _, IntoRawFd as _},
    rc::Rc,
    time::{Duration, Instant},
};

use filedescriptor::Pipe;
use gpui::{
    CursorStyle, DragAction, DragActions, DragDataWriter, DragEventHandler, DragIcon,
    DragSourceEvent, DragSourceRequest, FileDropEvent, PlatformInput, StartDragError,
};
use gpui_util::ResultExt as _;
use x11rb::{
    connection::{Connection as _, RequestConnection as _},
    protocol::{
        Event,
        shape::{self, ConnectionExt as _},
        xinput::{self, ConnectionExt as _},
        xproto::{
            self, Atom, AtomEnum, ClientMessageEvent, ColormapAlloc, ConfigureWindowAux,
            ConnectionExt as _, CreateGCAux, CreateWindowAux, EventMask, GrabMode, GrabStatus,
            ImageFormat, KeyButMask, MapState, PropMode, SELECTION_NOTIFY_EVENT,
            SelectionNotifyEvent, SelectionRequestEvent, StackMode, Timestamp, VisualClass, Window,
            WindowClass,
        },
    },
    wrapper::ConnectionExt as _,
    xcb_ffi::XCBConnection,
};

use super::{X11Client, X11WindowStatePtr, XcbAtoms};
use crate::linux::{PIPE_READ_TIMEOUT, read_fd_with_timeout};

/// The XDND version we speak.
const XDND_VERSION: u32 = 5;
/// The oldest target version we talk to (GTK and Qt do the same).
const XDND_MIN_VERSION: u32 = 3;
/// How long to wait for `XdndFinished` after `XdndDrop`.
const FINISH_TIMEOUT: Duration = Duration::from_secs(10);
/// How long to wait for a pending `XdndStatus` after the button release.
const STATUS_TIMEOUT: Duration = Duration::from_secs(2);
/// How long the cached list of top-level windows stays valid.
const TOPLEVELS_MAX_AGE: Duration = Duration::from_millis(500);

/// Grabs (or, when already grabbed, changes the cursor of the grab on) the
/// pointer. An XI2 grab, because the button press already holds an implicit
/// XI2 grab, which a core `GrabPointer` would fail against (AlreadyGrabbed).
fn grab_pointer(
    ctx: &Ctx,
    window: Window,
    device: xinput::DeviceId,
    cursor: xproto::Cursor,
    time: Timestamp,
) -> anyhow::Result<GrabStatus> {
    let mask = xinput::XIEventMask::MOTION
        | xinput::XIEventMask::BUTTON_PRESS
        | xinput::XIEventMask::BUTTON_RELEASE;
    let reply = ctx
        .conn
        .xinput_xi_grab_device(
            window,
            time,
            cursor,
            device,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
            xinput::GrabOwner::NO_OWNER,
            &[u32::from(mask)],
        )?
        .reply()?;
    Ok(reply.status)
}

/// Per-client drag source state, kept in `X11ClientState::platform_drag`.
#[derive(Default)]
pub(crate) struct DragSourceState {
    /// Time of the latest pointer event, used to own the selection and to grab.
    last_pointer_time: Timestamp,
    active: Option<PlatformDrag>,
    /// Identifies the current session, so timers of earlier ones do nothing.
    generation: u64,
}

impl DragSourceState {
    /// Whether a drag entering our window from `source_window` is our own
    /// drag whose file list our windows must not read.
    pub(crate) fn skips_file_list(&self, source_window: Window) -> bool {
        self.active.as_ref().is_some_and(|drag| {
            drag.source_window == source_window && !drag.self_drop_reads_file_list
        })
    }
}

pub(crate) struct PlatformDrag {
    generation: u64,
    /// Our window: selection owner and `source` of every XDND message.
    source_window: Window,
    window: X11WindowStatePtr,
    /// Offered MIME types with their atoms, most preferred first.
    types: Vec<(String, Atom)>,
    allowed: DragActions,
    write_data: DragDataWriter,
    on_event: DragEventHandler,
    icon: Option<IconWindow>,
    self_drop_reads_file_list: bool,
    /// The grabbed pointer (the client's master pointer).
    pointer_device: xinput::DeviceId,
    /// Pointer and keyboard are grabbed until the button is released.
    grabbed: bool,
    target: Option<Target>,
    /// An `XdndPosition` was sent and its `XdndStatus` has not arrived yet.
    awaiting_status: bool,
    /// The newest position that could not be sent while awaiting a status.
    queued_position: Option<(i16, i16, Timestamp)>,
    /// The action our modifiers propose.
    proposed: DragAction,
    /// What the target last said, and what we last reported.
    accepted: bool,
    action: Option<DragAction>,
    reported: Option<(bool, Option<DragAction>)>,
    phase: Phase,
    last_time: Timestamp,
    cursor: Option<CursorStyle>,
    toplevels: Toplevels,
    /// Our event mask on the root before the drag added SubstructureNotify.
    root_event_mask: Option<EventMask>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// The button is held.
    Dragging,
    /// The button was released while a status was pending; the decision waits for it.
    ReleasePending,
    /// `XdndDrop` was sent; waiting for `XdndFinished`.
    Dropped,
}

/// The XDND-aware window under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Target {
    /// The window named in messages (`XdndAware` or proxied).
    window: Window,
    /// Where messages are sent: the proxy, or `window` itself.
    destination: Window,
    version: u32,
}

#[derive(Default)]
struct Toplevels {
    /// Viewable children of the root, topmost first: (window, x, y, width, height).
    windows: Vec<(Window, i32, i32, i32, i32)>,
    fetched: Option<Instant>,
    /// The X server is XWayland: Wayland windows can be under the pointer.
    xwayland: bool,
    /// Mutter's XWayland bridge, when it is the topmost window: see
    /// [`Toplevels::find_target`].
    bridge: Option<Window>,
}

struct IconWindow {
    window: Window,
    pixmap: xproto::Pixmap,
    colormap: Option<xproto::Colormap>,
    hotspot: (i32, i32),
}

/// What the client needs to talk to the server without borrowing its state.
#[derive(Clone)]
struct Ctx {
    client: X11Client,
    conn: Rc<XCBConnection>,
    atoms: XcbAtoms,
    root: Window,
}

impl Ctx {
    fn new(client: &X11Client) -> Self {
        let state = client.0.borrow();
        let conn = state.xcb_connection.clone();
        let root = conn.setup().roots[state.x_root_index].root;
        Self {
            client: client.clone(),
            atoms: state.atoms,
            conn,
            root,
        }
    }

    fn send(&self, target: Target, type_: Atom, data: [u32; 5]) {
        let message = ClientMessageEvent::new(32, target.window, type_, data);
        self.conn
            .send_event(false, target.destination, EventMask::NO_EVENT, message)
            .log_err();
    }

    fn flush(&self) {
        self.conn.flush().log_err();
    }
}

impl X11Client {
    pub(crate) fn start_platform_drag(
        &self,
        source_window: Window,
        request: DragSourceRequest,
    ) -> Result<(), StartDragError> {
        let ctx = Ctx::new(self);
        let (window, time) = {
            let state = self.0.borrow();
            let window = state
                .windows
                .get(&source_window)
                .map(|window| window.window.clone())
                .ok_or_else(|| StartDragError::Platform("unknown window".into()))?;
            (window, state.platform_drag.last_pointer_time)
        };
        let conn = &ctx.conn;
        let atoms = &ctx.atoms;

        let pointer = conn
            .query_pointer(ctx.root)
            .map_err(platform_error)?
            .reply()
            .map_err(platform_error)?;
        let buttons = KeyButMask::BUTTON1
            | KeyButMask::BUTTON2
            | KeyButMask::BUTTON3
            | KeyButMask::BUTTON4
            | KeyButMask::BUTTON5;
        if !pointer.mask.intersects(buttons) {
            return Err(StartDragError::NoInputEvent);
        }

        let types = intern_all(conn, &request.mime_types)?;
        let type_atoms: Vec<Atom> = types.iter().map(|(_, atom)| *atom).collect();
        conn.change_property32(
            PropMode::REPLACE,
            source_window,
            atoms.XdndTypeList,
            AtomEnum::ATOM,
            &type_atoms,
        )
        .log_err();
        // The action list is for `XdndActionAsk` only: GTK targets that find
        // it offer every listed action and ignore the suggested one, so Shift
        // (move) would have no effect. Ask is proposed only when neither copy
        // nor move is allowed.
        if proposed_action(0, request.actions) == DragAction::Ask {
            let (action_atoms, descriptions) = action_list(atoms, request.actions);
            conn.change_property32(
                PropMode::REPLACE,
                source_window,
                atoms.XdndActionList,
                AtomEnum::ATOM,
                &action_atoms,
            )
            .log_err();
            conn.change_property8(
                PropMode::REPLACE,
                source_window,
                atoms.XdndActionDescription,
                AtomEnum::STRING,
                descriptions.as_bytes(),
            )
            .log_err();
        } else {
            conn.delete_property(source_window, atoms.XdndActionList)
                .log_err();
            conn.delete_property(source_window, atoms.XdndActionDescription)
                .log_err();
        }

        conn.set_selection_owner(source_window, atoms.XdndSelection, time)
            .map_err(platform_error)?;
        let owner = conn
            .get_selection_owner(atoms.XdndSelection)
            .map_err(platform_error)?
            .reply()
            .map_err(platform_error)?
            .owner;
        if owner != source_window {
            return Err(StartDragError::Platform(
                "could not own XdndSelection".into(),
            ));
        }

        let pointer_device = conn
            .xinput_xi_get_client_pointer(x11rb::NONE)
            .map_err(platform_error)?
            .reply()
            .map_err(platform_error)?
            .deviceid;
        let cursor = self.0.borrow_mut().get_cursor_icon(CursorStyle::DragCopy);
        let grab = grab_pointer(
            &ctx,
            source_window,
            pointer_device,
            cursor.unwrap_or(x11rb::NONE),
            time,
        );
        if !matches!(grab, Ok(GrabStatus::SUCCESS)) {
            conn.set_selection_owner(x11rb::NONE, atoms.XdndSelection, time)
                .log_err();
            ctx.flush();
            return Err(StartDragError::Platform(format!(
                "pointer grab failed: {grab:?}"
            )));
        }
        match conn
            .grab_keyboard(false, source_window, time, GrabMode::ASYNC, GrabMode::ASYNC)
            .map_err(anyhow::Error::from)
            .and_then(|cookie| Ok(cookie.reply()?))
        {
            Ok(reply) if reply.status == GrabStatus::SUCCESS => {}
            other => log::debug!("platform drag: no keyboard grab (Esc won't cancel): {other:?}"),
        }

        let icon = request
            .icon
            .as_ref()
            .filter(|icon| icon.is_valid())
            .and_then(|icon| IconWindow::new(&ctx, icon).log_err());

        // Learn when top-level windows change, so the target search sees
        // windows mapped during the drag at once (Mutter's XWayland bridge
        // maps its XdndAware window when the pointer reaches a Wayland window).
        let root_event_mask = conn
            .get_window_attributes(ctx.root)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map(|attributes| attributes.your_event_mask);
        if let Some(mask) = root_event_mask {
            conn.change_window_attributes(
                ctx.root,
                &xproto::ChangeWindowAttributesAux::new()
                    .event_mask(mask | EventMask::SUBSTRUCTURE_NOTIFY),
            )
            .log_err();
        }

        let previous = {
            let mut state = self.0.borrow_mut();
            state.platform_drag.generation += 1;
            let generation = state.platform_drag.generation;
            state.platform_drag.active.replace(PlatformDrag {
                generation,
                source_window,
                window,
                types,
                allowed: request.actions,
                write_data: request.write_data,
                on_event: request.on_event,
                icon,
                self_drop_reads_file_list: request.self_drop_reads_file_list,
                pointer_device,
                grabbed: true,
                target: None,
                awaiting_status: false,
                queued_position: None,
                proposed: DragAction::Copy,
                accepted: false,
                action: None,
                reported: None,
                phase: Phase::Dragging,
                last_time: time,
                cursor: Some(CursorStyle::DragCopy),
                toplevels: Toplevels {
                    xwayland: conn
                        .query_extension(b"XWAYLAND")
                        .ok()
                        .and_then(|cookie| cookie.reply().ok())
                        .is_some_and(|reply| reply.present),
                    ..Toplevels::default()
                },
                root_event_mask,
            })
        };
        log::debug!(
            "platform drag started (XDND): mime_types={:?}",
            request.mime_types
        );
        if let Some(mut previous) = previous {
            // Only reachable if a callback started a drag during another one.
            if let Some(target) = previous.target.take() {
                ctx.send(
                    target,
                    ctx.atoms.XdndLeave,
                    [previous.source_window, 0, 0, 0, 0],
                );
            }
            if let Some(icon) = previous.icon.take() {
                icon.destroy(&ctx.conn);
            }
            (previous.on_event)(DragSourceEvent::Cancelled);
        }

        let modifiers = u16::from(pointer.mask);
        with_drag(self, |ctx, drag| {
            drag.proposed = proposed_action(modifiers, drag.allowed);
            drag.motion(ctx, pointer.root_x, pointer.root_y, time);
            None
        });
        Ok(())
    }
}

/// Handles `event` if it belongs to a platform drag. Returns `true` if it did,
/// in which case GPUI must not handle it.
pub(super) fn handle_event(client: &X11Client, event: &Event) -> bool {
    // Remember the time of pointer events, for the selection and the grab.
    match event {
        Event::XinputButtonPress(event) => {
            client.0.borrow_mut().platform_drag.last_pointer_time = event.time;
        }
        Event::XinputMotion(event) => {
            client.0.borrow_mut().platform_drag.last_pointer_time = event.time;
        }
        _ => {}
    }

    let (active, grabbed) = {
        let state = client.0.borrow();
        let drag = state.platform_drag.active.as_ref();
        (drag.is_some(), drag.is_some_and(|drag| drag.grabbed))
    };
    let root_child_changed = match event {
        Event::MapNotify(e) => Some((e.event, e.window)),
        Event::UnmapNotify(e) => Some((e.event, e.window)),
        Event::ConfigureNotify(e) => Some((e.event, e.window)),
        Event::DestroyNotify(e) => Some((e.event, e.window)),
        Event::ReparentNotify(e) => Some((e.event, e.window)),
        _ => None,
    };
    if let Some((parent, child)) = root_child_changed
        && active
    {
        let mut state = client.0.borrow_mut();
        let root = state.xcb_connection.setup().roots[state.x_root_index].root;
        if parent == root {
            if let Some(drag) = state.platform_drag.active.as_mut()
                // Our icon follows the pointer; its moves change nothing.
                && drag.icon.as_ref().is_none_or(|icon| icon.window != child)
            {
                log::trace!("platform drag: root child changed: {event:?}");
                drag.toplevels.fetched = None;
            }
            // Delivered only because the drag selected it on the root.
            return true;
        }
    }
    match event {
        Event::SelectionRequest(request) => {
            let selection = client.0.borrow().atoms.XdndSelection;
            if request.selection != selection {
                return false;
            }
            handle_selection_request(client, request);
            true
        }
        Event::SelectionClear(clear) => clear.selection == client.0.borrow().atoms.XdndSelection,
        Event::ClientMessage(message) if active => {
            let atoms = client.0.borrow().atoms;
            if message.type_ == atoms.XdndStatus {
                let data = message.data.as_data32();
                with_drag(client, |ctx, drag| drag.status(ctx, data));
                true
            } else if message.type_ == atoms.XdndFinished {
                let data = message.data.as_data32();
                with_drag(client, |ctx, drag| drag.finished(ctx, data));
                true
            } else {
                false
            }
        }
        Event::MotionNotify(motion) if grabbed => {
            let (x, y, time, mask) = (motion.root_x, motion.root_y, motion.time, motion.state);
            log::trace!("platform drag: core motion ({x}, {y}) state={mask:?} time={time}");
            with_drag(client, |ctx, drag| {
                drag.set_modifiers(ctx, u16::from(mask));
                drag.motion(ctx, x, y, time);
                None
            });
            true
        }
        Event::XinputMotion(motion) if grabbed => {
            let (x, y) = (fp1616_to_i16(motion.root_x), fp1616_to_i16(motion.root_y));
            let (time, mods) = (motion.time, motion.mods.effective);
            log::trace!(
                "platform drag: XI motion ({x}, {y}) buttons={:?} time={time}",
                motion.button_mask
            );
            with_drag(client, |ctx, drag| {
                drag.set_modifiers(ctx, mods as u16);
                drag.motion(ctx, x, y, time);
                None
            });
            true
        }
        Event::ButtonRelease(release) if grabbed => {
            let time = release.time;
            with_drag(client, |ctx, drag| drag.release(ctx, time));
            true
        }
        Event::XinputButtonRelease(release) if grabbed => {
            let time = release.time;
            with_drag(client, |ctx, drag| drag.release(ctx, time));
            true
        }
        // Pointer events that may still arrive for our windows during the grab.
        Event::ButtonPress(_)
        | Event::XinputButtonPress(_)
        | Event::XinputEnter(_)
        | Event::XinputLeave(_)
            if grabbed =>
        {
            true
        }
        Event::KeyPress(key) | Event::KeyRelease(key) if grabbed => {
            let pressed = matches!(event, Event::KeyPress(_));
            let keysym = client
                .0
                .borrow()
                .xkb
                .key_get_one_sym(xkbcommon::xkb::Keycode::from(key.detail));
            let time = key.time;
            with_drag(client, |ctx, drag| {
                if pressed && keysym == xkbcommon::xkb::Keysym::Escape {
                    return Some(drag.cancel(ctx, time));
                }
                // The event's state is from before the key; ask for the new one.
                if let Some(mask) = ctx
                    .conn
                    .query_pointer(ctx.root)
                    .ok()
                    .and_then(|cookie| cookie.reply().ok())
                    .map(|reply| u16::from(reply.mask))
                {
                    drag.set_modifiers(ctx, mask);
                }
                None
            });
            true
        }
        _ => false,
    }
}

/// Runs `f` on the active drag with the client state *not* borrowed, so
/// callbacks may call back into GPUI. `f` returns the terminal event if the
/// session ended.
fn with_drag(
    client: &X11Client,
    f: impl FnOnce(&Ctx, &mut PlatformDrag) -> Option<DragSourceEvent>,
) {
    let Some(mut drag) = client.0.borrow_mut().platform_drag.active.take() else {
        return;
    };
    let ctx = Ctx::new(client);
    let terminal = f(&ctx, &mut drag);
    drag.report(&ctx);
    ctx.flush();

    if let Some(terminal) = terminal {
        end(&ctx, drag, terminal);
        return;
    }
    let mut state = client.0.borrow_mut();
    if state.platform_drag.active.is_none() {
        state.platform_drag.active = Some(drag);
    } else {
        // A callback started a new drag; this one is over.
        drop(state);
        end(&ctx, drag, DragSourceEvent::Cancelled);
    }
}

/// Tears a session down and reports its terminal event.
fn end(ctx: &Ctx, mut drag: PlatformDrag, terminal: DragSourceEvent) {
    drag.ungrab(ctx);
    if let Some(mask) = drag.root_event_mask.take() {
        ctx.conn
            .change_window_attributes(
                ctx.root,
                &xproto::ChangeWindowAttributesAux::new().event_mask(mask),
            )
            .log_err();
    }
    if let Some(icon) = drag.icon.take() {
        icon.destroy(&ctx.conn);
    }
    ctx.conn
        .set_selection_owner(x11rb::NONE, ctx.atoms.XdndSelection, drag.last_time)
        .log_err();
    ctx.flush();
    log::debug!("platform drag ended: {terminal:?}");
    (drag.on_event)(terminal);
    // The grab kept the button release from the window: reset GPUI's drag state.
    drag.window
        .handle_input(PlatformInput::FileDrop(FileDropEvent::Ended));
}

impl PlatformDrag {
    fn motion(&mut self, ctx: &Ctx, x: i16, y: i16, time: Timestamp) {
        self.last_time = time;
        if let Some(icon) = &self.icon {
            icon.move_to(&ctx.conn, x, y);
        }
        if self.phase != Phase::Dragging {
            return;
        }
        let icon_window = self.icon.as_ref().map(|icon| icon.window);
        let target = self.toplevels.find_target(ctx, x, y, icon_window);
        if target != self.target {
            log::debug!(
                "platform drag: target {:?} -> {:?} at ({x}, {y}){}",
                self.target,
                target,
                if target.is_some_and(|t| t.window == self.source_window) {
                    " (our own window)"
                } else {
                    ""
                }
            );
            if let Some(old) = self.target.take() {
                ctx.send(old, ctx.atoms.XdndLeave, [self.source_window, 0, 0, 0, 0]);
            }
            self.awaiting_status = false;
            self.queued_position = None;
            self.accepted = false;
            self.action = None;
            if let Some(new) = target {
                let version = new.version.min(XDND_VERSION);
                let mut data = [self.source_window, (version << 24), 0, 0, 0];
                if self.types.len() > 3 {
                    data[1] |= 1;
                }
                for (slot, (_, atom)) in data[2..].iter_mut().zip(&self.types) {
                    *slot = *atom;
                }
                ctx.send(new, ctx.atoms.XdndEnter, data);
            }
            self.target = target;
        }
        if self.target.is_some() {
            self.queued_position = Some((x, y, time));
            self.send_position(ctx);
        }
        self.update_cursor(ctx);
    }

    fn send_position(&mut self, ctx: &Ctx) {
        let (Some(target), false) = (self.target, self.awaiting_status) else {
            return;
        };
        let Some((x, y, time)) = self.queued_position.take() else {
            return;
        };
        let coords = ((x as u16 as u32) << 16) | (y as u16 as u32);
        let action = action_atom(&ctx.atoms, self.proposed);
        ctx.send(
            target,
            ctx.atoms.XdndPosition,
            [self.source_window, 0, coords, time, action],
        );
        self.awaiting_status = true;
    }

    fn set_modifiers(&mut self, ctx: &Ctx, mask: u16) {
        let proposed = proposed_action(mask, self.allowed);
        if proposed != self.proposed {
            log::debug!("platform drag: modifiers {mask:#x} propose {proposed:?}");
            self.proposed = proposed;
            // Tell the target at once, at the last position.
            if self.phase == Phase::Dragging && self.queued_position.is_none() {
                if let Ok(Ok(pointer)) = ctx.conn.query_pointer(ctx.root).map(|c| c.reply()) {
                    self.queued_position = Some((pointer.root_x, pointer.root_y, self.last_time));
                }
                self.send_position(ctx);
            }
        }
    }

    fn status(&mut self, ctx: &Ctx, data: [u32; 5]) -> Option<DragSourceEvent> {
        let target = self.target?;
        if data[0] != target.window {
            return None;
        }
        log::debug!(
            "platform drag: status from {:#x}: accept={} action={:#x} phase={:?}",
            data[0],
            data[1] & 1,
            data[4],
            self.phase
        );
        self.awaiting_status = false;
        self.accepted = data[1] & 1 != 0;
        self.action = if self.accepted {
            // Before version 2 the target named no action: assume ours.
            action_from_atom(&ctx.atoms, data[4]).or(Some(self.proposed))
        } else {
            None
        };
        match self.phase {
            Phase::Dragging => {
                self.send_position(ctx);
                self.update_cursor(ctx);
                None
            }
            Phase::ReleasePending => self.drop_or_cancel(ctx),
            Phase::Dropped => None,
        }
    }

    fn release(&mut self, ctx: &Ctx, time: Timestamp) -> Option<DragSourceEvent> {
        log::debug!(
            "platform drag: button released, target={:?} accepted={} awaiting_status={}",
            self.target,
            self.accepted,
            self.awaiting_status
        );
        if self.phase != Phase::Dragging {
            return None;
        }
        self.last_time = time;
        self.ungrab(ctx);
        if let Some(icon) = self.icon.take() {
            icon.destroy(&ctx.conn);
        }
        if self.target.is_some() && self.awaiting_status {
            // Decide when the status for the last position arrives.
            self.phase = Phase::ReleasePending;
            self.start_timer(ctx, STATUS_TIMEOUT);
            return None;
        }
        self.drop_or_cancel(ctx)
    }

    fn drop_or_cancel(&mut self, ctx: &Ctx) -> Option<DragSourceEvent> {
        match self.target {
            Some(target) if self.accepted => {
                ctx.send(
                    target,
                    ctx.atoms.XdndDrop,
                    [self.source_window, 0, self.last_time, 0, 0],
                );
                self.phase = Phase::Dropped;
                (self.on_event)(DragSourceEvent::Dropped);
                self.start_timer(ctx, FINISH_TIMEOUT);
                None
            }
            Some(target) => {
                ctx.send(
                    target,
                    ctx.atoms.XdndLeave,
                    [self.source_window, 0, 0, 0, 0],
                );
                self.target = None;
                Some(DragSourceEvent::Cancelled)
            }
            None => Some(DragSourceEvent::Cancelled),
        }
    }

    fn finished(&mut self, ctx: &Ctx, data: [u32; 5]) -> Option<DragSourceEvent> {
        let target = self.target?;
        if data[0] != target.window || self.phase != Phase::Dropped {
            return None;
        }
        // Version 5 says whether the target performed the drop, and how.
        if target.version >= 5 {
            if data[1] & 1 == 0 {
                return Some(DragSourceEvent::Cancelled);
            }
            let action = action_from_atom(&ctx.atoms, data[2]).or(self.action);
            return Some(DragSourceEvent::Finished(action));
        }
        Some(DragSourceEvent::Finished(self.action))
    }

    fn cancel(&mut self, ctx: &Ctx, time: Timestamp) -> DragSourceEvent {
        self.last_time = time;
        if let Some(target) = self.target.take() {
            ctx.send(
                target,
                ctx.atoms.XdndLeave,
                [self.source_window, 0, 0, 0, 0],
            );
        }
        DragSourceEvent::Cancelled
    }

    fn timeout(&mut self, ctx: &Ctx) -> Option<DragSourceEvent> {
        match self.phase {
            Phase::Dragging => None,
            Phase::ReleasePending => {
                log::warn!("platform drag: no XdndStatus after the release; cancelling");
                Some(self.cancel(ctx, self.last_time))
            }
            Phase::Dropped => {
                // The target accepted the drop; some never confirm it.
                log::warn!("platform drag: no XdndFinished; assuming the drop completed");
                Some(DragSourceEvent::Finished(self.action))
            }
        }
    }

    fn start_timer(&self, ctx: &Ctx, duration: Duration) {
        let (background, foreground) = {
            let state = ctx.client.0.borrow();
            let common = state.common.borrow();
            (
                common.background_executor.clone(),
                common.foreground_executor.clone(),
            )
        };
        let generation = self.generation;
        let client = ctx.client.0.borrow().this.clone();
        foreground
            .spawn(async move {
                background.timer(duration).await;
                let Some(client) = client.get_client() else {
                    return;
                };
                let current = client
                    .0
                    .borrow()
                    .platform_drag
                    .active
                    .as_ref()
                    .is_some_and(|drag| drag.generation == generation);
                if current {
                    with_drag(&client, |ctx, drag| drag.timeout(ctx));
                }
            })
            .detach();
    }

    /// Sends the session events the last status changed.
    fn report(&mut self, _ctx: &Ctx) {
        let now = (self.accepted, self.action);
        let before = self.reported.replace(now);
        if before.map(|(accepted, _)| accepted) != Some(now.0) {
            // XDND does not say which type the target will read; report the
            // most preferred offered one.
            let accepted = now.0.then(|| self.types[0].0.clone());
            (self.on_event)(DragSourceEvent::TargetAccepted(accepted));
        }
        if before.map(|(_, action)| action) != Some(now.1) {
            (self.on_event)(DragSourceEvent::ActionChanged(now.1));
        }
    }

    fn update_cursor(&mut self, ctx: &Ctx) {
        if !self.grabbed {
            return;
        }
        let style = match (self.target.is_some() && self.accepted, self.action) {
            (true, Some(DragAction::Move)) => CursorStyle::ClosedHand,
            (true, _) => CursorStyle::DragCopy,
            (false, _) => CursorStyle::OperationNotAllowed,
        };
        if self.cursor == Some(style) {
            return;
        }
        self.cursor = Some(style);
        let cursor = ctx.client.0.borrow_mut().get_cursor_icon(style);
        grab_pointer(
            ctx,
            self.source_window,
            self.pointer_device,
            cursor.unwrap_or(x11rb::NONE),
            self.last_time,
        )
        .log_err();
    }

    fn ungrab(&mut self, ctx: &Ctx) {
        if std::mem::take(&mut self.grabbed) {
            ctx.conn
                .xinput_xi_ungrab_device(self.last_time, self.pointer_device)
                .log_err();
            ctx.conn.ungrab_keyboard(self.last_time).log_err();
        }
    }
}

impl Toplevels {
    /// The XDND target at root coordinates (`x`, `y`), if any.
    fn find_target(&mut self, ctx: &Ctx, x: i16, y: i16, skip: Option<Window>) -> Option<Target> {
        let stale = self
            .fetched
            .is_none_or(|fetched| fetched.elapsed() > TOPLEVELS_MAX_AGE);
        if stale {
            self.refresh(ctx, skip);
        }
        // Mutter (XWayland) maps and raises an XdndAware InputOnly
        // override-redirect window while the pointer is over a Wayland
        // window, and forwards the drag to that window. It means to place it
        // over the Wayland window, but with `xwayland-native-scaling` it uses
        // logical coordinates in the scaled X screen
        // (`meta-xwayland-dnd.c`, `repick_drop_surface`), so it may not be
        // under the pointer. Being mapped on top is what says the pointer is
        // over a Wayland window: target it wherever it is.
        if let Some(bridge) = self.bridge
            && let Some(target) = xdnd_aware(ctx, bridge)
        {
            return Some(target);
        }
        let (px, py) = (i32::from(x), i32::from(y));
        let toplevel = self
            .windows
            .iter()
            .find(|(_, wx, wy, w, h)| px >= *wx && py >= *wy && px < wx + w && py < wy + h)
            .map(|(window, ..)| *window)?;
        log::trace!("platform drag: top-level under ({x}, {y}): {toplevel:#x}");

        // Walk down from the top-level (often a WM frame) to the deepest child
        // under the pointer; the first XdndAware window is the target.
        let mut window = toplevel;
        for _ in 0..16 {
            if let Some(target) = xdnd_aware(ctx, window) {
                return Some(target);
            }
            let child = ctx
                .conn
                .translate_coordinates(ctx.root, window, x, y)
                .ok()?
                .reply()
                .ok()?
                .child;
            if child == x11rb::NONE {
                return None;
            }
            window = child;
        }
        None
    }

    /// Lists the viewable children of the root, topmost first, without the icon.
    fn refresh(&mut self, ctx: &Ctx, skip: Option<Window>) {
        self.fetched = Some(Instant::now());
        self.windows.clear();
        self.bridge = None;
        let Some(tree) = ctx
            .conn
            .query_tree(ctx.root)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
        else {
            return;
        };
        let children: Vec<Window> = tree
            .children
            .into_iter()
            .rev()
            .filter(|window| Some(*window) != skip)
            .collect();
        // Pipeline the requests: send all, then collect the replies.
        let requests: Vec<_> = children
            .iter()
            .map(|&window| {
                (
                    window,
                    ctx.conn.get_window_attributes(window).ok(),
                    ctx.conn.get_geometry(window).ok(),
                )
            })
            .collect();
        for (window, attributes, geometry) in requests {
            let (Some(attributes), Some(geometry)) = (attributes, geometry) else {
                continue;
            };
            let (Ok(attributes), Ok(geometry)) = (attributes.reply(), geometry.reply()) else {
                continue;
            };
            // InputOnly windows stay: they take input over what is below,
            // and Mutter's XWayland bridge is one (an XdndAware InputOnly
            // window over the Wayland window under the pointer).
            if attributes.map_state != MapState::VIEWABLE {
                continue;
            }
            log::trace!(
                "platform drag: top-level {window:#x} {:?} at ({}, {}) {}x{}",
                attributes.class,
                geometry.x,
                geometry.y,
                geometry.width,
                geometry.height
            );
            if self.xwayland
                && self.windows.is_empty()
                && attributes.class == WindowClass::INPUT_ONLY
                && attributes.override_redirect
            {
                self.bridge = Some(window);
            }
            let border = i32::from(geometry.border_width);
            self.windows.push((
                window,
                i32::from(geometry.x),
                i32::from(geometry.y),
                i32::from(geometry.width) + 2 * border,
                i32::from(geometry.height) + 2 * border,
            ));
        }
    }
}

/// `window` as an XDND target, if it (or its proxy) is `XdndAware` with a
/// version we speak.
fn xdnd_aware(ctx: &Ctx, window: Window) -> Option<Target> {
    let read_window = |window: Window, property: Atom| -> Option<u32> {
        ctx.conn
            .get_property(false, window, property, AtomEnum::ANY, 0, 1)
            .ok()?
            .reply()
            .ok()?
            .value32()?
            .next()
    };
    // A proxy is valid only if it names itself as proxy too.
    let destination = read_window(window, ctx.atoms.XdndProxy)
        .filter(|&proxy| read_window(proxy, ctx.atoms.XdndProxy) == Some(proxy))
        .unwrap_or(window);
    let version = read_window(destination, ctx.atoms.XdndAware)?;
    (version >= XDND_MIN_VERSION).then_some(Target {
        window,
        destination,
        version,
    })
}

/// Answers a conversion request for `XdndSelection`.
fn handle_selection_request(client: &X11Client, request: &SelectionRequestEvent) {
    let ctx = Ctx::new(client);
    let request = *request;
    // Obsolete clients pass no property: use the target as property.
    let property = if request.property == x11rb::NONE {
        request.target
    } else {
        request.property
    };
    let notify = move |ctx: &Ctx, property: Atom| {
        let event = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property,
        };
        ctx.conn
            .send_event(false, request.requestor, EventMask::NO_EVENT, event)
            .log_err();
        ctx.flush();
    };

    let mut found = None;
    with_drag(client, |ctx, drag| {
        if request.target == ctx.atoms.TARGETS {
            let mut targets = vec![ctx.atoms.TARGETS];
            targets.extend(drag.types.iter().map(|(_, atom)| *atom));
            found = Some(Ok(targets));
            return None;
        }
        let Some((mime_type, _)) = drag.types.iter().find(|(_, atom)| *atom == request.target)
        else {
            return None;
        };
        match Pipe::new() {
            Ok(pipe) => {
                // SAFETY: `into_raw_fd` hands over the owned write end.
                let sink = unsafe { File::from_raw_fd(pipe.write.into_raw_fd()) };
                (drag.write_data)(mime_type, sink);
                found = Some(Err(pipe.read));
            }
            Err(err) => log::error!("platform drag: cannot create pipe: {err}"),
        }
        None
    });

    match found {
        None => notify(&ctx, x11rb::NONE),
        Some(Ok(targets)) => {
            ctx.conn
                .change_property32(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    AtomEnum::ATOM,
                    &targets,
                )
                .log_err();
            notify(&ctx, property);
        }
        Some(Err(read)) => {
            let (background, foreground) = {
                let state = client.0.borrow();
                let common = state.common.borrow();
                (
                    common.background_executor.clone(),
                    common.foreground_executor.clone(),
                )
            };
            let read =
                background.spawn(async move { read_fd_with_timeout(read, PIPE_READ_TIMEOUT) });
            foreground
                .spawn(async move {
                    let data = match read.await {
                        Ok(data) => data,
                        Err(err) => {
                            log::error!("platform drag: no data for the target: {err:?}");
                            notify(&ctx, x11rb::NONE);
                            return;
                        }
                    };
                    // Headroom for the ChangeProperty request header.
                    if data.len() + 64 > ctx.conn.maximum_request_bytes() {
                        log::error!(
                            "platform drag: {} bytes need INCR, which is not implemented",
                            data.len()
                        );
                        notify(&ctx, x11rb::NONE);
                        return;
                    }
                    ctx.conn
                        .change_property8(
                            PropMode::REPLACE,
                            request.requestor,
                            property,
                            request.target,
                            &data,
                        )
                        .log_err();
                    notify(&ctx, property);
                })
                .detach();
        }
    }
}

impl IconWindow {
    /// An override-redirect window showing `icon`. With a compositing manager
    /// it uses an ARGB visual (translucent edges); without one, ARGB windows
    /// show black where transparent, so it uses the root visual and cuts the
    /// window to the opaque pixels with the SHAPE extension, as GTK does.
    fn new(ctx: &Ctx, icon: &DragIcon) -> anyhow::Result<Self> {
        let conn = &ctx.conn;
        let screen = conn
            .setup()
            .roots
            .iter()
            .find(|screen| screen.root == ctx.root)
            .ok_or_else(|| anyhow::anyhow!("no screen for the root window"))?;
        let argb_visual = screen
            .allowed_depths
            .iter()
            .filter(|depth| depth.depth == 32)
            .flat_map(|depth| &depth.visuals)
            .find(|visual| visual.class == VisualClass::TRUE_COLOR)
            .map(|visual| visual.visual_id)
            .filter(|_| super::check_compositor_present(conn, ctx.root));
        let (width, height) = (icon.width as u16, icon.height as u16);
        let window = conn.generate_id()?;
        let pixmap = conn.generate_id()?;
        let gc = conn.generate_id()?;

        let (depth, visual, colormap, pixels) = match argb_visual {
            Some(visual) => {
                let colormap = conn.generate_id()?;
                conn.create_colormap(ColormapAlloc::NONE, colormap, ctx.root, visual)?;
                (32, visual, Some(colormap), icon.to_premultiplied_argb())
            }
            None => (
                screen.root_depth,
                screen.root_visual,
                None,
                // No alpha channel: blend over white.
                icon.rgba
                    .chunks_exact(4)
                    .flat_map(|pixel| {
                        let alpha = u32::from(pixel[3]);
                        let over = |c: u8| (u32::from(c) * alpha + 255 * (255 - alpha)) / 255;
                        ((over(pixel[0]) << 16) | (over(pixel[1]) << 8) | over(pixel[2]))
                            .to_ne_bytes()
                    })
                    .collect(),
            ),
        };

        let mut aux = CreateWindowAux::new()
            .override_redirect(1)
            .border_pixel(0)
            .background_pixel(0);
        if let Some(colormap) = colormap {
            aux = aux.colormap(colormap);
        }
        conn.create_window(
            depth,
            window,
            ctx.root,
            0,
            0,
            width,
            height,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &aux,
        )?;
        conn.create_pixmap(depth, pixmap, window, width, height)?;
        conn.create_gc(gc, pixmap, &CreateGCAux::new())?;
        conn.put_image(
            ImageFormat::Z_PIXMAP,
            pixmap,
            gc,
            width,
            height,
            0,
            0,
            0,
            depth,
            &pixels,
        )?;
        conn.free_gc(gc)?;
        conn.change_window_attributes(
            window,
            &xproto::ChangeWindowAttributesAux::new().background_pixmap(pixmap),
        )?;
        if colormap.is_none() {
            shape_to_alpha(conn, window, icon).log_err();
        }
        conn.change_property32(
            PropMode::REPLACE,
            window,
            ctx.atoms._NET_WM_WINDOW_TYPE,
            AtomEnum::ATOM,
            &[ctx.atoms._NET_WM_WINDOW_TYPE_DND],
        )?;
        let icon_window = Self {
            window,
            pixmap,
            colormap,
            hotspot: icon.hotspot,
        };
        if let Ok(Ok(pointer)) = conn.query_pointer(ctx.root).map(|cookie| cookie.reply()) {
            icon_window.move_to(conn, pointer.root_x, pointer.root_y);
        }
        conn.map_window(window)?;
        Ok(icon_window)
    }

    fn move_to(&self, conn: &XCBConnection, x: i16, y: i16) {
        let aux = ConfigureWindowAux::new()
            .x(i32::from(x) - self.hotspot.0)
            .y(i32::from(y) - self.hotspot.1)
            .stack_mode(StackMode::ABOVE);
        conn.configure_window(self.window, &aux).log_err();
    }

    fn destroy(self, conn: &XCBConnection) {
        conn.destroy_window(self.window).log_err();
        conn.free_pixmap(self.pixmap).log_err();
        if let Some(colormap) = self.colormap {
            conn.free_colormap(colormap).log_err();
        }
    }
}

/// Limits `window` to the pixels of `icon` that are at least half opaque.
fn shape_to_alpha(conn: &XCBConnection, window: Window, icon: &DragIcon) -> anyhow::Result<()> {
    let width = icon.width as usize;
    let mut rectangles = Vec::new();
    for (y, row) in icon.rgba.chunks_exact(width * 4).enumerate() {
        let mut x = 0;
        while x < width {
            if row[x * 4 + 3] < 128 {
                x += 1;
                continue;
            }
            let start = x;
            while x < width && row[x * 4 + 3] >= 128 {
                x += 1;
            }
            rectangles.push(xproto::Rectangle {
                x: start as i16,
                y: y as i16,
                width: (x - start) as u16,
                height: 1,
            });
        }
    }
    conn.shape_rectangles(
        shape::SO::SET,
        shape::SK::BOUNDING,
        xproto::ClipOrdering::UNSORTED,
        window,
        0,
        0,
        &rectangles,
    )?;
    Ok(())
}

/// The action the keyboard modifiers ask for: Shift moves, Ctrl copies, as in
/// GTK and Qt. Falls back to what the request allows.
fn proposed_action(mask: u16, allowed: DragActions) -> DragAction {
    let shift = mask & u16::from(KeyButMask::SHIFT) != 0;
    let control = mask & u16::from(KeyButMask::CONTROL) != 0;
    let wanted = if shift && !control {
        DragAction::Move
    } else {
        DragAction::Copy
    };
    let allowed_action = |action: DragAction| match action {
        DragAction::Copy => allowed.contains(DragActions::COPY),
        DragAction::Move => allowed.contains(DragActions::MOVE),
        DragAction::Ask => allowed.contains(DragActions::ASK),
    };
    [wanted, DragAction::Copy, DragAction::Move, DragAction::Ask]
        .into_iter()
        .find(|&action| allowed_action(action))
        .unwrap_or(DragAction::Copy)
}

fn action_atom(atoms: &XcbAtoms, action: DragAction) -> Atom {
    match action {
        DragAction::Copy => atoms.XdndActionCopy,
        DragAction::Move => atoms.XdndActionMove,
        DragAction::Ask => atoms.XdndActionAsk,
    }
}

fn action_from_atom(atoms: &XcbAtoms, atom: Atom) -> Option<DragAction> {
    if atom == atoms.XdndActionCopy {
        Some(DragAction::Copy)
    } else if atom == atoms.XdndActionMove {
        Some(DragAction::Move)
    } else if atom == atoms.XdndActionAsk {
        Some(DragAction::Ask)
    } else {
        None
    }
}

/// `XdndActionList` atoms and the matching NUL-separated `XdndActionDescription`.
fn action_list(atoms: &XcbAtoms, actions: DragActions) -> (Vec<Atom>, String) {
    let mut list = Vec::new();
    let mut descriptions = String::new();
    for (flag, atom, description) in [
        (DragActions::COPY, atoms.XdndActionCopy, "Copy"),
        (DragActions::MOVE, atoms.XdndActionMove, "Move"),
        (DragActions::ASK, atoms.XdndActionAsk, "Ask"),
    ] {
        if actions.contains(flag) {
            list.push(atom);
            descriptions.push_str(description);
            descriptions.push('\0');
        }
    }
    (list, descriptions)
}

fn intern_all(
    conn: &XCBConnection,
    names: &[String],
) -> Result<Vec<(String, Atom)>, StartDragError> {
    let cookies = names
        .iter()
        .map(|name| conn.intern_atom(false, name.as_bytes()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(platform_error)?;
    names
        .iter()
        .zip(cookies)
        .map(|(name, cookie)| Ok((name.clone(), cookie.reply().map_err(platform_error)?.atom)))
        .collect()
}

fn fp1616_to_i16(value: i32) -> i16 {
    (value >> 16) as i16
}

fn platform_error(err: impl std::fmt::Display) -> StartDragError {
    StartDragError::Platform(err.to_string())
}
