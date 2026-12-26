// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A WDX plugin for tests with only the Unicode function for values, as
//! upstream's textline plugin has it. Fields have no sort order and flags.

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
pub unsafe extern "system" fn ContentGetValueW(
    path: *mut u16,
    field: i32,
    unit: i32,
    value: *mut c_void,
    max: i32,
    flags: i32,
) -> i32 {
    assert_eq!(flags, 0);
    // SAFETY: by the caller.
    unsafe { core::value(&core::wide_name(path), field, unit, value, max, true) }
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
pub unsafe extern "system" fn ContentStopGetValueW(path: *mut u16) {
    // SAFETY: by the caller.
    core::stop(&unsafe { core::wide_name(path) });
}
