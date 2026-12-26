// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Quick Look inside our window, over a place we leave free (ADR-000132).
//! macOS and Windows have such a view.

#[cfg(target_os = "macos")]
pub use mac::PreviewView;
#[cfg(target_os = "windows")]
#[path = "preview_view_windows.rs"]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::PreviewView;

/// There is none on this system.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub struct PreviewView(std::convert::Infallible);

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
impl PreviewView {
    /// None here.
    pub fn new(
        _: raw_window_handle::RawWindowHandle,
        _: futures::channel::mpsc::UnboundedSender<std::path::PathBuf>,
    ) -> Option<Self> {
        None
    }

    /// See the macOS one.
    pub fn can_show(_: &std::path::Path) -> bool {
        false
    }

    /// See the macOS one.
    pub fn show(&self, _: &std::path::Path) {
        match self.0 {}
    }

    /// See the macOS one.
    pub fn set_frame(&self, _: f64, _: f64, _: f64, _: f64) {
        match self.0 {}
    }

    /// See the macOS one.
    pub fn set_hidden(&self, _: bool) {
        match self.0 {}
    }

    /// See the macOS one.
    pub fn give_back_focus(&self) {
        match self.0 {}
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::path::Path;

    use objc2::{
        DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send,
        rc::Retained,
        runtime::{NSObjectProtocol, ProtocolObject},
    };
    use objc2_app_kit::{NSAutoresizingMaskOptions, NSEvent, NSView, NSWindowOrderingMode};
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, NSURL};
    use objc2_quick_look_ui::{QLPreviewItem, QLPreviewView, QLPreviewViewStyle};
    use raw_window_handle::RawWindowHandle;

    const KEY_TAB: u16 = 48;
    const KEY_ESCAPE: u16 = 53;

    define_class!(
        // SAFETY: NSView has no rules for subclasses that this one breaks,
        // and it has no Drop.
        #[unsafe(super(NSView))]
        #[thread_kind = MainThreadOnly]
        #[name = "DblcmdrPreviewHolder"]
        #[ivars = Retained<NSView>]
        struct Holder;

        // SAFETY: NSObjectProtocol has no rules of its own.
        unsafe impl NSObjectProtocol for Holder {}

        impl Holder {
            /// A key the preview, clicked before, has no use for: it is
            /// for the panels, as all that follow.
            #[unsafe(method(keyDown:))]
            fn key_down(&self, event: &NSEvent) {
                self.give_back_focus();
                if !matches!(event.keyCode(), KEY_TAB | KEY_ESCAPE) {
                    self.ivars().keyDown(event);
                }
            }
        }
    );

    impl Holder {
        fn give_back_focus(&self) {
            if let Some(window) = self.window() {
                window.makeFirstResponder(Some(self.ivars()));
            }
        }
    }

    /// The preview, over GPUI's own view.
    pub struct PreviewView {
        holder: Retained<Holder>,
        view: Retained<QLPreviewView>,
    }

    impl PreviewView {
        /// Whether it shows such a file: Quick Look has something for all.
        pub fn can_show(_: &Path) -> bool {
            true
        }

        /// An empty and hidden one in the window of `window`. On the main
        /// thread. Nothing comes back in the second one: Quick Look shows at
        /// least an icon.
        pub fn new(
            window: RawWindowHandle,
            _: futures::channel::mpsc::UnboundedSender<std::path::PathBuf>,
        ) -> Option<Self> {
            let mtm = MainThreadMarker::new()?;
            let RawWindowHandle::AppKit(handle) = window else {
                return None;
            };
            // SAFETY: the handle of a window that is there names its view, a
            // live NSView, and we are on the main thread.
            let ours: Retained<NSView> =
                unsafe { Retained::retain(handle.ns_view.as_ptr().cast()) }?;
            // SAFETY: as above; GPUI's view has a superview while its window
            // is open.
            let parent = unsafe { ours.superview() }?;
            let empty = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(100.0, 100.0));
            let this = Holder::alloc(mtm).set_ivars(ours.clone());
            // SAFETY: the initializer of NSView.
            let holder: Retained<Holder> = unsafe { msg_send![super(this), initWithFrame: empty] };
            // SAFETY: plain calls on the main thread.
            let view = unsafe {
                let view = QLPreviewView::initWithFrame_style(
                    QLPreviewView::alloc(mtm),
                    empty,
                    QLPreviewViewStyle::Normal,
                )?;
                // Closed by us when it goes.
                view.setShouldCloseWithWindow(false);
                view.setAutostarts(false);
                view
            };
            view.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            holder.setHidden(true);
            holder.addSubview(&view);
            parent.addSubview_positioned_relativeTo(
                &holder,
                NSWindowOrderingMode::Above,
                Some(&ours),
            );
            Some(Self { holder, view })
        }

        /// Shows the file at `path`, soon: Quick Look loads it by itself.
        pub fn show(&self, path: &Path) {
            let url = path
                .to_str()
                .map(|path| NSURL::fileURLWithPath(&NSString::from_str(path)));
            let item: Option<&ProtocolObject<dyn QLPreviewItem>> =
                url.as_deref().map(ProtocolObject::from_ref);
            // SAFETY: plain calls on the main thread; nil empties the view.
            unsafe {
                self.view.setPreviewItem(item);
                // The same file may have changed.
                self.view.refreshPreviewItem();
            }
        }

        /// Where it goes: from the top left corner of the window, in points.
        pub fn set_frame(&self, x: f64, y: f64, width: f64, height: f64) {
            // SAFETY: a plain call on the main thread.
            let Some(parent) = (unsafe { self.holder.superview() }) else {
                return;
            };
            // From the bottom, unless the view is one that counts from the top.
            let y = match parent.isFlipped() {
                true => y,
                false => parent.bounds().size.height - y - height,
            };
            let frame = NSRect::new(NSPoint::new(x, y), NSSize::new(width, height));
            if self.holder.frame() != frame {
                self.holder.setFrame(frame);
            }
        }

        /// Hides it under what we draw, such as a dialog.
        pub fn set_hidden(&self, hidden: bool) {
            if self.holder.isHidden() != hidden {
                if hidden {
                    self.give_back_focus();
                }
                self.holder.setHidden(hidden);
            }
        }

        /// Keys go to our own view again, if the preview has them.
        pub fn give_back_focus(&self) {
            let Some(window) = self.holder.window() else {
                return;
            };
            let has_it = window
                .firstResponder()
                .and_then(|first| first.downcast::<NSView>().ok())
                .is_some_and(|view| view.isDescendantOf(&self.holder));
            if has_it {
                self.holder.give_back_focus();
            }
        }
    }

    impl Drop for PreviewView {
        fn drop(&mut self) {
            self.give_back_focus();
            // SAFETY: plain calls on the main thread: the type cannot leave
            // it.
            unsafe { self.view.close() };
            self.holder.removeFromSuperview();
        }
    }
}
