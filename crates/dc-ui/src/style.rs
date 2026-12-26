// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Light or dark: as the desktop, or as set in Options ▸ Colors ▸ File
//! panels (ADR-000131; upstream `gAppMode`,
//! `doublecmd/src/frames/foptionscolors.pas`).

use dc_config::Style;
use gpui::{App, Hsla, Window, rgb};
use gpui_component::{Theme, ThemeMode};

use crate::config::Config;

/// Behind everything around the files: the toolbar, the drives, the tabs, the
/// status lines, the command line and the function keys (ADR-000134;
/// upstream's `clBtnFace`). Only what holds files or text to type is lighter.
pub(crate) fn bar(theme: &Theme) -> Hsla {
    rgb(if theme.is_dark() { 0x262626 } else { 0xf0f0f0 }).into()
}

/// The line around a list of files.
pub(crate) fn frame(theme: &Theme) -> Hsla {
    rgb(if theme.is_dark() { 0x454545 } else { 0xc4c4c4 }).into()
}

/// Behind a button on a bar, under the mouse.
pub(crate) fn hovered(theme: &Theme) -> Hsla {
    theme.foreground.opacity(0.08)
}

/// Behind one that is pressed, or chosen.
pub(crate) fn pressed(theme: &Theme) -> Hsla {
    theme.foreground.opacity(0.16)
}

/// Behind a path, unless Options ▸ Colors say otherwise.
pub(crate) fn path(active: bool, theme: &Theme) -> Hsla {
    match (active, theme.is_dark()) {
        (true, false) => rgb(0xb3d7ff).into(),
        (true, true) => rgb(0x1d4472).into(),
        (false, _) => theme.colors.list,
    }
}

/// What the system draws: title bars, the menu bar, Quick Look.
fn dress(cx: &App) {
    dc_platform::appearance::set_dark(match Config::get(cx).settings.panel_colors.style {
        Style::System => None,
        Style::Light => Some(false),
        Style::Dark => Some(true),
    });
}

/// The same for windows opened later: Windows wants to know for each.
pub(crate) fn dress_new_windows(cx: &mut App) {
    cx.observe_new::<gpui_component::Root>(|_, window, cx| {
        if window.is_some() {
            dress(cx);
        }
    })
    .detach();
}

/// Takes the style of the settings, for every window.
pub(crate) fn apply(window: &mut Window, cx: &mut App) {
    let style = Config::get(cx).settings.panel_colors.style;
    dress(cx);
    match style {
        Style::System => Theme::sync_system_appearance(Some(window), cx),
        Style::Light => Theme::change(ThemeMode::Light, Some(window), cx),
        Style::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
    }
    cx.refresh_windows();
}

/// Follows the desktop when it changes between light and dark.
pub(crate) fn follow_system(window: &mut Window, _: &mut App) {
    window
        .observe_window_appearance(|window, cx| {
            if Config::get(cx).settings.panel_colors.style == Style::System {
                Theme::sync_system_appearance(Some(window), cx);
                cx.refresh_windows();
            } else {
                // GPUI follows the system by itself, right after this.
                cx.spawn(async move |cx| cx.update(|cx| dress(cx))).detach();
            }
        })
        .detach();
}
