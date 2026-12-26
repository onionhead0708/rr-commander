// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A WFX plugin for tests with only the ANSI functions. It has no
//! `FsRenMovFile`, `FsExecuteFile`, `FsSetTime` and `FsDisconnect`. Alone
//! it has no content fields, columns and icons either; `ansi_content.rs`
//! adds them.

use std::ffi::{c_char, c_void};

use dc_plugins::wfx::abi::*;

#[allow(dead_code)] // not every function is there
pub(crate) mod core;
use core::{App, Find};

pub(crate) fn z(text: &str) -> Vec<c_char> {
    text.bytes().chain([0]).map(|b| b as c_char).collect()
}

/// # Safety
/// A terminated string.
pub(crate) unsafe fn text(text: *const c_char) -> String {
    // SAFETY: by the caller.
    let text = unsafe { std::ffi::CStr::from_ptr(text) };
    text.to_str().unwrap().to_owned()
}

/// `text` in an array of `max` characters.
fn array(text: &str, max: i32) -> Vec<c_char> {
    let mut array = z(text);
    array.resize(usize::try_from(max).unwrap().max(array.len()), 0);
    array
}

struct Callbacks {
    number: i32,
    progress: ProgressProc,
    log: LogProc,
    request: RequestProc,
}

static CRYPT: std::sync::Mutex<Option<(CryptProc, i32)>> = std::sync::Mutex::new(None);

impl App for Callbacks {
    fn progress(&self, percent: i32) -> bool {
        // SAFETY: the app's function; the names may be null.
        unsafe { (self.progress)(self.number, std::ptr::null(), std::ptr::null(), percent) == 1 }
    }

    fn log(&self, kind: i32, text: &str) {
        // SAFETY: the app's function with a terminated string.
        unsafe { (self.log)(self.number, kind, z(text).as_ptr()) };
    }

    fn request(&self, kind: i32, title: &str, body: &str, value: &str, max: i32) -> (i32, String) {
        let mut value = array(value, max);
        // SAFETY: terminated strings and an array of that size.
        unsafe {
            let (title, body) = (z(title), z(body));
            let done = (self.request)(
                self.number,
                kind,
                title.as_ptr(),
                body.as_ptr(),
                value.as_mut_ptr(),
                max,
            );
            (done, text(value.as_ptr()))
        }
    }

    fn crypt(&self, mode: i32, name: &str, password: &str, max: i32) -> (i32, String) {
        let (crypt, number) = CRYPT.lock().unwrap().expect("set before it is used");
        let mut password = array(password, max);
        // SAFETY: as above.
        unsafe {
            let name = z(name);
            let code = crypt(
                self.number,
                number,
                mode,
                name.as_ptr(),
                password.as_mut_ptr(),
                max,
            );
            (code, text(password.as_ptr()))
        }
    }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsInit(
    number: i32,
    progress: ProgressProc,
    log: LogProc,
    request: RequestProc,
) -> i32 {
    core::init(Box::new(Callbacks {
        number,
        progress,
        log,
        request,
    }));
    0
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsSetCryptCallback(crypt: CryptProc, number: i32, flags: i32) {
    *CRYPT.lock().unwrap() = Some((crypt, number));
    core::note(&format!("crypt-flags {flags}"));
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsSetDefaultParams(params: *mut c_void) {
    // SAFETY: what the app passes.
    unsafe { core::set_default_params(params) };
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsGetDefRootName(name: *mut c_char, max: i32) {
    let text = b"Mock: files\0";
    assert!(max as usize >= text.len());
    // SAFETY: the array has that size.
    unsafe { std::ptr::copy_nonoverlapping(text.as_ptr().cast(), name, text.len()) };
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsLinksToLocalFiles() -> i32 {
    core::links_to_local()
}

/// Fills in the next entry, with what a plugin may leave behind it.
///
/// # Safety
/// `data` must have room for the structure.
unsafe fn fill<const N: usize>(find: &mut Find, data: *mut c_void) -> bool {
    let Some(entry) = find.next() else {
        return false;
    };
    let mut name = [0xaau8; N];
    for (to, from) in name.iter_mut().zip(entry.name.bytes().chain([0])) {
        *to = from;
    }
    let found = FindData::<u8, N> {
        attributes: entry.attr,
        created: NO_TIME.into(),
        accessed: NO_TIME.into(),
        modified: entry.modified.into(),
        size_high: (entry.size >> 32) as u32,
        size_low: entry.size as u32,
        reserved0: entry.mode,
        reserved1: 7,
        name,
        alternate_name: [0xaa; 14],
    };
    // SAFETY: by the caller.
    unsafe { data.cast::<FindData<u8, N>>().write(found) };
    true
}

/// # Safety
/// As [`fill`], for either size.
unsafe fn next(find: &mut Find, data: *mut c_void) -> bool {
    // SAFETY: by the caller.
    unsafe {
        if find.pascal {
            fill::<MAX_PATH_PASCAL>(find, data)
        } else {
            fill::<MAX_PATH_C>(find, data)
        }
    }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsFindFirst(path: *const c_char, data: *mut c_void) -> usize {
    // SAFETY: what the app passes.
    unsafe {
        let path = text(path);
        match core::find(&path) {
            Some(mut find) => {
                next(&mut find, data);
                Box::into_raw(Box::new((path, find))) as usize
            }
            None => INVALID_HANDLE,
        }
    }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsFindNext(handle: usize, data: *mut c_void) -> i32 {
    // SAFETY: made by `FsFindFirst`.
    unsafe {
        let (path, find) = &mut *(handle as *mut (String, Find));
        let found = next(find, data);
        if !found {
            core::find_end(path);
        }
        found.into()
    }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsFindClose(handle: usize) -> i32 {
    // SAFETY: made by `FsFindFirst`, closed once.
    drop(unsafe { Box::from_raw(handle as *mut (String, Find)) });
    0
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsGetFile(
    remote: *const c_char,
    local: *const c_char,
    flags: i32,
    info: *mut RemoteInfo,
) -> i32 {
    // SAFETY: what the app passes.
    unsafe { core::get(&text(remote), &text(local), flags, &*info) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsPutFile(
    local: *const c_char,
    remote: *const c_char,
    flags: i32,
) -> i32 {
    // SAFETY: what the app passes.
    unsafe { core::put(&text(local), &text(remote), flags) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsDeleteFile(path: *const c_char) -> i32 {
    // SAFETY: what the app passes.
    unsafe { core::delete(&text(path)) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsRemoveDir(path: *const c_char) -> i32 {
    // SAFETY: what the app passes.
    unsafe { core::remove_dir(&text(path)) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsMkDir(path: *const c_char) -> i32 {
    // SAFETY: what the app passes.
    unsafe { core::make_dir(&text(path)) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsStatusInfo(path: *const c_char, end: i32, operation: i32) {
    // SAFETY: what the app passes.
    unsafe { core::status(&text(path), end, operation) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsGetLocalName(name: *mut c_char, max: i32) -> i32 {
    // SAFETY: what the app passes.
    unsafe {
        let Some(path) = core::local_name(&text(name)) else {
            return 0;
        };
        let path = z(&path);
        assert!(path.len() <= max as usize);
        std::ptr::copy_nonoverlapping(path.as_ptr(), name, path.len());
        1
    }
}
