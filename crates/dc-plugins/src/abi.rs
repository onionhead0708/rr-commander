// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The binary interface of WCX plugins and of the extension API
//! (`doublecmd/sdk/wcxplugin.{h,pas}`, `doublecmd/sdk/extension.{h,pas}`,
//! `doublecmd/src/uwcxprototypes.pas`).
//!
//! The C header and the Pascal unit disagree on the header structures: the
//! Pascal ones are `packed`. [`HeaderData`], [`HeaderDataEx`] and
//! [`HeaderDataExW`] have the C layout, [`packed`] the Pascal one; a plugin
//! may use either. All fields up to `file_attr` are at the same place.
//!
//! Functions are `extern "system"`: `stdcall` on Windows, and the same as
//! `extern "C"` everywhere else, as `DCPCALL` in the SDK.

use std::ffi::{c_char, c_void};

/// Success.
pub const E_SUCCESS: i32 = 0;
/// No more files in the archive.
pub const E_END_ARCHIVE: i32 = 10;
/// Not enough memory.
pub const E_NO_MEMORY: i32 = 11;
/// Data is bad.
pub const E_BAD_DATA: i32 = 12;
/// CRC error in archive data.
pub const E_BAD_ARCHIVE: i32 = 13;
/// Archive format unknown.
pub const E_UNKNOWN_FORMAT: i32 = 14;
/// Cannot open an existing file.
pub const E_EOPEN: i32 = 15;
/// Cannot create a file.
pub const E_ECREATE: i32 = 16;
/// Error closing a file.
pub const E_ECLOSE: i32 = 17;
/// Error reading from a file.
pub const E_EREAD: i32 = 18;
/// Error writing to a file.
pub const E_EWRITE: i32 = 19;
/// Buffer too small.
pub const E_SMALL_BUF: i32 = 20;
/// Aborted by the user.
pub const E_EABORTED: i32 = 21;
/// No files found.
pub const E_NO_FILES: i32 = 22;
/// Too many files to pack.
pub const E_TOO_MANY_FILES: i32 = 23;
/// Function not supported.
pub const E_NOT_SUPPORTED: i32 = 24;
/// The plugin told the user about the error itself.
pub const E_HANDLED: i32 = -32769;
/// Unknown error.
pub const E_UNKNOWN: i32 = 32768;

/// Open to list the contents.
pub const PK_OM_LIST: i32 = 0;
/// Open to extract or test.
pub const PK_OM_EXTRACT: i32 = 1;

/// `ProcessFile`: go to the next file.
pub const PK_SKIP: i32 = 0;
/// `ProcessFile`: test the file.
pub const PK_TEST: i32 = 1;
/// `ProcessFile`: write the file to disk.
pub const PK_EXTRACT: i32 = 2;

/// `ChangeVolProc`: ask where the next volume is.
pub const PK_VOL_ASK: i32 = 0;
/// `ChangeVolProc`: the next volume will be unpacked.
pub const PK_VOL_NOTIFY: i32 = 1;

/// `PackFiles`: store the paths given in the list, not only the names.
pub const PK_PACK_SAVE_PATHS: i32 = 2;
/// `PackFiles`: ask the user for a password and encrypt.
pub const PK_PACK_ENCRYPT: i32 = 4;

/// Length of the paths in the ANSI structures.
pub const MAX_PATH: usize = 260;
/// Length of the directories in [`ExtensionStartupInfo`].
pub const EXT_MAX_PATH: usize = 16384;
/// The version of the extension API upstream offers (`uextension.pas`).
pub const VERSION_API: usize = 5;

/// `MessageBox` button sets (the low four bits of the flags).
pub const MB_OK: i32 = 0;
/// OK and Cancel.
pub const MB_OKCANCEL: i32 = 1;
/// Abort, Retry and Ignore.
pub const MB_ABORTRETRYIGNORE: i32 = 2;
/// Yes, No and Cancel.
pub const MB_YESNOCANCEL: i32 = 3;
/// Yes and No.
pub const MB_YESNO: i32 = 4;
/// Retry and Cancel.
pub const MB_RETRYCANCEL: i32 = 5;

/// `MessageBox` results.
pub const ID_OK: i32 = 1;
/// Cancel.
pub const ID_CANCEL: i32 = 2;
/// Abort.
pub const ID_ABORT: i32 = 3;
/// Retry.
pub const ID_RETRY: i32 = 4;
/// Ignore.
pub const ID_IGNORE: i32 = 5;
/// Yes.
pub const ID_YES: i32 = 6;
/// No.
pub const ID_NO: i32 = 7;

/// An open archive; 0 is none (`TArcHandle`).
pub type ArcHandle = usize;
/// Sets the callbacks for `PackFiles` and `DeleteFiles`, which have no open
/// archive (`wcxInvalidHandle`).
pub const INVALID_HANDLE: ArcHandle = ArcHandle::MAX;

/// `tHeaderData` (C layout).
#[repr(C)]
#[allow(missing_docs)]
pub struct HeaderData {
    pub arc_name: [u8; 260],
    pub file_name: [u8; 260],
    pub flags: i32,
    pub pack_size: i32,
    pub unp_size: i32,
    pub host_os: i32,
    pub file_crc: i32,
    pub file_time: i32,
    pub unp_ver: i32,
    pub method: i32,
    pub file_attr: i32,
    pub cmt_buf: *mut c_char,
    pub cmt_buf_size: i32,
    pub cmt_size: i32,
    pub cmt_state: i32,
}

/// `tHeaderDataEx` (C layout).
#[repr(C)]
#[allow(missing_docs)]
pub struct HeaderDataEx {
    pub arc_name: [u8; 1024],
    pub file_name: [u8; 1024],
    pub flags: i32,
    pub pack_size: u32,
    pub pack_size_high: u32,
    pub unp_size: u32,
    pub unp_size_high: u32,
    pub host_os: i32,
    pub file_crc: i32,
    pub file_time: i32,
    pub unp_ver: i32,
    pub method: i32,
    pub file_attr: i32,
    pub cmt_buf: *mut c_char,
    pub cmt_buf_size: i32,
    pub cmt_size: i32,
    pub cmt_state: i32,
    pub reserved: [u8; 1024],
}

/// `tHeaderDataExW` (C layout).
#[repr(C)]
#[allow(missing_docs)]
pub struct HeaderDataExW {
    pub arc_name: [u16; 1024],
    pub file_name: [u16; 1024],
    pub flags: i32,
    pub pack_size: u32,
    pub pack_size_high: u32,
    pub unp_size: u32,
    pub unp_size_high: u32,
    pub host_os: i32,
    pub file_crc: i32,
    pub file_time: i32,
    pub unp_ver: i32,
    pub method: i32,
    pub file_attr: i32,
    pub cmt_buf: *mut c_char,
    pub cmt_buf_size: i32,
    pub cmt_size: i32,
    pub cmt_state: i32,
    pub reserved: [u8; 1024],
    pub mfile_time: u64,
}

/// The Pascal layouts (`packed record`).
pub mod packed {
    use std::ffi::c_char;

    /// `THeaderData`.
    #[repr(C, packed)]
    #[allow(missing_docs)]
    pub struct HeaderData {
        pub arc_name: [u8; 260],
        pub file_name: [u8; 260],
        pub flags: i32,
        pub pack_size: i32,
        pub unp_size: i32,
        pub host_os: i32,
        pub file_crc: i32,
        pub file_time: i32,
        pub unp_ver: i32,
        pub method: i32,
        pub file_attr: i32,
        pub cmt_buf: *mut c_char,
        pub cmt_buf_size: i32,
        pub cmt_size: i32,
        pub cmt_state: i32,
    }

    /// `THeaderDataExW`.
    #[repr(C, packed)]
    #[allow(missing_docs)]
    pub struct HeaderDataExW {
        pub arc_name: [u16; 1024],
        pub file_name: [u16; 1024],
        pub flags: i32,
        pub pack_size: u32,
        pub pack_size_high: u32,
        pub unp_size: u32,
        pub unp_size_high: u32,
        pub host_os: i32,
        pub file_crc: i32,
        pub file_time: i32,
        pub unp_ver: i32,
        pub method: i32,
        pub file_attr: i32,
        pub cmt_buf: *mut c_char,
        pub cmt_buf_size: i32,
        pub cmt_size: i32,
        pub cmt_state: i32,
        pub reserved: [u8; 1024],
        pub mfile_time: u64,
    }
}

/// `tOpenArchiveData` and `tOpenArchiveDataW`, with `C` the character type.
/// Only the size differs between the C and the Pascal layout (40 and 36
/// bytes): the trailing padding.
#[repr(C)]
#[allow(missing_docs)]
pub struct OpenArchiveData<C> {
    pub arc_name: *const C,
    pub open_mode: i32,
    pub open_result: i32,
    pub cmt_buf: *mut C,
    pub cmt_buf_size: i32,
    pub cmt_size: i32,
    pub cmt_state: i32,
}

/// `PackDefaultParamStruct`.
#[repr(C)]
#[allow(missing_docs)]
pub struct PackDefaultParams {
    pub size: i32,
    pub version_low: i32,
    pub version_high: i32,
    pub default_ini_name: [u8; MAX_PATH],
}

/// `tChangeVolProc`: 0 aborts.
pub type ChangeVolProc = unsafe extern "system" fn(*mut c_char, i32) -> i32;
/// `tChangeVolProcW`.
pub type ChangeVolProcW = unsafe extern "system" fn(*mut u16, i32) -> i32;
/// `tProcessDataProc`: 0 aborts.
pub type ProcessDataProc = unsafe extern "system" fn(*const c_char, i32) -> i32;
/// `tProcessDataProcW`.
pub type ProcessDataProcW = unsafe extern "system" fn(*const u16, i32) -> i32;

/// `OpenArchive`.
pub type OpenArchive = unsafe extern "system" fn(*mut OpenArchiveData<c_char>) -> ArcHandle;
/// `OpenArchiveW`.
pub type OpenArchiveW = unsafe extern "system" fn(*mut OpenArchiveData<u16>) -> ArcHandle;
/// `ReadHeader`, `ReadHeaderEx` and `ReadHeaderExW`: the buffer is one of
/// the header structures.
pub type ReadHeader = unsafe extern "system" fn(ArcHandle, *mut c_void) -> i32;
/// `ProcessFile`.
pub type ProcessFile =
    unsafe extern "system" fn(ArcHandle, i32, *const c_char, *const c_char) -> i32;
/// `ProcessFileW`.
pub type ProcessFileW = unsafe extern "system" fn(ArcHandle, i32, *const u16, *const u16) -> i32;
/// `CloseArchive`.
pub type CloseArchive = unsafe extern "system" fn(ArcHandle) -> i32;
/// `SetChangeVolProc`.
pub type SetChangeVolProc = unsafe extern "system" fn(ArcHandle, Option<ChangeVolProc>);
/// `SetChangeVolProcW`.
pub type SetChangeVolProcW = unsafe extern "system" fn(ArcHandle, Option<ChangeVolProcW>);
/// `SetProcessDataProc`.
pub type SetProcessDataProc = unsafe extern "system" fn(ArcHandle, Option<ProcessDataProc>);
/// `SetProcessDataProcW`.
pub type SetProcessDataProcW = unsafe extern "system" fn(ArcHandle, Option<ProcessDataProcW>);
/// `PackFiles`: archive, directory in it (or null), source directory, names,
/// flags.
pub type PackFiles =
    unsafe extern "system" fn(*mut c_char, *mut c_char, *mut c_char, *mut c_char, i32) -> i32;
/// `PackFilesW`.
pub type PackFilesW = unsafe extern "system" fn(*mut u16, *mut u16, *mut u16, *mut u16, i32) -> i32;
/// `DeleteFiles`: archive, names.
pub type DeleteFiles = unsafe extern "system" fn(*mut c_char, *mut c_char) -> i32;
/// `DeleteFilesW`.
pub type DeleteFilesW = unsafe extern "system" fn(*mut u16, *mut u16) -> i32;
/// `GetPackerCaps` and `GetBackgroundFlags`.
pub type GetFlags = unsafe extern "system" fn() -> i32;
/// `CanYouHandleThisFile`. Only the low byte of the result counts: plugins
/// return an 8-bit Boolean although the header says `BOOL`.
pub type CanYouHandleThisFile = unsafe extern "system" fn(*const c_char) -> i32;
/// `CanYouHandleThisFileW`.
pub type CanYouHandleThisFileW = unsafe extern "system" fn(*const u16) -> i32;
/// `PackSetDefaultParams`.
pub type PackSetDefaultParams = unsafe extern "system" fn(*mut PackDefaultParams);
/// `ExtensionInitialize`.
pub type ExtensionInitialize = unsafe extern "system" fn(*mut ExtensionStartupInfo);
/// `ExtensionFinalize`.
pub type ExtensionFinalize = unsafe extern "system" fn(*mut c_void);

/// `tDlgProc`, also the type of `SendDlgMsg`.
pub type DlgProc = unsafe extern "system" fn(usize, *const c_char, isize, isize, isize) -> isize;
/// `tInputBoxProc`.
pub type InputBoxProc =
    unsafe extern "system" fn(*const c_char, *const c_char, i32, *mut c_char, i32) -> i32;
/// `tMessageBoxProc`. The C header has `long` flags, the Pascal unit 32 bits.
pub type MessageBoxProc = unsafe extern "system" fn(*const c_char, *const c_char, i32) -> i32;
/// `tMsgChoiceBoxProc`.
pub type MsgChoiceBoxProc =
    unsafe extern "system" fn(*const c_char, *const c_char, *const *const c_char, i32, i32) -> i32;
/// `tDialogBoxLFMProc` and `tDialogBoxLRSProc`.
pub type DialogBoxDataProc = unsafe extern "system" fn(*const c_void, u32, Option<DlgProc>) -> i32;
/// `tDialogBoxLFMFileProc`.
pub type DialogBoxFileProc = unsafe extern "system" fn(*const c_char, Option<DlgProc>) -> i32;
/// `tDialogBoxParamProc`.
pub type DialogBoxParamProc = unsafe extern "system" fn(
    *const c_void,
    u32,
    Option<DlgProc>,
    u32,
    *mut c_void,
    *mut c_void,
) -> usize;
/// `tTranslateStringProc`.
pub type TranslateStringProc =
    unsafe extern "system" fn(*mut c_void, *const c_char, *const c_char, *mut c_char, i32) -> i32;
/// `tSetProperty`.
pub type SetPropertyProc =
    unsafe extern "system" fn(usize, *const c_char, *const c_char, *mut c_void, i32) -> isize;
/// `tGetProperty`.
pub type GetPropertyProc =
    unsafe extern "system" fn(usize, *const c_char, *const c_char, *mut c_void, i32, i32) -> isize;
/// `tCreateComponent`.
pub type CreateComponentProc = unsafe extern "system" fn(
    usize,
    *const c_char,
    *const c_char,
    *const c_char,
    *mut c_void,
) -> usize;

/// `tExtensionStartupInfo`: the same packed layout in C and Pascal. Strings
/// are UTF-8.
#[repr(C, packed)]
#[allow(missing_docs)]
pub struct ExtensionStartupInfo {
    pub struct_size: u32,
    pub plugin_dir: [u8; EXT_MAX_PATH],
    pub plugin_conf_dir: [u8; EXT_MAX_PATH],
    pub input_box: Option<InputBoxProc>,
    pub message_box: Option<MessageBoxProc>,
    pub dialog_box_lfm: Option<DialogBoxDataProc>,
    pub dialog_box_lrs: Option<DialogBoxDataProc>,
    pub dialog_box_lfm_file: Option<DialogBoxFileProc>,
    pub send_dlg_msg: Option<DlgProc>,
    pub translation: *mut c_void,
    pub translate_string: Option<TranslateStringProc>,
    pub version_api: usize,
    pub msg_choice_box: Option<MsgChoiceBoxProc>,
    pub dialog_box_param: Option<DialogBoxParamProc>,
    pub set_property: Option<SetPropertyProc>,
    pub get_property: Option<GetPropertyProc>,
    pub create_component: Option<CreateComponentProc>,
    pub language_id: [u8; 16],
    pub reserved: [u8; 4086 * size_of::<*mut c_void>()],
}

/// What the error code means (upstream `GetErrorMsg`, `rsMsgErr*`).
pub fn error_text(code: i32) -> String {
    match code {
        // A plugin that fails without saying why.
        E_SUCCESS => "The archive could not be opened",
        E_END_ARCHIVE => "No more files in archive",
        E_NO_MEMORY => "Not enough memory",
        E_BAD_DATA => "Data is bad",
        E_BAD_ARCHIVE => "CRC error in archive data",
        E_UNKNOWN_FORMAT => "Archive format unknown",
        E_EOPEN => "Cannot open existing file",
        E_ECREATE => "Cannot create file",
        E_ECLOSE => "Error closing file",
        E_EREAD => "Error reading from file",
        E_EWRITE => "Error writing to file",
        E_SMALL_BUF => "Buffer too small",
        E_EABORTED => "Function aborted by user",
        E_NO_FILES => "No files found",
        E_TOO_MANY_FILES => "Too many files to pack",
        E_NOT_SUPPORTED => "Function not supported",
        _ => return format!("Unknown error code {code}"),
    }
    .to_owned()
}

#[cfg(all(test, target_pointer_width = "64"))]
mod tests {
    use super::*;
    use std::mem::offset_of;

    #[test]
    fn header_layouts() {
        assert_eq!(offset_of!(HeaderData, file_attr), 552);
        assert_eq!(offset_of!(packed::HeaderData, file_attr), 552);
        assert_eq!(size_of::<HeaderData>(), 584);
        assert_eq!(size_of::<packed::HeaderData>(), 576);
        assert_eq!(offset_of!(HeaderDataEx, file_name), 1024);
        assert_eq!(offset_of!(HeaderDataEx, file_attr), 2088);
        assert_eq!(size_of::<HeaderDataEx>(), 3144);
        assert_eq!(offset_of!(HeaderDataExW, file_name), 2048);
        assert_eq!(offset_of!(HeaderDataExW, file_time), 4124);
        assert_eq!(offset_of!(HeaderDataExW, file_attr), 4136);
        assert_eq!(offset_of!(packed::HeaderDataExW, file_attr), 4136);
        assert_eq!(offset_of!(HeaderDataExW, mfile_time), 5192);
        assert_eq!(offset_of!(packed::HeaderDataExW, mfile_time), 5184);
        assert_eq!(size_of::<HeaderDataExW>(), 5200);
        assert_eq!(size_of::<packed::HeaderDataExW>(), 5192);
    }

    #[test]
    fn other_layouts() {
        assert_eq!(offset_of!(OpenArchiveData<u16>, open_result), 12);
        assert_eq!(offset_of!(OpenArchiveData<u16>, cmt_buf), 16);
        assert_eq!(offset_of!(OpenArchiveData<u16>, cmt_state), 32);
        assert_eq!(size_of::<OpenArchiveData<u16>>(), 40);
        assert_eq!(size_of::<PackDefaultParams>(), 272);
        assert_eq!(offset_of!(ExtensionStartupInfo, plugin_dir), 4);
        assert_eq!(offset_of!(ExtensionStartupInfo, input_box), 32772);
        assert_eq!(offset_of!(ExtensionStartupInfo, translation), 32820);
        assert_eq!(offset_of!(ExtensionStartupInfo, language_id), 32884);
        assert_eq!(size_of::<ExtensionStartupInfo>(), 65588);
    }
}
