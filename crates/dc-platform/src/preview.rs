// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The desktop's own preview window for a file (ADR-000128): Quick Look on
//! macOS, GNOME's previewer ("Sushi") on Linux. Both have a viewer for each
//! kind of file and tell us about the arrow keys pressed in them.

#[cfg(target_os = "linux")]
pub use crate::preview_linux::Preview;
#[cfg(target_os = "macos")]
pub use crate::preview_mac::Preview;

/// What comes back from the preview window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// An arrow key: another file is wanted.
    Step(Direction),
    /// This desktop has no previewer installed.
    Missing,
    /// It could not be shown.
    Failed(String),
}

/// An arrow key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// ↑
    Up,
    /// ↓
    Down,
    /// ←
    Left,
    /// →
    Right,
}

/// Whether this desktop may have one: Windows shows files in the panel only.
pub const AVAILABLE: bool = cfg!(not(windows));

/// There is none on this system.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub struct Preview(futures::channel::mpsc::UnboundedSender<Event>);

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl Preview {
    /// See the Linux one.
    pub fn new(events: futures::channel::mpsc::UnboundedSender<Event>) -> Self {
        Self(events)
    }

    /// See the Linux one.
    pub fn attach(
        &self,
        _: raw_window_handle::RawWindowHandle,
        _: Option<raw_window_handle::RawDisplayHandle>,
    ) -> impl Future<Output = ()> + use<> {
        std::future::ready(())
    }

    /// See the Linux one.
    pub fn is_showing(&self) -> bool {
        false
    }

    /// See the Linux one.
    pub fn show(&self, _: &std::path::Path) {
        let _ = self.0.unbounded_send(Event::Missing);
    }

    /// See the Linux one.
    pub fn follow(&self, _: &std::path::Path) {}

    /// See the Linux one.
    pub fn close(&self) {}
}
