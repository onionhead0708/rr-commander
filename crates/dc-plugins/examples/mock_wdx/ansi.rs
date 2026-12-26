// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A WDX plugin for tests with only the ANSI functions, and all of them.

use std::ffi::{c_char, c_void};

mod core;

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ContentSetDefaultParams(params: *mut c_void) {
    // SAFETY: by the caller.
    unsafe { core::set_default_params(params) };
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ContentGetSupportedField(
    index: i32,
    name: *mut c_char,
    units: *mut c_char,
    max: i32,
) -> i32 {
    // SAFETY: by the caller.
    unsafe { core::supported_field(index, name, units, max) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ContentGetValue(
    path: *mut c_char,
    field: i32,
    unit: i32,
    value: *mut c_void,
    max: i32,
    flags: i32,
) -> i32 {
    assert_eq!(flags, 0);
    // SAFETY: by the caller.
    unsafe { core::value(&core::ansi_name(path), field, unit, value, max, false) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ContentGetDetectString(text: *mut c_char, max: i32) {
    // SAFETY: by the caller.
    unsafe { core::detect_string(text, max) };
}

#[unsafe(no_mangle)]
pub extern "system" fn ContentPluginUnloading() {
    core::note("unloading");
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ContentStopGetValue(path: *mut c_char) {
    // SAFETY: by the caller.
    core::stop(&unsafe { core::ansi_name(path) });
}

#[unsafe(no_mangle)]
pub extern "system" fn ContentGetDefaultSortOrder(field: i32) -> i32 {
    if field == 1 { -1 } else { 1 }
}

#[unsafe(no_mangle)]
pub extern "system" fn ContentGetSupportedFieldFlags(field: i32) -> i32 {
    core::note(&format!("flags {field}"));
    if field == 1 { 2 } else { -field }
}
