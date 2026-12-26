// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Window frames. Every window asks for the system's title bar and frame
//! (Windows, macOS, X11 window managers, KDE and other Wayland compositors
//! with `xdg-decoration`). GNOME on Wayland refuses, so there GPUI falls
//! back to client decorations and we draw gpui-component's `TitleBar`
//! ourselves (ADR-000050).

use std::sync::{Arc, LazyLock};

use gpui::{Decorations, Pixels, Size, Window, WindowBounds, WindowOptions};

/// The name of our desktop file: a Flatpak's is its application id.
fn app_id() -> String {
    std::env::var("FLATPAK_ID")
        .ok()
        .filter(|id| !id.is_empty() && dc_core::host::in_flatpak())
        .unwrap_or_else(|| "dblcmdr".into())
}

/// Options for one of our windows: system decorations, our app id.
pub fn window_options(bounds: gpui::Bounds<Pixels>, min_size: Size<Pixels>) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        app_id: Some(app_id()),
        icon: window_icon(),
        window_decorations: Some(gpui::WindowDecorations::Server),
        window_min_size: Some(min_size),
        ..Default::default()
    }
}

/// Our icon, for X11 windows. Elsewhere it comes from the `.app` (macOS) or
/// the desktop file named like the app id (Wayland).
fn window_icon() -> Option<Arc<image::RgbaImage>> {
    static ICON: LazyLock<Option<Arc<image::RgbaImage>>> = LazyLock::new(|| {
        let png = include_bytes!("../../../assets/icon/dblcmdr-128.png");
        match image::load_from_memory(png) {
            Ok(icon) => Some(Arc::new(icon.into_rgba8())),
            Err(err) => {
                tracing::warn!("window icon: {err}");
                None
            }
        }
    });
    if cfg!(target_os = "linux") {
        ICON.clone()
    } else {
        None
    }
}

/// Whether the window has no system title bar, so we draw our own. The
/// answer can change after the window opens (the Wayland compositor says
/// which mode it grants); GPUI redraws the window when it does.
pub fn own_title_bar(window: &Window) -> bool {
    matches!(window.window_decorations(), Decorations::Client { .. })
}

/// What our own frame takes from a new window's size: gpui-component's
/// title bar, and its shadow and border on each side, which are inside
/// the window's bounds (its `SHADOW_SIZE` and `BORDER_SIZE` are private).
pub fn own_frame_size() -> Size<Pixels> {
    const SIDE: f32 = 20.0 + 1.0;
    gpui::size(
        gpui::px(2.0 * SIDE),
        gpui_component::TITLE_BAR_HEIGHT + gpui::px(2.0 * SIDE),
    )
}

/// Whether the main menu is drawn in the window: not on macOS, where it
/// goes to the menu bar at the top of the screen.
pub const MENU_IN_WINDOW: bool = cfg!(not(target_os = "macos"));
