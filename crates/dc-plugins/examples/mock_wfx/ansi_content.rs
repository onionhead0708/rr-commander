// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The ANSI mock file system plugin with content fields, columns and icons.

use std::ffi::{c_char, c_void};

use dc_plugins::wfx::abi::WfxIcon;

#[path = "ansi.rs"]
mod ansi;
use ansi::{core::content, text, z};

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsContentSetDefaultParams(params: *mut c_void) {
    // SAFETY: what the app passes.
    unsafe { content::set_default_params(params) };
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsContentGetSupportedField(
    index: i32,
    name: *mut c_char,
    units: *mut c_char,
    max: i32,
) -> i32 {
    // SAFETY: what the app passes.
    unsafe { content::supported_field(index, name, units, max) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsContentGetDetectString(text: *mut c_char, max: i32) {
    // SAFETY: what the app passes.
    unsafe { content::detect_string(text, max) };
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsContentGetValue(
    path: *mut c_char,
    field: i32,
    unit: i32,
    value: *mut c_void,
    max: i32,
    flags: i32,
) -> i32 {
    assert_eq!(flags, 0);
    // SAFETY: what the app passes.
    unsafe { content::value(&text(path), field, unit, value, max, false) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsContentStopGetValue(path: *mut c_char) {
    // SAFETY: what the app passes.
    content::stop(&unsafe { text(path) });
}

#[unsafe(no_mangle)]
pub extern "system" fn FsContentPluginUnloading() {
    content::note("unloading");
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsContentGetDefaultView(
    contents: *mut c_char,
    headers: *mut c_char,
    widths: *mut c_char,
    options: *mut c_char,
    max: i32,
) -> i32 {
    let Some(view) = content::default_view(max) else {
        return 0;
    };
    for (part, to) in view.iter().zip([contents, headers, widths, options]) {
        // SAFETY: cleared, and not longer than the size given.
        unsafe { std::ptr::copy_nonoverlapping(part.as_ptr().cast(), to, part.len()) };
    }
    1
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsExtractCustomIcon(
    name: *mut c_char,
    flags: i32,
    icon: *mut WfxIcon,
) -> i32 {
    // SAFETY: what the app passes; the name's array takes any path.
    unsafe {
        let (code, new) = content::icon(&text(name), flags, &mut *icon);
        if let Some(new) = new {
            let new = z(&new);
            std::ptr::copy_nonoverlapping(new.as_ptr(), name, new.len());
        }
        code
    }
}
