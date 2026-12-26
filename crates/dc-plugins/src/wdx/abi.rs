// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The binary interface of WDX plugins (`doublecmd/sdk/wdxplugin.{h,pas}`,
//! `doublecmd/src/uwdxprototypes.pas`).
//!
//! Functions are `extern "system"`, as in [`crate::abi`]. File names are
//! `char*` there, so a plugin may write to them.

use std::ffi::{c_char, c_void};

/// The default parameters have the layout of those of WFX plugins, with the
/// same two values of `MAX_PATH`.
pub use crate::wfx::abi::{DefaultParams, FileTime, MAX_PATH_C, MAX_PATH_PASCAL};

/// The end of the list of fields.
pub const FT_NOMOREFIELDS: i32 = 0;
/// `i32`
pub const FT_NUMERIC_32: i32 = 1;
/// `i64`
pub const FT_NUMERIC_64: i32 = 2;
/// `f64`, and behind it a string to show instead, or an empty one.
pub const FT_NUMERIC_FLOATING: i32 = 3;
/// [`DateFormat`]
pub const FT_DATE: i32 = 4;
/// [`TimeFormat`]
pub const FT_TIME: i32 = 5;
/// `i32`; 0 is false.
pub const FT_BOOLEAN: i32 = 6;
/// An ANSI string, one of the field's choices.
pub const FT_MULTIPLECHOICE: i32 = 7;
/// An ANSI string.
pub const FT_STRING: i32 = 8;
/// A part of a text, as an ANSI string.
pub const FT_FULLTEXT: i32 = 9;
/// [`FileTime`] (UTC)
pub const FT_DATETIME: i32 = 10;
/// A UTF-16 string.
pub const FT_STRINGW: i32 = 11;
/// A part of a text, as a UTF-16 string.
pub const FT_FULLTEXTW: i32 = 12;

/// `ContentGetValue`: there is no such field.
pub const FT_NOSUCHFIELD: i32 = -1;
/// The file cannot be read.
pub const FT_FILEERROR: i32 = -2;
/// The file does not have the field.
pub const FT_FIELDEMPTY: i32 = -3;
/// Only when the user asks for it.
pub const FT_ONDEMAND: i32 = -4;
/// Not supported.
pub const FT_NOTSUPPORTED: i32 = -5;
/// It takes long: ask again in the background.
pub const FT_DELAYED: i32 = 0;

/// `UnitIndex` that lets the plugin close the file of a full text.
pub const CLOSE_FULLTEXT: i32 = -1;

/// `tdateformat`
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct DateFormat {
    pub year: u16,
    pub month: u16,
    pub day: u16,
}

/// `ttimeformat`
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct TimeFormat {
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
}

/// `ContentSetDefaultParams`
pub type ContentSetDefaultParams = unsafe extern "system" fn(*mut c_void);
/// `ContentGetSupportedField`: index, name, units, size of each of the two.
pub type ContentGetSupportedField =
    unsafe extern "system" fn(i32, *mut c_char, *mut c_char, i32) -> i32;
/// `ContentGetDetectString`. Some return nothing, so the result is not used.
pub type ContentGetDetectString = unsafe extern "system" fn(*mut c_char, i32);
/// `ContentGetValue`: file, field, unit, value, its size in bytes, flags.
pub type ContentGetValue =
    unsafe extern "system" fn(*mut c_char, i32, i32, *mut c_void, i32, i32) -> i32;
/// `ContentGetValueW`
pub type ContentGetValueW =
    unsafe extern "system" fn(*mut u16, i32, i32, *mut c_void, i32, i32) -> i32;
/// `ContentStopGetValue`
pub type ContentStopGetValue = unsafe extern "system" fn(*mut c_char);
/// `ContentStopGetValueW`
pub type ContentStopGetValueW = unsafe extern "system" fn(*mut u16);
/// `ContentGetDefaultSortOrder` and `ContentGetSupportedFieldFlags`.
pub type ContentFieldNumber = unsafe extern "system" fn(i32) -> i32;
/// `ContentPluginUnloading`
pub type ContentPluginUnloading = unsafe extern "system" fn();

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;

    #[test]
    fn layouts() {
        assert_eq!(size_of::<DateFormat>(), 6);
        assert_eq!(offset_of!(DateFormat, month), 2);
        assert_eq!(offset_of!(DateFormat, day), 4);
        assert_eq!(size_of::<TimeFormat>(), 6);
        assert_eq!(offset_of!(TimeFormat, second), 4);
        assert_eq!(size_of::<DefaultParams<MAX_PATH_PASCAL>>(), 4108);
    }
}
