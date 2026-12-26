// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The main window's size and place over a restart (upstream
//! `TfrmMain.LoadWindowState` / `SaveWindowState`, `doublecmd/src/fmain.pas`).

use dc_config::WindowPlace;
use gpui::{App, Bounds, Pixels, Size, Window, WindowBounds, WindowOptions, point, px, size};

const DEFAULT_SIZE: Size<Pixels> = size(px(1200.0), px(760.0));
const MIN_SIZE: Size<Pixels> = size(px(640.0), px(400.0));
/// How much of the window's top edge has to be on the screen, to grab it.
const GRAB: Pixels = px(100.0);

/// Whether a window goes back to its position. Wayland does not tell or take
/// one, and on X11 the window manager's frame would shift it a bit each time.
const KEEP_POSITION: bool = cfg!(not(target_os = "linux"));

/// Where `window` is now. `last` is what was known before: a window that
/// fills the screen keeps the size it goes back to.
pub fn now(last: Option<WindowPlace>, window: &Window, cx: &App) -> WindowPlace {
    let windowed = |bounds: Bounds<Pixels>| {
        // The bounds have the title bar of macOS in them, the size a window
        // is opened with does not.
        let content = window.viewport_size();
        let display = window.display(cx).and_then(|display| display.uuid().ok());
        let whole = |pixels: Pixels| f32::from(pixels).round() as i32;
        WindowPlace {
            width: whole(content.width).max(0) as u32,
            height: whole(content.height).max(0) as u32,
            position: KEEP_POSITION.then(|| (whole(bounds.origin.x), whole(bounds.origin.y))),
            display: match display {
                Some(id) if KEEP_POSITION => id.to_string(),
                _ => String::new(),
            },
            maximized: false,
            full_screen: false,
        }
    };
    match window.window_bounds() {
        WindowBounds::Windowed(bounds) => windowed(bounds),
        WindowBounds::Maximized(_) => WindowPlace {
            maximized: true,
            full_screen: false,
            ..last.unwrap_or_default()
        },
        WindowBounds::Fullscreen(_) => WindowPlace {
            full_screen: true,
            ..last.unwrap_or_default()
        },
    }
}

/// Options for the main window, at `place` as far as that is possible.
pub fn window_options(place: Option<&WindowPlace>, cx: &App) -> WindowOptions {
    let display = place
        .filter(|place| !place.display.is_empty())
        .and_then(|place| {
            cx.displays().into_iter().find(|display| {
                display
                    .uuid()
                    .is_ok_and(|id| id.to_string() == place.display)
            })
        });
    let screen = display.as_ref().map(|display| display.visible_bounds());
    let (size, origin) = fit(place, screen);
    let bounds = match origin {
        Some(origin) => Bounds::new(origin, size),
        None => Bounds::centered(None, size, cx),
    };
    let mut options = crate::chrome::window_options(bounds, MIN_SIZE);
    if origin.is_some() {
        options.display_id = display.map(|display| display.id());
    }
    if let Some(place) = place {
        if place.full_screen {
            options.window_bounds = Some(WindowBounds::Fullscreen(bounds));
        } else if place.maximized {
            options.window_bounds = Some(WindowBounds::Maximized(bounds));
        }
    }
    options
}

/// The size for `place` and, when its screen is still there, the position.
fn fit(
    place: Option<&WindowPlace>,
    screen: Option<Bounds<Pixels>>,
) -> (Size<Pixels>, Option<gpui::Point<Pixels>>) {
    // No size: it was maximised from its first moment on.
    let Some(place) = place.filter(|place| place.width > 0 && place.height > 0) else {
        return (DEFAULT_SIZE, None);
    };
    let mut wanted = size(px(place.width as f32), px(place.height as f32)).max(&MIN_SIZE);
    let Some(screen) = screen else {
        return (wanted, None);
    };
    wanted = wanted.min(&screen.size);
    let origin = place.position.map(|(x, y)| {
        let (left, top) = (screen.origin.x, screen.origin.y);
        point(
            px(x as f32).clamp(left - wanted.width + GRAB, left + screen.size.width - GRAB),
            px(y as f32).clamp(top, top + screen.size.height - GRAB),
        )
    });
    (wanted, origin)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(width: u32, height: u32, position: Option<(i32, i32)>) -> WindowPlace {
        WindowPlace {
            width,
            height,
            position,
            ..WindowPlace::default()
        }
    }

    #[test]
    fn the_window_stays_reachable() {
        let screen = Some(Bounds::new(
            point(px(0.), px(25.)),
            size(px(1500.), px(900.)),
        ));
        let fit = |place: &WindowPlace, screen| fit(Some(place), screen);

        let usual = place(1300, 800, Some((-20, 40)));
        let wanted = size(px(1300.), px(800.));
        assert_eq!(
            fit(&usual, screen),
            (wanted, Some(point(px(-20.), px(40.))))
        );
        // Its screen is gone.
        assert_eq!(fit(&usual, None), (wanted, None));
        // From a bigger screen.
        assert_eq!(
            fit(&place(3000, 2000, Some((2900, 1900))), screen),
            (size(px(1500.), px(900.)), Some(point(px(1400.), px(825.))))
        );
        // Under the menu bar, too far left, too small.
        assert_eq!(
            fit(&place(10, 10, Some((-5000, -5000))), screen),
            (MIN_SIZE, Some(point(px(-540.), px(25.))))
        );
        assert_eq!(fit(&place(0, 0, None), screen), (DEFAULT_SIZE, None));
    }
}
