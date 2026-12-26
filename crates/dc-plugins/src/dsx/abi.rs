// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The binary interface of search plugins (`doublecmd/sdk/dsxplugin.pas`),
//! which only Double Commander has. Strings are UTF-8, also on Windows.

use std::ffi::{c_char, c_void};

/// Room for a path, mask or text in a [`SearchRecord`], with its end.
pub const TEXT_LEN: usize = 1024;
/// Room for the attributes.
pub const ATTRIBUTES_LEN: usize = 128;
/// `faAnyFile` of Free Pascal, all that upstream passes as attributes.
pub const ANY_FILE: u32 = 0x1ff;

/// `TDsxSearchRecord`. The flags are Pascal's `Boolean`, one byte.
#[repr(C)]
#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub struct SearchRecord {
    pub start_path: [u8; TEXT_LEN],
    pub file_mask: [u8; TEXT_LEN],
    pub attributes: u32,
    pub attrib_str: [u8; ATTRIBUTES_LEN],
    pub case_sensitive: u8,
    pub is_date_from: u8,
    pub is_date_to: u8,
    pub is_time_from: u8,
    pub is_time_to: u8,
    /// Days since 1899-12-30, in local time (`TDateTime`).
    pub date_time_from: f64,
    pub date_time_to: f64,
    pub is_file_size_from: u8,
    pub is_file_size_to: u8,
    pub file_size_from: i64,
    pub file_size_to: i64,
    pub is_find_text: u8,
    pub find_text: [u8; TEXT_LEN],
    pub is_replace_text: u8,
    pub replace_text: [u8; TEXT_LEN],
    pub not_containing_text: u8,
}

/// `TSAddFileProc`: the plugin's number and a file; an empty one ends the
/// search.
pub type AddFileProc = unsafe extern "system" fn(i32, *const c_char);
/// `TSUpdateStatusProc`: the plugin's number, where it is and how many files
/// it has seen.
pub type UpdateStatusProc = unsafe extern "system" fn(i32, *const c_char, i32);
/// `Init`; gives the number for the other calls. The first argument is a
/// [`crate::wfx::abi::DefaultParams`].
pub type Init = unsafe extern "system" fn(*mut c_void, AddFileProc, UpdateStatusProc) -> i32;
/// `StartSearch`; may return before the search is over.
pub type StartSearch = unsafe extern "system" fn(i32, *mut SearchRecord);
/// `StopSearch` and `Finalize`.
pub type PluginCall = unsafe extern "system" fn(i32);

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;

    /// The size is the one that the `dsxlocate.dsx` of Double Commander
    /// copies.
    #[test]
    fn layout() {
        assert_eq!(offset_of!(SearchRecord, date_time_from), 2192);
        assert_eq!(offset_of!(SearchRecord, file_size_from), 2216);
        assert_eq!(offset_of!(SearchRecord, not_containing_text), 4282);
        assert_eq!(size_of::<SearchRecord>(), 4288);
    }
}
