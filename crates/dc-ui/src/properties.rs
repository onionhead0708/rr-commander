// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! `cm_FileProperties` (Alt+Enter): what the selection is, and its
//! permission bits to change (upstream `TfrmFileProperties`,
//! `doublecmd/src/ffileproperties.pas`).
//!
//! The dialog opens from the panel's rows, with no I/O; folder sizes,
//! owner names and a link's target follow from a background thread
//! (upstream `StartCalcFolderSize`). A bit that differs between the
//! selected items is "mixed" and left alone unless the user sets it, as
//! upstream's greyed check boxes. Unlike upstream, which writes the whole
//! mode to every item, only the bits the user changed are applied, so
//! "others may not read" on a tree keeps files non-executable and
//! folders enterable. Times, owner and group are fields: what is not touched
//! stays (upstream has a dialog of its own for that,
//! `fsetfileproperties.pas`).

use std::{
    ffi::OsString,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use dc_core::{
    Control,
    entry::{EntryKind, FileEntry},
};
use dc_vfs_local::ChangeModeOperation;
use futures::{StreamExt as _, channel::mpsc};
use gpui::{ClickEvent, Context, Entity, SharedString, Stateful, Window, div, prelude::*, px};
use gpui_component::{
    ActiveTheme as _, Disableable as _,
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
};

use crate::{
    buttons::{ButtonIcon, ButtonRow, icon_button},
    dialog::Dialog,
    format,
    i18n::{tr, trf},
    location::Location,
    ops::Planned,
    panel::FilePanel,
    workspace::Workspace,
};

/// The permission bits, in the order the dialog shows them: read, write,
/// execute for owner, group and others, then set-user-id, set-group-id
/// and sticky.
const BITS: [u32; 12] = [
    0o400, 0o200, 0o100, 0o040, 0o020, 0o010, 0o004, 0o002, 0o001, 0o4000, 0o2000, 0o1000,
];
/// Instead of them the attributes of Windows, in upstream's order.
const ATTRIBUTES: [(&str, u32); 4] = [
    ("Archive", 0x20),
    ("Read only", 0x1),
    ("Hidden", 0x2),
    ("System", 0x4),
];
const ROWS: [&str; 3] = ["Owner", "Group", "Others"];
const COLUMNS: [&str; 3] = ["Read", "Write", "Execute"];
const SPECIAL: [&str; 3] = ["Set user ID", "Set group ID", "Sticky"];

/// Label of the MIME type, which the background thread fills in.
const MEDIA_TYPE: &str = "Media type";

/// One permission bit in the dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bit {
    On,
    Off,
    /// Differs between the items; left as it is.
    Mixed,
}

/// The open properties dialog.
pub(crate) struct Properties {
    id: u64,
    panel: Entity<FilePanel>,
    /// The folder of the items, local or on a server; `None` elsewhere
    /// (read only).
    dir: Option<Location>,
    names: Vec<OsString>,
    title: SharedString,
    lines: Vec<(&'static str, SharedString)>,
    /// Size, owner, link target: filled in by the background thread.
    size: SharedString,
    owner: SharedString,
    link: Option<SharedString>,
    /// The items have Windows attributes, not permissions.
    windows: bool,
    /// Current state and the state on opening, per [`bit_masks`].
    bits: [Bit; 12],
    original: [Bit; 12],
    has_dirs: bool,
    recursive: bool,
    /// Times and owner; `None` where nothing can be changed.
    fields: Option<Fields>,
    /// Whether the bits can be changed (local items that are not all links).
    editable: bool,
    control: Control,
}

/// What can be typed, in the order of [`FIELDS`], and what was there first.
struct Fields {
    inputs: [Entity<InputState>; 4],
    first: [String; 4],
    /// How many of them: servers only change the first.
    shown: usize,
}

const FIELDS: [&str; 4] = ["Modified", "Accessed", "Owner", "Group"];

impl Fields {
    /// What the user typed into field `at`; `None` if it is as it was, or
    /// empty.
    fn changed(&self, at: usize, cx: &gpui::App) -> Option<String> {
        let text = self.inputs[at].read(cx).value().trim().to_owned();
        (!text.is_empty() && text != self.first[at]).then_some(text)
    }
}

/// Reads a date with or without a time of day, in local time, or `now`.
fn parse_time(text: &str) -> Option<std::time::SystemTime> {
    let text = text.trim();
    if text.eq_ignore_ascii_case("now") {
        return Some(std::time::SystemTime::now());
    }
    let time: jiff::civil::DateTime = match text.split_once([' ', 'T']) {
        None => text.parse::<jiff::civil::Date>().ok()?.into(),
        Some((date, time)) => {
            let time = time.trim();
            // jiff wants the seconds.
            let time = match time.matches(':').count() {
                1 => format!("{time}:00"),
                _ => time.to_owned(),
            };
            let date: jiff::civil::Date = date.parse().ok()?;
            date.to_datetime(time.parse().ok()?)
        }
    };
    let zoned = time.to_zoned(jiff::tz::TimeZone::system()).ok()?;
    Some(zoned.timestamp().into())
}

impl Drop for Properties {
    fn drop(&mut self) {
        self.control.cancel();
    }
}

/// What each bit of the dialog stands for; 0 for none.
fn bit_masks(windows: bool) -> [u32; 12] {
    match windows {
        true => std::array::from_fn(|at| ATTRIBUTES.get(at).map_or(0, |(_, mask)| *mask)),
        false => BITS,
    }
}

/// The initial bit states for `modes` (links left out by the caller).
pub(crate) fn initial_bits(modes: &[u32], windows: bool) -> [Bit; 12] {
    bit_masks(windows).map(|mask| {
        let on = modes.iter().filter(|&&mode| mode & mask != 0).count();
        match on {
            0 => Bit::Off,
            n if n == modes.len() => Bit::On,
            _ => Bit::Mixed,
        }
    })
}

/// The next state of a clicked bit: mixed bits cycle through mixed,
/// on, off; the others toggle.
pub(crate) fn next_bit(current: Bit, original: Bit) -> Bit {
    match (current, original) {
        (Bit::Mixed, _) => Bit::On,
        (Bit::On, _) => Bit::Off,
        (Bit::Off, Bit::Mixed) => Bit::Mixed,
        (Bit::Off, _) => Bit::On,
    }
}

/// The bits that are on and off; mixed bits are in neither.
pub(crate) fn masks(bits: &[Bit; 12], windows: bool) -> (u32, u32) {
    let mut on = 0;
    let mut off = 0;
    for (bit, mask) in bits.iter().zip(bit_masks(windows)) {
        match bit {
            Bit::On => on |= mask,
            Bit::Off => off |= mask,
            Bit::Mixed => {}
        }
    }
    (on, off)
}

/// The bits to set and to clear: only those the user changed.
pub(crate) fn changes(bits: &[Bit; 12], original: &[Bit; 12], windows: bool) -> (u32, u32) {
    let mut changed = *bits;
    for (bit, original) in changed.iter_mut().zip(original) {
        if bit == original {
            *bit = Bit::Mixed;
        }
    }
    masks(&changed, windows)
}

fn kind_text(entry: &FileEntry) -> &'static str {
    match entry.kind {
        EntryKind::Dir => tr("Folder"),
        EntryKind::File => tr("File"),
        EntryKind::Symlink { .. } => tr("Symbolic link"),
        _ => tr("Special file"),
    }
}

fn size_text(size: u64) -> String {
    if size == 1 {
        "1 byte".into()
    } else if size < 1024 {
        format!("{size} bytes")
    } else {
        format!(
            "{} ({} bytes)",
            format::size(size),
            format::exact_size(size)
        )
    }
}

/// What the background thread found.
struct Facts {
    size: String,
    owner: String,
    /// Names of the owner and the group; empty if they differ.
    user: String,
    group: String,
    link: Option<String>,
    /// MIME type of a single local item (upstream "Media type").
    mime: Option<String>,
}

fn gather(
    source: Option<std::sync::Arc<dyn dc_core::FileSource>>,
    dir: PathBuf,
    entries: Vec<FileEntry>,
    local: bool,
    control: Control,
) -> Option<Facts> {
    let has_dirs = entries.iter().any(|entry| entry.kind == EntryKind::Dir);
    let size = match (&source, has_dirs) {
        (Some(source), true) => {
            let stats = dc_core::calc_statistics(&**source, &dir, &entries, &control).ok()?;
            format!(
                // As Ctrl+L: the selected folders count too.
                "{}; Files: {}, Dirs: {}",
                size_text(stats.size),
                stats.files,
                stats.dirs
            )
        }
        _ => size_text(
            entries
                .iter()
                .filter(|entry| entry.kind == EntryKind::File)
                .map(|entry| entry.size)
                .sum(),
        ),
    };
    let one = |values: Vec<Option<u32>>| -> Option<u32> {
        let first = *values.first()?;
        values.iter().all(|&v| v == first).then_some(first)?
    };
    let name = |id: Option<u32>, lookup: fn(u32) -> Option<String>| match id {
        Some(id) => match lookup(id) {
            Some(name) => format!("{name} ({id})"),
            None => id.to_string(),
        },
        None => "*".into(),
    };
    let uid = one(entries.iter().map(|entry| entry.uid).collect());
    let gid = one(entries.iter().map(|entry| entry.gid).collect());
    let owner = if entries.iter().all(|entry| entry.uid.is_none()) {
        String::new()
    } else {
        format!(
            "{} / {}",
            name(uid, dc_platform::users::user_name),
            name(gid, dc_platform::users::group_name)
        )
    };
    let link = match entries.as_slice() {
        [entry] if local && entry.is_symlink() => std::fs::read_link(dir.join(&entry.name))
            .ok()
            .map(|target| target.display().to_string()),
        _ => None,
    };
    let mime = match entries.as_slice() {
        [entry] if local => Some(dc_platform::apps::mime_for_file(&dir.join(&entry.name))),
        _ => None,
    };
    let plain = |id: Option<u32>, lookup: fn(u32) -> Option<String>| {
        id.map_or_else(String::new, |id| {
            lookup(id).unwrap_or_else(|| id.to_string())
        })
    };
    Some(Facts {
        size,
        owner,
        user: plain(uid, dc_platform::users::user_name),
        group: plain(gid, dc_platform::users::group_name),
        link,
        mime,
    })
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

impl Workspace {
    /// `cm_FileProperties` on the active panel's selection (or cursor).
    pub(crate) fn open_properties(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self.active_panel().read(cx);
        if let [row] = panel.model().targets().as_slice()
            && let Location::Plugin { name, path } = panel.location().child(&row.entry.name)
        {
            return self.plugin_properties(name, path, window, cx);
        }
        self.show_properties(window, cx);
    }

    /// Our own window about the selection.
    pub(crate) fn show_properties(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self.active_panel().clone();
        let (location, entries, source) = {
            let p = panel.read(cx);
            let entries: Vec<FileEntry> = p
                .model()
                .targets()
                .iter()
                .map(|row| row.entry.clone())
                .collect();
            (p.location().clone(), entries, p.source().cloned())
        };
        if entries.is_empty() {
            return;
        }
        let local = matches!(location, Location::Local(_));
        let dir = location.source_path().to_owned();
        let modes: Vec<u32> = entries
            .iter()
            .filter(|entry| !entry.is_symlink())
            .filter_map(|entry| entry.mode.or(entry.attributes))
            .collect();
        let windows = entries.iter().all(|entry| entry.mode.is_none())
            && entries.iter().any(|entry| entry.attributes.is_some());
        let has_dirs = entries.iter().any(|entry| entry.kind == EntryKind::Dir);
        let mut lines = Vec::new();
        let title = match entries.as_slice() {
            [entry] => {
                lines.push((tr("Type"), kind_text(entry).into()));
                if local {
                    lines.push((tr(MEDIA_TYPE), "…".into()));
                }
                let full = |time| format::time_seconds(time).map(SharedString::from);
                let editable = local && !entry.is_symlink();
                // As the fields below: a server's time can be changed.
                let in_field = editable
                    || (location.server().is_some() && !entry.is_symlink() && entry.mode.is_some());
                for (label, time) in [
                    (tr("Created"), entry.created),
                    (tr("Modified"), entry.modified.filter(|_| !in_field)),
                    (tr("Accessed"), entry.accessed.filter(|_| !editable)),
                ] {
                    if let Some(text) = full(time) {
                        lines.push((label, text));
                    }
                }
                entry.name.to_string_lossy().into_owned()
            }
            _ => {
                let dirs = entries.iter().filter(|e| e.kind == EntryKind::Dir).count();
                format!("{} files, {} folders", entries.len() - dirs, dirs)
            }
        };
        let bits = initial_bits(&modes, windows);
        let server = location.server().is_some();
        let editable = !modes.is_empty() && (local || server);
        let fields = editable.then(|| {
            let time = |get: fn(&FileEntry) -> Option<std::time::SystemTime>| match &entries[..] {
                [one] => format::time_seconds(get(one)).unwrap_or_default(),
                _ => String::new(),
            };
            // Owner and group follow from the background thread.
            let first = [
                time(|e| e.modified),
                time(|e| e.accessed),
                String::new(),
                String::new(),
            ];
            let inputs = first.clone().map(|text| {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(tr("not changed"))
                        .default_value(text)
                });
                let subscription = cx.subscribe_in(
                    &input,
                    window,
                    |this: &mut Self, _, event: &InputEvent, window, cx| {
                        if let InputEvent::PressEnter { .. } = event {
                            this.apply_properties(window, cx);
                        }
                    },
                );
                self.keep(subscription);
                input
            });
            Fields {
                inputs,
                first,
                shown: match (server, windows) {
                    (true, _) => 1,
                    (_, true) => 2,
                    _ => FIELDS.len(),
                },
            }
        });
        let control = Control::new();
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        self.dialog = Some(Dialog::Properties(Box::new(Properties {
            id,
            panel,
            dir: (local || location.server().is_some()).then(|| location.clone()),
            names: entries.iter().map(|entry| entry.name.clone()).collect(),
            title: title.into(),
            lines,
            size: if has_dirs {
                "…".into()
            } else {
                SharedString::default()
            },
            owner: SharedString::default(),
            link: None,
            bits,
            original: bits,
            has_dirs,
            recursive: false,
            fields,
            windows,
            editable,
            control: control.clone(),
        })));
        window.focus(&self.dialog_focus, cx);
        cx.notify();

        let (sender, mut receiver) = mpsc::unbounded::<Facts>();
        std::thread::Builder::new()
            .name("properties".into())
            .spawn(move || {
                if let Some(facts) = gather(source, dir, entries, local, control) {
                    let _ = sender.unbounded_send(facts);
                }
            })
            .ok();
        cx.spawn_in(window, async move |this, cx| {
            if let Some(facts) = receiver.next().await {
                let _ = this.update_in(cx, |this, window, cx| {
                    if let Some(Dialog::Properties(p)) = &mut this.dialog
                        && p.id == id
                    {
                        p.size = facts.size.into();
                        match &mut p.fields {
                            None => p.owner = facts.owner.into(),
                            Some(fields) if fields.shown < 4 => p.owner = facts.owner.into(),
                            Some(fields) => {
                                for (at, name) in [(2, facts.user), (3, facts.group)] {
                                    // Not over what was typed already.
                                    if fields.inputs[at].read(cx).value().is_empty() {
                                        fields.inputs[at].update(cx, |input, cx| {
                                            input.set_value(name.clone(), window, cx)
                                        });
                                    }
                                    fields.first[at] = name;
                                }
                            }
                        }
                        p.link = facts.link.map(SharedString::from);
                        if let (Some(mime), Some(media)) = (
                            facts.mime,
                            p.lines
                                .iter_mut()
                                .find(|(label, _)| *label == tr(MEDIA_TYPE)),
                        ) {
                            media.1 = mime.into();
                        }
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn toggle_bit(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Dialog::Properties(p)) = &mut self.dialog
            && p.editable
        {
            p.bits[index] = next_bit(p.bits[index], p.original[index]);
            cx.notify();
        }
        // A clicked check box takes the focus; Enter and Esc belong to
        // the dialog.
        window.focus(&self.dialog_focus, cx);
    }

    fn toggle_recursive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Dialog::Properties(p)) = &mut self.dialog {
            p.recursive = !p.recursive;
            cx.notify();
        }
        window.focus(&self.dialog_focus, cx);
    }

    /// OK: change the bits, if anything is to change.
    pub(crate) fn apply_properties(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What cannot be read keeps the dialog open.
        let Some(Dialog::Properties(p)) = &self.dialog else {
            return;
        };
        let typed: [Option<String>; 4] = match &p.fields {
            Some(fields) => std::array::from_fn(|at| fields.changed(at, cx)),
            None => Default::default(),
        };
        let mut times = [None, None];
        for (at, time) in times.iter_mut().enumerate() {
            if let Some(text) = &typed[at] {
                *time = parse_time(text);
                if time.is_none() {
                    let message = trf!("{} is not a date and time (2026-12-24 18:30:00)", text);
                    return self.show_message(message, cx);
                }
            }
        }
        let [_, _, user, group] = typed;
        let Some(Dialog::Properties(p)) = self.dialog.take() else {
            return;
        };
        self.focus_active(window, cx);
        cx.notify();
        let Some(dir) = p.dir.clone().filter(|_| p.editable) else {
            return;
        };
        if p.bits == p.original && times == [None, None] && user.is_none() && group.is_none() {
            return;
        }
        let (set, clear) = changes(&p.bits, &p.original, p.windows);
        let what = match p.names.as_slice() {
            [one] => format!("\"{}\"", one.to_string_lossy()),
            names => format!("{} items", names.len()),
        };
        let (panel, name) = (p.panel.clone(), trf!("Change attributes of {what}", what));
        let dir = match dir {
            Location::Local(dir) => dir,
            Location::Remote { server, path } => {
                let operation = dc_vfs_net::ChangeRemoteModeOperation::new(
                    dc_vfs_net::Network::global().clone(),
                    server,
                    path,
                    p.names.clone(),
                    (set, clear),
                    p.recursive,
                );
                let planned = Planned {
                    name,
                    operation: Box::new(operation.with_modified(times[0])),
                };
                return self.start_operation(planned, false, Some(panel), None, cx);
            }
            Location::Archive { .. } | Location::Plugin { .. } => return,
        };
        let paths: Vec<PathBuf> = p.names.iter().map(|name| dir.join(name)).collect();
        let operation =
            ChangeModeOperation::new(paths, set, clear, p.recursive).with_times(times[0], times[1]);
        // Names of users may come from a server.
        let ids = crate::location::file_task(move || {
            let id = |name: Option<String>, find: fn(&str) -> Option<u32>| match name {
                Some(name) => find(&name).map(Some).ok_or(name),
                None => Ok(None),
            };
            let user = id(user, dc_platform::users::user_id)?;
            Ok::<_, String>((user, id(group, dc_platform::users::group_id)?))
        });
        cx.spawn(async move |this, cx| {
            let ids = ids.await;
            this.update(cx, |this, cx| match ids {
                Ok((user, group)) => {
                    let planned = Planned {
                        name,
                        operation: Box::new(operation.with_owner(user, group)),
                    };
                    this.start_operation(planned, false, Some(panel), None, cx);
                }
                Err(unknown) => {
                    this.show_message(trf!("There is no user or group {}", unknown), cx)
                }
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn render_properties(
        &self,
        p: &Properties,
        body: Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<gpui::Div> {
        let theme = cx.theme().clone();
        let line = |label: &'static str, value: SharedString| {
            div()
                .flex()
                .flex_row()
                .gap_3()
                .child(
                    div()
                        .w(px(96.0))
                        .flex_none()
                        .text_color(theme.muted_foreground)
                        .child(label),
                )
                .child(
                    div()
                        .flex_1()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(value),
                )
        };
        let check =
            |index: usize, label: SharedString| {
                let bit = p.bits[index];
                let label = if bit == Bit::Mixed {
                    SharedString::from(format!("{label} (mixed)"))
                } else {
                    label
                };
                Checkbox::new(("bit", index))
                    .label(label)
                    .checked(bit == Bit::On)
                    .disabled(!p.editable)
                    .on_click(cx.listener(move |this, _: &bool, window, cx| {
                        this.toggle_bit(index, window, cx)
                    }))
            };
        let mut info = div().flex().flex_col().gap_1();
        if let Some(dir) = &p.dir {
            info = info.child(line(tr("Folder"), dir.to_string().into()));
        }
        for (label, value) in &p.lines {
            info = info.child(line(label, value.clone()));
        }
        if !p.size.is_empty() {
            info = info.child(line(tr("Size"), p.size.clone()));
        }
        if let Some(fields) = &p.fields {
            for (label, input) in FIELDS.iter().zip(&fields.inputs).take(fields.shown) {
                info = info.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .w(px(96.0))
                                .flex_none()
                                .text_color(theme.muted_foreground)
                                .child(tr(label)),
                        )
                        .child(div().w(px(220.0)).child(Input::new(input))),
                );
            }
        }
        if !p.owner.is_empty() {
            info = info.child(line(tr("Owner"), p.owner.clone()));
        }
        if let Some(link) = &p.link {
            info = info.child(line(tr("Points to"), link.clone()));
        }
        let mut grid = div().flex().flex_col().gap_1();
        if p.windows {
            for (at, (label, _)) in ATTRIBUTES.iter().enumerate() {
                grid = grid.child(check(at, tr(label).into()));
            }
        }
        for (row, name) in ROWS.iter().enumerate().filter(|_| !p.windows) {
            let mut cells = div()
                .flex()
                .flex_row()
                .gap_3()
                .child(div().w(px(96.0)).flex_none().child(tr(name)));
            for (column, label) in COLUMNS.iter().enumerate() {
                cells = cells.child(
                    div()
                        .w(px(130.0))
                        .child(check(row * 3 + column, tr(label).into())),
                );
            }
            grid = grid.child(cells);
        }
        let mut special = div()
            .flex()
            .flex_row()
            .gap_3()
            .child(div().w(px(96.0)).flex_none());
        for (i, label) in SPECIAL.iter().enumerate() {
            special = special.child(div().w(px(130.0)).child(check(9 + i, tr(label).into())));
        }
        if !p.windows {
            grid = grid.child(special);
        }
        let (set, clear) = masks(&p.bits, p.windows);
        let summary = if p.bits.contains(&Bit::Mixed) {
            "mixed".to_owned()
        } else {
            let mode = (set & !clear) & 0o7777;
            match p.windows {
                true => dc_core::entry::windows_attributes_text(mode),
                false => format!("{mode:04o}  {}", &dc_core::entry::mode_text(mode)[1..]),
            }
        };
        let mut buttons = ButtonRow::new();
        if p.editable {
            buttons = buttons.accept(
                icon_button(&theme, "ok", ButtonIcon::Check, tr("OK"), true).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| this.apply_properties(window, cx),
                )),
            );
        }
        buttons = buttons.cancel(
            icon_button(&theme, "cancel", ButtonIcon::Cross, tr("Close"), false).on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.cancel_dialog(window, cx);
                }),
            ),
        );
        body.child(
            div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(p.title.clone()),
        )
        .child(info)
        .child(div().h(px(1.0)).bg(theme.border))
        .child(grid)
        .child(line(tr("Mode"), summary.into()))
        .when(!p.editable, |body| {
            body.child(
                div()
                    .text_color(theme.muted_foreground)
                    .child(if p.dir.is_none() {
                        tr("Attributes cannot be changed here")
                    } else {
                        tr("Links have no attributes of their own")
                    }),
            )
        })
        .when(p.editable && p.has_dirs, |body| {
            body.child(
                Checkbox::new("recursive")
                    .label(tr("Apply to the contents of folders too"))
                    .checked(p.recursive)
                    .on_click(
                        cx.listener(|this, _: &bool, window, cx| this.toggle_recursive(window, cx)),
                    ),
            )
        })
        .child(buttons)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_times() {
        let shown = |text: &str| format::time_seconds(parse_time(text)).unwrap_or_default();
        assert_eq!(shown("2026-12-24 18:30:05"), "2026-12-24 18:30:05");
        assert_eq!(shown(" 2026-12-24 18:30 "), "2026-12-24 18:30:00");
        assert_eq!(shown("2026-12-24"), "2026-12-24 00:00:00");
        assert!(parse_time("now").is_some());
        for wrong in ["", "yesterday", "2026-13-01", "2026-12-24 25:00", "18:30"] {
            assert!(parse_time(wrong).is_none(), "{wrong}");
        }
    }

    #[test]
    fn bits_of_several_items_are_on_off_or_mixed() {
        let bits = initial_bits(&[0o644, 0o640], false);
        assert_eq!(&bits[..3], &[Bit::On, Bit::On, Bit::Off]);
        assert_eq!(bits[6], Bit::Mixed, "others read");
        assert_eq!(masks(&bits, false), (0o640, 0o7133));
    }

    #[test]
    fn only_changed_bits_are_applied() {
        let original = initial_bits(&[0o755], false);
        let mut bits = original;
        bits[4] = Bit::On; // group write
        bits[6] = Bit::Off; // others read
        assert_eq!(changes(&bits, &original, false), (0o020, 0o004));
        assert_eq!(changes(&original, &original, false), (0, 0));
        // Read-only is taken away, whatever else the file is.
        let original = initial_bits(&[0x21], true);
        let mut bits = original;
        bits[1] = Bit::Off;
        assert_eq!(changes(&bits, &original, true), (0, 0x1));
    }

    #[test]
    fn mixed_bits_cycle_and_plain_bits_toggle() {
        assert_eq!(next_bit(Bit::Mixed, Bit::Mixed), Bit::On);
        assert_eq!(next_bit(Bit::On, Bit::Mixed), Bit::Off);
        assert_eq!(next_bit(Bit::Off, Bit::Mixed), Bit::Mixed);
        assert_eq!(next_bit(Bit::On, Bit::On), Bit::Off);
        assert_eq!(next_bit(Bit::Off, Bit::On), Bit::On);
    }
}
