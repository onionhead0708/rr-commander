// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The drives: the bar with a button per drive, the line under it (drive
//! button, free space, `*` `/` `..` `~` `<`), and the list of drives
//! (ADR-000098, ADR-000130; upstream `CreateDiskPanel` of
//! `doublecmd/src/fmain.pas` and `doublecmd/src/udriveslist.pas`).

use std::{cell::Cell, path::PathBuf, rc::Rc};

use dc_platform::mounts::Drive;
use gpui::{
    App, Bounds, ClickEvent, Context, KeyDownEvent, MouseButton, Pixels, SharedString, Window,
    anchored, deferred, div, prelude::*, px,
};
use gpui_component::ActiveTheme as _;

use crate::{
    config::Config,
    dialog::{Dialog, MenuAt},
    format,
    i18n::{tr, tr_command, trf},
    line_icons::{device_pixels, line_icon},
    location::{Location, home_dir},
    panel::FilePanel,
    style,
    workspace::{SideId, Workspace, bounds_probe},
};

/// Upstream's virtual drive: the list of file system plugins.
const PLUGINS: &str = "//";

/// The open list of drives.
pub(crate) struct DriveList {
    side: SideId,
    at: MenuAt,
    /// `None`: the panel is on none of them. One past the drives is the
    /// row of the plugins.
    selected: Option<usize>,
    drives: Vec<Drive>,
    /// Free and whole size of each, once read.
    space: Vec<Option<(u64, u64)>>,
}

/// A menu under a button.
fn under(button: &Rc<Cell<Bounds<Pixels>>>) -> MenuAt {
    MenuAt::below(button.get().bottom_left())
}

fn drive_icon(drive: Option<&Drive>, scale: f32, cx: &mut Context<Workspace>) -> gpui::AnyElement {
    let name = match drive {
        None => "drive-plugins",
        Some(drive) if drive.is_network() => "drive-network",
        Some(drive) if drive.removable => "drive-removable",
        Some(_) => "drive-disk",
    };
    named_icon(name, scale, cx)
}

/// The line icon `name` in a window of `scale`, in whole device pixels.
fn named_icon(name: &str, scale: f32, cx: &App) -> gpui::AnyElement {
    let pixels = device_pixels(14.0, scale);
    let size = px(pixels as f32 / scale);
    match line_icon(name, cx.theme().mode.is_dark(), pixels) {
        Some(image) => gpui::img(image).flex_none().size(size).into_any_element(),
        None => div().size(size).into_any_element(),
    }
}

/// The drive whose name starts with `typed` (upstream `CheckShortcut`; the
/// case does not matter here on any system). One past them for `/`-named
/// plugins only when no drive has it.
fn drive_of_letter(drives: &[Drive], typed: &str) -> Option<usize> {
    let typed = typed.to_lowercase();
    if typed.is_empty() {
        return None;
    }
    let found = drives
        .iter()
        .position(|drive| drive.label.to_lowercase().starts_with(&typed));
    found.or_else(|| PLUGINS.starts_with(&typed).then_some(drives.len()))
}

/// The free space shown in a side's drive line (upstream
/// `UpdateFreeSpace`), read off the UI thread.
#[derive(Default)]
pub(crate) struct DriveSpace {
    /// The place and the panel's change count it was read for.
    key: Option<(Location, u64)>,
    /// Free and total bytes.
    bytes: Option<(u64, u64)>,
    /// A read is under way.
    busy: bool,
}

/// The drives not hidden by `[behavior] hidden-drives` (upstream
/// `gDriveBlackList`, `fmain.pas` `UpdateDiskCount`): masks against the
/// mount point or the device.
pub(crate) fn visible_drives(mut drives: Vec<Drive>, cx: &App) -> Vec<Drive> {
    let masks = Config::get(cx).settings.behavior.hidden_drives.trim();
    if !masks.is_empty() {
        let hidden = dc_core::MaskList::new(masks);
        drives.retain(|drive| {
            !hidden.matches(&drive.path.to_string_lossy()) && !hidden.matches(&drive.source)
        });
    }
    drives
}

/// The drive line's text (upstream `rsFreeMsg`).
fn free_text(free: u64, total: u64, short: bool) -> String {
    if short {
        // `rsFreeMsgShort`.
        return format!("{} free", format::size(free));
    }
    format!("{} of {} free", format::size(free), format::size(total))
}

impl Workspace {
    /// The drive that holds `location` (longest mount point prefix); one
    /// past the drives for the file system plugins.
    pub(crate) fn drive_index(&self, location: &Location) -> Option<usize> {
        let location = location.outermost();
        let path = match &location {
            Location::Local(path) => path,
            Location::Archive { archive, .. } => archive,
            Location::Git { version, .. } => &version.root,
            // Upstream's virtual drive `//`, after the others.
            Location::Plugin { .. } => return Some(self.drives.len()),
            Location::Remote { .. } => return None,
        };
        self.drives
            .iter()
            .enumerate()
            .filter(|(_, drive)| path.starts_with(&drive.path))
            .max_by_key(|(_, drive)| drive.path.as_os_str().len())
            .map(|(index, _)| index)
    }

    pub(crate) fn open_drive(
        &mut self,
        side: SideId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The folder being left, for coming back to its drive.
        let leaving = self.side_panel(side).read(cx).location().clone();
        let here = self.drive_index(&leaving);
        if let Location::Local(_) = leaving
            && let Some(from) = self.drive_index(&leaving).and_then(|i| self.drives.get(i))
        {
            self.drive_places.insert(from.path.clone(), leaving);
        }
        if index == self.drives.len() {
            let panel = self.sides[side as usize].panel().clone();
            panel.update(cx, |panel, cx| {
                panel.navigate(Location::plugin_list(), None, cx)
            });
            return self.activate_side(side, window, cx);
        }
        let Some(drive) = self.drives.get(index) else {
            return;
        };
        // Upstream `gGoToRoot` off: back to the folder last used there.
        let location = match Config::get(cx).settings.misc.go_to_root {
            true => None,
            // On this drive already: up to its root, as upstream.
            false if here == Some(index) => None,
            false => self.drive_places.get(&drive.path).cloned(),
        }
        .unwrap_or_else(|| Location::Local(drive.path.clone()));
        let panel = self.sides[side as usize].panel().clone();
        panel.update(cx, |panel, cx| panel.navigate(location, None, cx));
        self.activate_side(side, window, cx);
    }

    /// Alt+F1 / Alt+F2 (upstream `cm_LeftOpenDrives`, `cm_RightOpenDrives`)
    /// and a click on the drive button: the list opens under the button.
    pub(crate) fn drive_list(&mut self, side: SideId, window: &mut Window, cx: &mut Context<Self>) {
        let location = self.sides[side as usize]
            .panel()
            .read(cx)
            .location()
            .clone();
        let at = match Config::get(cx).settings.layout.drive_button {
            true => under(&self.drive_button_bounds[side as usize]),
            false => self.at_list(side),
        };
        self.menu_parents.clear();
        self.dialog = Some(Dialog::Drives(DriveList {
            side,
            at,
            selected: self.drive_index(&location),
            space: vec![None; self.drives.len()],
            drives: self.drives.clone(),
        }));
        for drive in &self.drives {
            // As upstream: servers may take long to say.
            if drive.is_network() {
                continue;
            }
            let path = drive.path.clone();
            let read = {
                let path = path.clone();
                crate::location::file_task(move || dc_platform::mounts::disk_space(&path))
            };
            cx.spawn(async move |this, cx| {
                let bytes = read.await;
                this.update(cx, |this, cx| {
                    if let Some(Dialog::Drives(list)) = &mut this.dialog
                        && let Some(at) = list.drives.iter().position(|d| d.path == path)
                    {
                        list.space[at] = bytes;
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
        window.focus(&self.dialog_focus, cx);
        cx.notify();
    }

    /// Goes to row `index` of the open list.
    fn pick_drive(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Drives(list)) = self.dialog.take() else {
            return;
        };
        // The drives may have changed since the list opened.
        let now = match list.drives.get(index) {
            Some(drive) => self.drives.iter().position(|d| d.path == drive.path),
            None => Some(self.drives.len()),
        };
        match now {
            Some(index) => self.open_drive(list.side, index, window, cx),
            None => self.focus_active(window, cx),
        }
        cx.notify();
    }

    /// Upstream `TDrivesListPopup.KeyDownEvent`.
    pub(crate) fn on_drives_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Dialog::Drives(list)) = &mut self.dialog else {
            return;
        };
        let last = list.drives.len();
        match event.keystroke.key.as_str() {
            "escape" => {
                self.cancel_dialog(window, cx);
            }
            "enter" | "space" => {
                if let Some(index) = list.selected {
                    self.pick_drive(index, window, cx);
                }
            }
            "home" | "pageup" => list.selected = Some(0),
            "end" | "pagedown" => list.selected = Some(last),
            "up" | "left" => {
                list.selected = Some(list.selected.map_or(last, |i| i.saturating_sub(1)))
            }
            "down" | "right" => {
                list.selected = Some(list.selected.map_or(0, |i| (i + 1).min(last)))
            }
            _ => {
                // The first letter of a name goes there.
                if !event.keystroke.modifiers.modified()
                    && let Some(typed) = event.keystroke.key_char.as_deref()
                    && let Some(index) = drive_of_letter(&list.drives, typed)
                {
                    self.pick_drive(index, window, cx);
                }
            }
        }
        cx.notify();
    }

    /// The open list: icon, name, place, file system, free and whole size
    /// (upstream `TDrivesListPopup`).
    pub(crate) fn render_drive_list(
        &self,
        list: &DriveList,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let mut rows: Vec<[String; 4]> = list
            .drives
            .iter()
            .zip(&list.space)
            .map(|(drive, space)| {
                [
                    drive.full_label(),
                    drive.path.display().to_string(),
                    drive.fs_type.clone(),
                    space
                        .map(|(free, total)| {
                            format!("{}/{}", format::size(free), format::size(total))
                        })
                        .unwrap_or_default(),
                ]
            })
            .collect();
        rows.push([
            PLUGINS.into(),
            tr_command("cm_OpenVirtualFileSystemList", "caption", "Open &VFS List")
                .replace('&', ""),
            "VFS".into(),
            String::new(),
        ]);
        // A column each, so that they are as wide as their widest text.
        let row_height = px(24.0);
        let cell = |index: usize, last: bool| {
            div()
                .h(row_height)
                .px_2()
                .flex()
                .items_center()
                .whitespace_nowrap()
                .when(!last, |cell| cell.border_r_1().border_color(theme.border))
                .when(list.selected == Some(index), |cell| {
                    cell.bg(theme.list_active)
                })
        };
        let icons: Vec<_> = (0..rows.len())
            .map(|index| {
                let icon = drive_icon(list.drives.get(index), scale, cx);
                cell(index, false).border_r_0().child(icon)
            })
            .collect();
        let mut table = div()
            .flex()
            .flex_row()
            .child(div().flex_none().children(icons));
        for column in 0..4 {
            table = table.child(
                div()
                    .when(column == 1, |c| c.flex_1().min_w_0())
                    .when(column != 1, |c| c.flex_none())
                    .children(rows.iter().enumerate().map(|(index, row)| {
                        cell(index, column == 3)
                            .when(column == 1, |c| c.overflow_hidden())
                            .when(column == 3, |c| c.justify_end())
                            .child(row[column].clone())
                    })),
            );
        }
        // Over them the rows, for the mouse.
        let hits = div()
            .absolute()
            .inset_0()
            .children((0..rows.len()).map(|index| {
                div()
                    .id(("drive-row", index))
                    .h(row_height)
                    .cursor_pointer()
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if let Some(Dialog::Drives(list)) = &mut this.dialog
                            && list.selected != Some(index)
                        {
                            list.selected = Some(index);
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| this.pick_drive(index, window, cx)),
                    )
                    .on_mouse_up(
                        MouseButton::Right,
                        cx.listener(move |this, _, window, cx| {
                            if let Some(Dialog::Drives(list)) = &this.dialog
                                && let Some(drive) = list.drives.get(index).cloned()
                            {
                                this.drive_menu(Some(drive), window, cx);
                            }
                        }),
                    )
            }));
        let menu = crate::fonts::font(crate::fonts::Place::TreeViewMenu, cx)
            .apply(div())
            .id("drive-list")
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .track_focus(&self.dialog_focus)
            .on_key_down(cx.listener(Self::on_dialog_key))
            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                this.cancel_dialog(window, cx);
            }))
            .max_w(px(640.0))
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .shadow_lg()
            .child(div().relative().child(table).child(hits));
        deferred(
            anchored()
                .position(list.at.point)
                .anchor(list.at.corner)
                .snap_to_window_with_margin(px(4.0))
                .child(menu),
        )
        .with_priority(1)
        .into_any_element()
    }

    /// The bar with a button per drive (upstream `dskLeft` / `dskRight`,
    /// `CreateDiskPanel`), the drive of the panel's folder pressed.
    pub(crate) fn render_drive_bar(
        &self,
        id: SideId,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme().clone();
        let location = self.sides[id as usize].panel().read(cx).location().clone();
        let current = self.drive_index(&location);
        let drop_bg = theme.list_active_border.opacity(0.25);
        let tips = self.dialog.is_none();
        let buttons: Vec<_> = (0..=self.drives.len())
            .map(|index| {
                let drive = self.drives.get(index);
                let (label, tip) = match drive {
                    Some(drive) if cfg!(windows) => (drive.label.clone(), drive.full_label()),
                    Some(drive) => (drive.label.clone(), drive.path.display().to_string()),
                    None => (PLUGINS.into(), tr("File system plugins").to_owned()),
                };
                let icon = drive_icon(drive, scale, cx);
                div()
                    .id(("drive-bar", id as usize * 1000 + index))
                    .flex_none()
                    .max_w(px(200.0))
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .rounded_sm()
                    .cursor_pointer()
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .when(current == Some(index), |b| {
                        b.bg(style::pressed(&theme))
                            .border_color(theme.muted_foreground.opacity(0.5))
                    })
                    .when(current != Some(index), |b| {
                        b.hover(|b| b.bg(style::hovered(&theme)))
                    })
                    .child(icon)
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(label),
                    )
                    .when(tips, |b| {
                        b.tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                        })
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.open_drive(id, index, window, cx)
                    }))
                    // Upstream `dskToolButtonMouseDown`: in a new tab.
                    .on_mouse_up(
                        MouseButton::Middle,
                        cx.listener(move |this, _, window, cx| {
                            let here = this.sides[id as usize].panel().read(cx).location().clone();
                            this.new_tab(id, here, true, window, cx);
                            this.open_drive(id, index, window, cx);
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Right,
                        cx.listener(move |this, _, window, cx| {
                            if let Some(drive) = this.drives.get(index).cloned() {
                                this.drive_menu(Some(drive), window, cx);
                            }
                        }),
                    )
                    // Files dropped on a drive go to its top folder.
                    .when_some(drive.map(|drive| drive.path.clone()), |b, path| {
                        b.drag_over::<gpui::ExternalPaths>(move |style, _, _, _| style.bg(drop_bg))
                            .on_drop(cx.listener(
                                move |this, paths: &gpui::ExternalPaths, window, cx| {
                                    cx.stop_propagation();
                                    let dropped = crate::drag::read_drop(window, paths);
                                    let modifiers = window.modifiers();
                                    let target = Location::Local(path.clone());
                                    this.on_drop(target, dropped, modifiers, window, cx);
                                },
                            ))
                    })
            })
            .collect();
        div()
            .id(("drive-bar-row", id as usize))
            .flex()
            .flex_row()
            .flex_none()
            .min_w_0()
            .gap_1()
            .px_px()
            .py_px()
            .overflow_x_scroll()
            .children(buttons)
    }

    /// A right click on a drive, or on the drive button (`None`: every
    /// drive): what can be unmounted.
    fn drive_menu(&mut self, one: Option<Drive>, window: &mut Window, cx: &mut Context<Self>) {
        let drives: Vec<Drive> = one
            .map_or_else(|| self.drives.clone(), |drive| vec![drive])
            .into_iter()
            .filter(|drive| drive.removable)
            .collect();
        if drives.is_empty() {
            self.cancel_dialog(window, cx);
            return self.show_message(tr("No drives that can be unmounted").into(), cx);
        }
        let rows = drives
            .iter()
            .map(|drive| {
                let place = drive.path.display().to_string();
                (trf!("Unmount {}", drive.label), place)
            })
            .collect();
        let at = MenuAt::below(window.mouse_position());
        self.open_menu(
            tr("Drives"),
            rows,
            0,
            Some(at),
            move |this, index, _, cx| this.unmount(drives[index].clone(), cx),
            window,
            cx,
        );
    }

    fn unmount(&mut self, drive: Drive, cx: &mut Context<Self>) {
        // A panel that shows the drive keeps it busy.
        let home = Location::Local(home_dir().unwrap_or_else(|| PathBuf::from("/")));
        for panel in self.all_panels() {
            let inside = match panel.read(cx).location() {
                Location::Local(dir) => dir.starts_with(&drive.path),
                Location::Archive { archive, .. } => archive.starts_with(&drive.path),
                _ => false,
            };
            if inside {
                panel.update(cx, |panel, cx| panel.navigate(home.clone(), None, cx));
            }
        }
        let label = drive.label.clone();
        self.show_message(trf!("Unmounting {}…", label), cx);
        let done = crate::location::file_task(move || dc_platform::mounts::unmount(&drive));
        cx.spawn(async move |this, cx| {
            let done = done.await;
            this.update(cx, |this, cx| {
                let message = match done {
                    Ok(()) => trf!("{} can be removed now", label),
                    Err(err) => trf!("{} was not unmounted: {err}", label, err),
                };
                this.show_message(message, cx)
            })
            .ok();
        })
        .detach();
    }

    /// Reads the free space again when the side's place or its files
    /// changed; one read at a time, at most two a second.
    pub(crate) fn update_drive_space(&mut self, id: SideId, cx: &mut Context<Self>) {
        let panel = self.sides[id as usize].panel().read(cx);
        let key = (panel.location().clone(), panel.changes());
        let space = &mut self.sides[id as usize].space;
        if space.busy || space.key.as_ref() == Some(&key) {
            return;
        }
        if space.key.as_ref().map(|(at, _)| at) != Some(&key.0) {
            space.bytes = None;
        }
        let path = match key.0.outermost() {
            Location::Local(path) => Some(path),
            Location::Archive { archive, .. } => archive.parent().map(PathBuf::from),
            Location::Git { version, .. } => Some(version.root),
            // Servers and plugins: no free space (yet).
            Location::Remote { .. } | Location::Plugin { .. } => None,
        };
        let at = key.0.clone();
        space.key = Some(key);
        let Some(path) = path else {
            return;
        };
        space.busy = true;
        let read = crate::location::file_task(move || dc_platform::mounts::disk_space(&path));
        cx.spawn(async move |this, cx| {
            let result = read.await;
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;
            this.update(cx, |this, cx| {
                let side = &mut this.sides[id as usize];
                side.space.busy = false;
                let here = side.space.key.as_ref().map(|(location, _)| location);
                side.space.bytes = (here == Some(&at)).then_some(result).flatten();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// What the drive button of a side shows: the disk, server or plugin.
    fn drive_caption(&self, location: &Location) -> String {
        match location.outermost() {
            Location::Remote { server, .. } => server.host.clone(),
            Location::Plugin { name, .. } if name.is_empty() => PLUGINS.into(),
            Location::Plugin { name, .. } => name,
            local => self
                .drive_index(&local)
                .and_then(|index| self.drives.get(index))
                .map(|drive| drive.label.clone())
                .unwrap_or_default(),
        }
    }

    /// The line above the tabs (upstream `pnlLeftTools` / `pnlRightTools`):
    /// the drive button (Alt+F1/F2 list), the free space, and the `*` `/`
    /// `..` `~` buttons with `<` (left) or `>` (right).
    pub(crate) fn render_drive_line(
        &self,
        id: SideId,
        location: &Location,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme().clone();
        let layout = Config::get(cx).settings.layout;
        let bytes = self.sides[id as usize]
            .space
            .bytes
            .filter(|_| layout.free_space);
        let space: SharedString = bytes
            .map(|(free, total)| free_text(free, total, layout.short_free_space))
            .unwrap_or_default()
            .into();
        let space_tip: Option<SharedString> =
            bytes.map(|(free, total)| free_text(free, total, false).into());
        // Upstream `gDriveInd`: how full the drive is.
        let used = bytes
            .filter(|&(_, total)| layout.free_space_bar && total > 0)
            .map(|(free, total)| 1.0 - free as f32 / total as f32);
        // A tip would cover the menu that opens under its button.
        let tips = self.dialog.is_none();
        let button = |key: &'static str, label: SharedString, tip: &'static str| {
            div()
                .id(SharedString::from(format!(
                    "drive-line-{key}-{}",
                    id as usize
                )))
                .flex_none()
                .px_1p5()
                .min_w(px(22.0))
                .flex()
                .justify_center()
                .cursor_pointer()
                .rounded_sm()
                .hover(|b| b.bg(style::hovered(&theme)))
                .when(tips, |b| {
                    b.tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(tip).build(window, cx)
                    })
                })
                .when(!label.is_empty(), |b| b.child(label))
        };
        let caption = self.drive_caption(location);
        let shown = match location.outermost() {
            Location::Remote { .. } => None,
            place => self.drive_index(&place),
        };
        let icon = match shown {
            Some(index) => drive_icon(self.drives.get(index), scale, cx),
            None => named_icon("drive-network", scale, cx),
        };
        let drive = button(
            "drive",
            SharedString::default(),
            tr("Choose a drive (Alt+F1 / Alt+F2)"),
        )
        .relative()
        .max_w(px(200.0))
        .items_center()
        .gap_1()
        .child(icon)
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(caption),
        )
        .child(bounds_probe(&self.drive_button_bounds[id as usize]))
        .on_click(
            cx.listener(move |this, _: &ClickEvent, window, cx| this.drive_list(id, window, cx)),
        )
        // Upstream's drive menu has unmount and eject.
        .on_mouse_up(
            MouseButton::Right,
            cx.listener(move |this, _, window, cx| this.drive_menu(None, window, cx)),
        );
        let nav = move |this: &mut Self,
                        f: fn(&mut FilePanel, &mut Context<FilePanel>),
                        window: &mut Window,
                        cx: &mut Context<Self>| {
            let panel = this.sides[id as usize].panel().clone();
            panel.update(cx, f);
            this.activate_side(id, window, cx);
        };
        let (equal, equal_tip) = match id {
            SideId::Left => ("<", tr("Left panel shows the right one's folder")),
            SideId::Right => (">", tr("Right panel shows the left one's folder")),
        };
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_px()
            .px_px()
            .when(layout.drive_button, |line| line.child(drive))
            .when_some(used, |line, used| {
                line.child(
                    div()
                        .flex_none()
                        .w(px(60.0))
                        .h(px(8.0))
                        .mx_1()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.background)
                        .child(div().h_full().w(gpui::relative(used.clamp(0.0, 1.0))).bg(
                            if used > 0.9 {
                                theme.danger
                            } else {
                                theme.primary
                            },
                        )),
                )
            })
            .child(
                div()
                    .id(("drive-space", id as usize))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .justify_center()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(theme.muted_foreground)
                    .child(space)
                    .when_some(space_tip, |label, tip| {
                        label.tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                        })
                    })
                    // Upstream `lblDriveInfoDblClick`: the directory hotlist.
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() == 2 {
                            this.activate_side(id, window, cx);
                            this.hotlist_menu(None, window, cx);
                        }
                    })),
            )
            .child(
                button("hotlist", "*".into(), tr("Directory hotlist"))
                    .relative()
                    .child(bounds_probe(&self.hotlist_button_bounds[id as usize]))
                    // Upstream `btnLeftDirectoryHotlistClick`: under the
                    // button; Ctrl+D opens it over the file list.
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.activate_side(id, window, cx);
                        let at = under(&this.hotlist_button_bounds[id as usize]);
                        this.hotlist_menu(Some(at), window, cx);
                    })),
            )
            .child(
                button("root", "/".into(), tr("Root folder")).on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| {
                        nav(this, FilePanel::go_root, window, cx)
                    },
                )),
            )
            .child(
                button("up", "..".into(), tr("Parent folder")).on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| {
                        nav(this, FilePanel::go_parent, window, cx)
                    },
                )),
            )
            .child(
                button("home", "~".into(), tr("Home folder")).on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| {
                        if let Some(home) = home_dir() {
                            let panel = this.sides[id as usize].panel().clone();
                            panel.update(cx, |panel, cx| {
                                panel.navigate(Location::Local(home), None, cx)
                            });
                        }
                        this.activate_side(id, window, cx);
                    },
                )),
            )
            .child(
                button("equal", equal.into(), equal_tip).on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| {
                        // Upstream `cm_LeftEqualRight` / `cm_RightEqualLeft`.
                        let other = this.sides[id.other() as usize]
                            .panel()
                            .read(cx)
                            .location()
                            .clone();
                        let panel = this.sides[id as usize].panel().clone();
                        panel.update(cx, |panel, cx| panel.navigate(other, None, cx));
                        this.activate_side(id, window, cx);
                    },
                )),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_of_drives() {
        let drive = |label: &str| Drive {
            label: label.into(),
            path: PathBuf::from("/x"),
            fs_type: String::new(),
            source: String::new(),
            removable: false,
        };
        let drives = [drive("Macintosh HD"), drive("Untitled")];
        assert_eq!(drive_of_letter(&drives, "u"), Some(1));
        assert_eq!(drive_of_letter(&drives, "/"), Some(2));
        assert_eq!(drive_of_letter(&drives, "x"), None);
        assert_eq!(drive_of_letter(&drives, ""), None);
        assert_eq!(drive_of_letter(&[drive("/")], "/"), Some(0));
    }
}
