// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The binary interface of WFX plugins (`doublecmd/sdk/wfxplugin.{h,pas}`,
//! `doublecmd/src/uwfxprototypes.pas`).
//!
//! The C header and Free Pascal disagree on `MAX_PATH`: 260 and, on Linux,
//! 4096. So the structures that end with a path have two sizes, and every
//! buffer a plugin writes to must have room for the larger one. What comes
//! before the path is at the same place in both.
//!
//! Functions are `extern "system"`, as in [`crate::abi`]; `BOOL` is 32 bits.

use std::ffi::{c_char, c_void};

/// `MAX_PATH` of the C header, and everywhere on Windows.
pub const MAX_PATH_C: usize = 260;
/// The largest `MAX_PATH` a plugin may have been built with (Free Pascal on
/// Linux).
pub const MAX_PATH_PASCAL: usize = 4096;

/// Success.
pub const FS_FILE_OK: i32 = 0;
/// The target exists, and the plugin cannot resume.
pub const FS_FILE_EXISTS: i32 = 1;
/// The source was not found.
pub const FS_FILE_NOTFOUND: i32 = 2;
/// Reading failed.
pub const FS_FILE_READERROR: i32 = 3;
/// Writing failed.
pub const FS_FILE_WRITEERROR: i32 = 4;
/// The user cancelled.
pub const FS_FILE_USERABORT: i32 = 5;
/// Not supported.
pub const FS_FILE_NOTSUPPORTED: i32 = 6;
/// The target exists, and the plugin could resume.
pub const FS_FILE_EXISTSRESUMEALLOWED: i32 = 7;

/// `FsExecuteFile`: done.
pub const FS_EXEC_OK: i32 = 0;
/// It failed.
pub const FS_EXEC_ERROR: i32 = 1;
/// The app shall download the file and open it.
pub const FS_EXEC_YOURSELF: i32 = -1;
/// The app shall go to the path in the name's buffer.
pub const FS_EXEC_SYMLINK: i32 = -2;

/// Overwrite an existing target.
pub const FS_COPYFLAGS_OVERWRITE: i32 = 1;

/// `tRequestProc`: other text.
pub const RT_OTHER: i32 = 0;
/// A user name.
pub const RT_USER_NAME: i32 = 1;
/// A password.
pub const RT_PASSWORD: i32 = 2;
/// An account.
pub const RT_ACCOUNT: i32 = 3;
/// A user name for a firewall.
pub const RT_USER_NAME_FIREWALL: i32 = 4;
/// A password for a firewall.
pub const RT_PASSWORD_FIREWALL: i32 = 5;
/// A local directory.
pub const RT_TARGET_DIR: i32 = 6;
/// A URL.
pub const RT_URL: i32 = 7;
/// A message with OK.
pub const RT_MSG_OK: i32 = 8;
/// A question with Yes and No.
pub const RT_MSG_YES_NO: i32 = 9;
/// A question with OK and Cancel.
pub const RT_MSG_OK_CANCEL: i32 = 10;

/// `tLogProc`: connected.
pub const MSGTYPE_CONNECT: i32 = 1;
/// Disconnected.
pub const MSGTYPE_DISCONNECT: i32 = 2;
/// Not so important.
pub const MSGTYPE_DETAILS: i32 = 3;
/// A transfer is complete.
pub const MSGTYPE_TRANSFERCOMPLETE: i32 = 4;
/// Unused.
pub const MSGTYPE_CONNECTCOMPLETE: i32 = 5;
/// An important error.
pub const MSGTYPE_IMPORTANTERROR: i32 = 6;
/// An operation other than a transfer is complete.
pub const MSGTYPE_OPERATIONCOMPLETE: i32 = 7;

/// `FsStatusInfo`: an operation starts.
pub const FS_STATUS_START: i32 = 0;
/// It ended.
pub const FS_STATUS_END: i32 = 1;

/// `FsStatusInfo`: a listing.
pub const FS_STATUS_OP_LIST: i32 = 1;
/// A download of one entry.
pub const FS_STATUS_OP_GET_SINGLE: i32 = 2;
/// A download of several entries.
pub const FS_STATUS_OP_GET_MULTI: i32 = 3;
/// An upload of one entry.
pub const FS_STATUS_OP_PUT_SINGLE: i32 = 4;
/// An upload of several entries.
pub const FS_STATUS_OP_PUT_MULTI: i32 = 5;
/// A copy or move of one entry within the plugin.
pub const FS_STATUS_OP_RENMOV_SINGLE: i32 = 6;
/// A copy or move of several entries within the plugin.
pub const FS_STATUS_OP_RENMOV_MULTI: i32 = 7;
/// Deleting.
pub const FS_STATUS_OP_DELETE: i32 = 8;
/// Making a directory.
pub const FS_STATUS_OP_MKDIR: i32 = 10;
/// `FsExecuteFile`.
pub const FS_STATUS_OP_EXEC: i32 = 11;

/// `tCryptProc`: keep a password.
pub const FS_CRYPT_SAVE_PASSWORD: i32 = 1;
/// Give back a password.
pub const FS_CRYPT_LOAD_PASSWORD: i32 = 2;
/// The same without asking the user for anything.
pub const FS_CRYPT_LOAD_PASSWORD_NO_UI: i32 = 3;
/// Copy a password to a new connection, named in place of the password.
pub const FS_CRYPT_COPY_PASSWORD: i32 = 4;
/// The same for a connection that is renamed.
pub const FS_CRYPT_MOVE_PASSWORD: i32 = 5;
/// Forget a password.
pub const FS_CRYPT_DELETE_PASSWORD: i32 = 6;
/// `FsSetCryptCallback`: there is a place for passwords.
pub const FS_CRYPTOPT_MASTERPASS_SET: i32 = 1;

/// `dwFileAttributes`: a directory.
pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
/// A link.
pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
/// `dwReserved0` holds the Unix mode.
pub const FILE_ATTRIBUTE_UNIX_MODE: u32 = 0x8000_0000;

/// `FsFindFirst` found nothing, or failed (`wfxInvalidHandle`).
pub const INVALID_HANDLE: usize = usize::MAX;

/// `FsExtractCustomIcon`: a small icon is wanted.
pub const FS_ICONFLAG_SMALL: i32 = 1;
/// It is called in the background.
pub const FS_ICONFLAG_BACKGROUND: i32 = 2;
/// `FsExtractCustomIcon`: there is none.
pub const FS_ICON_USEDEFAULT: i32 = 0;
/// There is one, which stays with the plugin.
pub const FS_ICON_EXTRACTED: i32 = 1;
/// There is one, which the app must free.
pub const FS_ICON_EXTRACTED_DESTROY: i32 = 2;
/// It takes long: ask again in the background.
pub const FS_ICON_DELAYED: i32 = 3;
/// [`WfxIcon`]: a window handle, on Windows only.
pub const FS_ICON_FORMAT_HICON: usize = 0;
/// The name of a local file, in place of the remote name.
pub const FS_ICON_FORMAT_FILE: usize = 1;
/// A PNG or ICO file in memory.
pub const FS_ICON_FORMAT_BINARY: usize = 2;

/// `FILETIME`: 100 ns steps since 1601 (UTC).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct FileTime {
    pub low: u32,
    pub high: u32,
}

impl FileTime {
    /// As one number.
    pub fn value(self) -> u64 {
        u64::from(self.high) << 32 | u64::from(self.low)
    }
}

impl From<u64> for FileTime {
    fn from(value: u64) -> Self {
        Self {
            low: value as u32,
            high: (value >> 32) as u32,
        }
    }
}

/// `FILETIME` of an entry without a time.
pub const NO_TIME: u64 = 0xffff_ffff_ffff_fffe;

/// `WIN32_FIND_DATAA` and `WIN32_FIND_DATAW`, with `C` the character type
/// and `N` the plugin's `MAX_PATH`.
#[repr(C)]
#[allow(missing_docs)]
pub struct FindData<C, const N: usize> {
    pub attributes: u32,
    pub created: FileTime,
    pub accessed: FileTime,
    pub modified: FileTime,
    pub size_high: u32,
    pub size_low: u32,
    pub reserved0: u32,
    pub reserved1: u32,
    pub name: [C; N],
    pub alternate_name: [C; 14],
}

/// The largest find data a plugin may write.
pub const FIND_DATA_MAX: usize = size_of::<FindData<u16, MAX_PATH_PASCAL>>();

/// `RemoteInfoStruct`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct RemoteInfo {
    pub size_low: u32,
    pub size_high: u32,
    pub modified: FileTime,
    pub attr: i32,
}

/// `TWfxIcon`
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WfxIcon {
    /// The handle or the data.
    pub data: *mut c_void,
    /// The size wanted in pixels; afterwards that of the data in bytes.
    pub size: usize,
    /// `FS_ICON_FORMAT_*`
    pub format: usize,
    /// Frees the data.
    pub free: Option<unsafe extern "system" fn(*mut c_void)>,
}

/// `FsDefaultParamStruct`, with `N` the plugin's `MAX_PATH`.
#[repr(C)]
#[allow(missing_docs)]
pub struct DefaultParams<const N: usize> {
    pub size: i32,
    pub version_low: u32,
    pub version_high: u32,
    pub default_ini_name: [u8; N],
}

/// `tProgressProc`: 1 aborts.
pub type ProgressProc = unsafe extern "system" fn(i32, *const c_char, *const c_char, i32) -> i32;
/// `tProgressProcW`.
pub type ProgressProcW = unsafe extern "system" fn(i32, *const u16, *const u16, i32) -> i32;
/// `tLogProc`.
pub type LogProc = unsafe extern "system" fn(i32, i32, *const c_char);
/// `tLogProcW`.
pub type LogProcW = unsafe extern "system" fn(i32, i32, *const u16);
/// `tRequestProc`: title, text, returned text, its size.
pub type RequestProc =
    unsafe extern "system" fn(i32, i32, *const c_char, *const c_char, *mut c_char, i32) -> i32;
/// `tRequestProcW`.
pub type RequestProcW =
    unsafe extern "system" fn(i32, i32, *const u16, *const u16, *mut u16, i32) -> i32;
/// `tCryptProc`: plugin, crypt number, mode, connection, password, its size.
pub type CryptProc =
    unsafe extern "system" fn(i32, i32, i32, *const c_char, *mut c_char, i32) -> i32;
/// `tCryptProcW`.
pub type CryptProcW = unsafe extern "system" fn(i32, i32, i32, *const u16, *mut u16, i32) -> i32;

/// `FsInit`.
pub type FsInit = unsafe extern "system" fn(i32, ProgressProc, LogProc, RequestProc) -> i32;
/// `FsInitW`.
pub type FsInitW = unsafe extern "system" fn(i32, ProgressProcW, LogProcW, RequestProcW) -> i32;
/// `FsSetCryptCallback`.
pub type FsSetCryptCallback = unsafe extern "system" fn(CryptProc, i32, i32);
/// `FsSetCryptCallbackW`.
pub type FsSetCryptCallbackW = unsafe extern "system" fn(CryptProcW, i32, i32);
/// `FsSetDefaultParams`.
pub type FsSetDefaultParams = unsafe extern "system" fn(*mut c_void);
/// `FsGetDefRootName`.
pub type FsGetDefRootName = unsafe extern "system" fn(*mut c_char, i32);
/// `FsLinksToLocalFiles`.
pub type FsLinksToLocalFiles = unsafe extern "system" fn() -> i32;
/// `FsFindFirst`: the buffer is one of the [`FindData`] structures.
pub type FsFindFirst = unsafe extern "system" fn(*const c_char, *mut c_void) -> usize;
/// `FsFindFirstW`.
pub type FsFindFirstW = unsafe extern "system" fn(*const u16, *mut c_void) -> usize;
/// `FsFindNext` and `FsFindNextW`.
pub type FsFindNext = unsafe extern "system" fn(usize, *mut c_void) -> i32;
/// `FsFindClose`.
pub type FsFindClose = unsafe extern "system" fn(usize) -> i32;
/// `FsMkDir`, `FsDeleteFile`, `FsRemoveDir` and `FsDisconnect`.
pub type FsPath = unsafe extern "system" fn(*const c_char) -> i32;
/// Their Unicode forms.
pub type FsPathW = unsafe extern "system" fn(*const u16) -> i32;
/// `FsExecuteFile`: window, name (in and out), verb.
pub type FsExecuteFile = unsafe extern "system" fn(usize, *mut c_char, *const c_char) -> i32;
/// `FsExecuteFileW`.
pub type FsExecuteFileW = unsafe extern "system" fn(usize, *mut u16, *const u16) -> i32;
/// `FsRenMovFile`: from, to, move, overwrite.
pub type FsRenMovFile =
    unsafe extern "system" fn(*const c_char, *const c_char, i32, i32, *mut RemoteInfo) -> i32;
/// `FsRenMovFileW`.
pub type FsRenMovFileW =
    unsafe extern "system" fn(*const u16, *const u16, i32, i32, *mut RemoteInfo) -> i32;
/// `FsGetFile`: remote name, local name, flags.
pub type FsGetFile =
    unsafe extern "system" fn(*const c_char, *const c_char, i32, *mut RemoteInfo) -> i32;
/// `FsGetFileW`.
pub type FsGetFileW =
    unsafe extern "system" fn(*const u16, *const u16, i32, *mut RemoteInfo) -> i32;
/// `FsPutFile`: local name, remote name, flags.
pub type FsPutFile = unsafe extern "system" fn(*const c_char, *const c_char, i32) -> i32;
/// `FsPutFileW`.
pub type FsPutFileW = unsafe extern "system" fn(*const u16, *const u16, i32) -> i32;
/// `FsSetTime`: creation, access and modification; null leaves one as it is.
pub type FsSetTime = unsafe extern "system" fn(
    *const c_char,
    *const FileTime,
    *const FileTime,
    *const FileTime,
) -> i32;
/// `FsSetTimeW`.
pub type FsSetTimeW =
    unsafe extern "system" fn(*const u16, *const FileTime, *const FileTime, *const FileTime) -> i32;
/// `FsStatusInfo`: directory, start or end, operation.
pub type FsStatusInfo = unsafe extern "system" fn(*const c_char, i32, i32);
/// `FsStatusInfoW`.
pub type FsStatusInfoW = unsafe extern "system" fn(*const u16, i32, i32);
/// `FsGetLocalName`: name (in and out), size of its buffer.
pub type FsGetLocalName = unsafe extern "system" fn(*mut c_char, i32) -> i32;
/// `FsGetLocalNameW`.
pub type FsGetLocalNameW = unsafe extern "system" fn(*mut u16, i32) -> i32;
/// `FsExtractCustomIcon`: name (in and out), flags, icon.
pub type FsExtractCustomIcon = unsafe extern "system" fn(*mut c_char, i32, *mut WfxIcon) -> i32;
/// `FsExtractCustomIconW`.
pub type FsExtractCustomIconW = unsafe extern "system" fn(*mut u16, i32, *mut WfxIcon) -> i32;
/// `FsContentGetDefaultView`: contents, headers, widths, options, size of
/// each.
pub type FsContentGetDefaultView =
    unsafe extern "system" fn(*mut c_char, *mut c_char, *mut c_char, *mut c_char, i32) -> i32;
/// `FsContentGetDefaultViewW`.
pub type FsContentGetDefaultViewW =
    unsafe extern "system" fn(*mut u16, *mut u16, *mut u16, *mut u16, i32) -> i32;

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;

    #[test]
    fn find_data() {
        type C = FindData<u8, MAX_PATH_C>;
        type W = FindData<u16, MAX_PATH_C>;
        type PascalW = FindData<u16, MAX_PATH_PASCAL>;
        assert_eq!(offset_of!(C, created), 4);
        assert_eq!(offset_of!(C, accessed), 12);
        assert_eq!(offset_of!(C, modified), 20);
        assert_eq!(offset_of!(C, size_high), 28);
        assert_eq!(offset_of!(C, size_low), 32);
        assert_eq!(offset_of!(C, reserved0), 36);
        assert_eq!(offset_of!(C, name), 44);
        assert_eq!(offset_of!(W, name), 44);
        assert_eq!(offset_of!(PascalW, name), 44);
        assert_eq!(offset_of!(C, alternate_name), 304);
        assert_eq!(offset_of!(W, alternate_name), 564);
        // 318 bytes, padded in C.
        assert_eq!(size_of::<C>(), 320);
        assert_eq!(size_of::<W>(), 592);
        assert_eq!(FIND_DATA_MAX, 8264);
    }

    #[test]
    fn other_layouts() {
        assert_eq!(size_of::<RemoteInfo>(), 20);
        assert_eq!(offset_of!(RemoteInfo, modified), 8);
        assert_eq!(offset_of!(RemoteInfo, attr), 16);
        assert_eq!(size_of::<DefaultParams<MAX_PATH_C>>(), 272);
        assert_eq!(size_of::<DefaultParams<MAX_PATH_PASCAL>>(), 4108);
        assert_eq!(offset_of!(DefaultParams<MAX_PATH_C>, default_ini_name), 12);
        assert_eq!(size_of::<WfxIcon>(), 4 * size_of::<usize>());
        assert_eq!(offset_of!(WfxIcon, free), 3 * size_of::<usize>());
        let time = FileTime::from(NO_TIME);
        assert_eq!((time.low, time.high), (0xffff_fffe, 0xffff_ffff));
        assert_eq!(time.value(), NO_TIME);
    }
}
