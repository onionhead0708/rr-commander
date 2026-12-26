// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Quick Look's panel, as Finder shows it with the space bar. AppKit asks
//! the responders of the main window, one after the other, who runs the
//! panel: ours is put behind the window, the last to be asked.

use std::{
    cell::{Cell, RefCell},
    path::Path,
};

use futures::channel::mpsc::UnboundedSender;
use objc2::{
    DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{
    NSEvent, NSEventModifierFlags, NSEventType, NSResponder, NSView, NSWindowDelegate,
};
use objc2_foundation::{NSInteger, NSString, NSURL};
use objc2_quick_look_ui::{
    QLPreviewItem, QLPreviewPanel, QLPreviewPanelDataSource, QLPreviewPanelDelegate,
};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};

use crate::preview::{Direction, Event};

/// Key codes: they name places on the keyboard, not letters.
const KEY_Q: u16 = 12;
const KEY_LEFT: u16 = 123;
const KEY_RIGHT: u16 = 124;
const KEY_DOWN: u16 = 125;
const KEY_UP: u16 = 126;

struct State {
    file: RefCell<Option<Retained<NSURL>>>,
    attached: Cell<bool>,
    events: UnboundedSender<Event>,
}

define_class!(
    // SAFETY: NSResponder has no rules for subclasses that this one breaks,
    // and it has no Drop.
    #[unsafe(super(NSResponder))]
    #[thread_kind = MainThreadOnly]
    #[name = "DblcmdrPreviewController"]
    #[ivars = State]
    struct Controller;

    // SAFETY: NSObjectProtocol has no rules of its own.
    unsafe impl NSObjectProtocol for Controller {}

    /// `QLPreviewPanelController`, an informal protocol.
    impl Controller {
        #[unsafe(method(acceptsPreviewPanelControl:))]
        fn accepts(&self, _panel: Option<&QLPreviewPanel>) -> bool {
            true
        }

        #[unsafe(method(beginPreviewPanelControl:))]
        fn begin(&self, panel: Option<&QLPreviewPanel>) {
            if let Some(panel) = panel {
                // SAFETY: the panel keeps neither; `end` takes them back, and
                // this object is never freed (see `Preview::new`).
                unsafe {
                    panel.setDataSource(Some(ProtocolObject::from_ref(self)));
                    panel.setDelegate(Some(self));
                }
            }
        }

        #[unsafe(method(endPreviewPanelControl:))]
        fn end(&self, panel: Option<&QLPreviewPanel>) {
            if let Some(panel) = panel {
                // SAFETY: both may be nil.
                unsafe {
                    panel.setDataSource(None);
                    panel.setDelegate(None);
                }
            }
        }
    }

    // SAFETY: the methods have the types the protocol asks for.
    unsafe impl QLPreviewPanelDataSource for Controller {
        #[unsafe(method(numberOfPreviewItemsInPreviewPanel:))]
        fn count(&self, _panel: Option<&QLPreviewPanel>) -> NSInteger {
            self.ivars().file.borrow().is_some().into()
        }

        #[unsafe(method_id(previewPanel:previewItemAtIndex:))]
        fn item(
            &self,
            _panel: Option<&QLPreviewPanel>,
            _index: NSInteger,
        ) -> Option<Retained<ProtocolObject<dyn QLPreviewItem>>> {
            let file = self.ivars().file.borrow().clone();
            file.map(ProtocolObject::from_retained)
        }
    }

    // SAFETY: only optional methods.
    unsafe impl NSWindowDelegate for Controller {}

    // SAFETY: the method has the type the protocol asks for.
    unsafe impl QLPreviewPanelDelegate for Controller {
        #[unsafe(method(previewPanel:handleEvent:))]
        fn handle(&self, panel: Option<&QLPreviewPanel>, event: Option<&NSEvent>) -> bool {
            event.is_some_and(|event| self.pressed(panel, event))
        }
    }
);

impl Controller {
    /// A key the panel has no use for. Whether it was for us.
    fn pressed(&self, panel: Option<&QLPreviewPanel>, event: &NSEvent) -> bool {
        if event.r#type() != NSEventType::KeyDown {
            return false;
        }
        let direction = match event.keyCode() {
            KEY_UP => Direction::Up,
            KEY_DOWN => Direction::Down,
            KEY_LEFT => Direction::Left,
            KEY_RIGHT => Direction::Right,
            // The key that opened it.
            KEY_Q
                if event
                    .modifierFlags()
                    .contains(NSEventModifierFlags::Control) =>
            {
                if let Some(panel) = panel {
                    panel.orderOut(None);
                }
                return true;
            }
            _ => return false,
        };
        let _ = self.ivars().events.unbounded_send(Event::Step(direction));
        true
    }
}

/// The preview window.
pub struct Preview(Option<Retained<Controller>>);

impl Preview {
    /// Shows nothing yet. What happens in the window goes to `events`. On the
    /// main thread.
    pub fn new(events: UnboundedSender<Event>) -> Self {
        let Some(mtm) = MainThreadMarker::new() else {
            return Self(None);
        };
        let this = Controller::alloc(mtm).set_ivars(State {
            file: RefCell::default(),
            attached: Cell::new(false),
            events,
        });
        // SAFETY: the initializer of NSResponder.
        let controller: Retained<Controller> = unsafe { msg_send![super(this), init] };
        // The window and the panel hold it without owning it: it stays for
        // as long as the program runs. There is one main window.
        std::mem::forget(controller.clone());
        Self(Some(controller))
    }

    /// Lets the window of `window` run the panel.
    pub fn attach(
        &self,
        window: RawWindowHandle,
        _: Option<RawDisplayHandle>,
    ) -> impl Future<Output = ()> + use<> {
        if let (Some(controller), RawWindowHandle::AppKit(handle)) = (&self.0, window)
            && !controller.ivars().attached.get()
        {
            // SAFETY: the handle of a window that is there names its view, and
            // we are on the main thread, or there would be no controller.
            let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
            if let Some(window) = view.window() {
                // SAFETY: neither is kept by the other; the controller is
                // never freed, and what came after the window comes after it.
                unsafe {
                    controller.setNextResponder(window.nextResponder().as_deref());
                    window.setNextResponder(Some(controller));
                }
                controller.ivars().attached.set(true);
            }
        }
        std::future::ready(())
    }

    fn panel(&self) -> Option<Retained<QLPreviewPanel>> {
        let mtm = MainThreadMarker::new()?;
        // SAFETY: plain calls on the main thread.
        unsafe {
            QLPreviewPanel::sharedPreviewPanelExists(mtm)
                .then(|| QLPreviewPanel::sharedPreviewPanel(mtm))
                .flatten()
        }
    }

    /// Whether the window is open.
    pub fn is_showing(&self) -> bool {
        self.panel().is_some_and(|panel| panel.isVisible())
    }

    /// Opens the window with the file at `path`, or shows it in the open one.
    pub fn show(&self, path: &Path) {
        let (Some(controller), Some(mtm)) = (&self.0, MainThreadMarker::new()) else {
            return;
        };
        let Some(path) = path.to_str() else {
            let message = format!("{}: not a name macOS can show", path.display());
            let events = &controller.ivars().events;
            let _ = events.unbounded_send(Event::Failed(message));
            return;
        };
        let url = NSURL::fileURLWithPath(&NSString::from_str(path));
        controller.ivars().file.replace(Some(url));
        // SAFETY: plain calls on the main thread.
        let Some(panel) = (unsafe { QLPreviewPanel::sharedPreviewPanel(mtm) }) else {
            return;
        };
        if panel.isVisible() {
            // SAFETY: as above; the panel asks the data source again.
            unsafe { panel.reloadData() };
        } else {
            // It looks for its controller on the way.
            panel.makeKeyAndOrderFront(None);
        }
    }

    /// Shows the file at `path` if the window is still open.
    pub fn follow(&self, path: &Path) {
        if self.is_showing() {
            self.show(path);
        }
    }

    /// Closes the window, if it is open.
    pub fn close(&self) {
        if let Some(panel) = self.panel().filter(|panel| panel.isVisible()) {
            panel.orderOut(None);
        }
    }
}
