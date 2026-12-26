// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Light or dark for what the system draws in our windows (upstream
//! `TDarwinApplicationUtil.setTheme`,
//! `doublecmd/src/platform/unix/darwin/udarwinapplication.pas`).

/// `None`: as the system is set. Main thread only; does nothing where the
/// title bar is ours.
#[cfg(target_os = "macos")]
pub fn set_dark(dark: Option<bool>) {
    use objc2_app_kit::{
        NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication,
    };
    let Some(main) = objc2::MainThreadMarker::new() else {
        return;
    };
    let appearance = dark.and_then(|dark| {
        // SAFETY: constants of AppKit, valid as long as the program runs.
        let name = unsafe {
            match dark {
                true => NSAppearanceNameDarkAqua,
                false => NSAppearanceNameAqua,
            }
        };
        NSAppearance::appearanceNamed(name)
    });
    NSApplication::sharedApplication(main).setAppearance(appearance.as_deref());
}

/// `None`: as Windows is set. For every window of this thread; those opened
/// later, and all when Windows changes between light and dark, need it again.
#[cfg(target_os = "windows")]
pub fn set_dark(dark: Option<bool>) {
    use windows::{
        Win32::{
            Foundation::{HWND, LPARAM},
            Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
            System::Threading::GetCurrentThreadId,
            UI::WindowsAndMessaging::EnumThreadWindows,
        },
        core::BOOL,
    };
    unsafe extern "system" fn set(window: HWND, dark: LPARAM) -> BOOL {
        let dark = BOOL::from(dark.0 != 0);
        // SAFETY: a valid window, and a value of the size given.
        let _ = unsafe {
            DwmSetWindowAttribute(
                window,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const dark).cast(),
                size_of::<BOOL>() as u32,
            )
        };
        BOOL::from(true)
    }
    let dark = dark.unwrap_or_else(crate::shell_windows::apps_are_dark);
    // SAFETY: `set` is called for each window before this returns.
    let _ = unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(set), LPARAM(dark.into())) };
}

/// Nothing to do here.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn set_dark(_dark: Option<bool>) {}
