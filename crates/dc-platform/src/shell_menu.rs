// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Explorer's own menu for files, with entries of ours in it (ADR-000153;
//! upstream `TShellContextMenu`,
//! `doublecmd/src/platform/win/ushellcontextmenu.pas`).

use std::path::PathBuf;

/// Whether this system has such a menu.
pub const AVAILABLE: bool = cfg!(windows);

/// What the menu is for.
#[derive(Clone, Debug)]
pub enum Subject {
    /// Files and folders.
    Files(Vec<PathBuf>),
    /// The folder itself: a click beside the files.
    Folder(PathBuf),
}

/// The menu to show.
#[derive(Clone, Debug)]
pub struct Request {
    pub subject: Subject,
    /// Its place in our window in logical pixels.
    pub at: (f32, f32),
    /// Shift is held: the shell shows more.
    pub extended: bool,
    /// Our entries, `None` for a line between them.
    pub own: Vec<Option<String>>,
    /// The sub-menu that holds them; without a name they come first.
    pub own_title: Option<String>,
}

/// What the user chose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Nothing, or the shell has done it.
    Done,
    /// The entry of ours with this number.
    Own(usize),
    /// Something of the shell that we do ourselves, by its verb: `rename`,
    /// `delete`, `cut`, `copy`, `paste`, `newfolder`, `copyaspath`, and
    /// `open` for a folder.
    Verb(String),
    /// The shell has no menu for this: ours is to be shown.
    NoMenu(String),
    /// It could not do what was chosen.
    Failed(String),
}

#[cfg(target_os = "windows")]
#[path = "shell_menu_windows.rs"]
mod imp;

/// Shows the menu over the window `ours`, on a thread of its own.
#[cfg(target_os = "windows")]
pub fn show(
    ours: raw_window_handle::RawWindowHandle,
    request: Request,
) -> futures::channel::oneshot::Receiver<Choice> {
    imp::show(ours, request)
}

/// There is none here.
#[cfg(not(target_os = "windows"))]
pub fn show(
    _: raw_window_handle::RawWindowHandle,
    _: Request,
) -> futures::channel::oneshot::Receiver<Choice> {
    let (sender, receiver) = futures::channel::oneshot::channel();
    let _ = sender.send(Choice::NoMenu(String::new()));
    receiver
}
