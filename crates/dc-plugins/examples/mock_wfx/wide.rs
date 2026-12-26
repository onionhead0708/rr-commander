// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A WFX plugin for tests with only the Unicode functions, and all of them.

use std::ffi::{c_char, c_void};

use dc_plugins::wfx::abi::*;

mod core;
use core::{App, Find, content};

fn z(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// # Safety
/// A terminated string.
unsafe fn text(text: *const u16) -> String {
    let mut units = Vec::new();
    // SAFETY: by the caller; not past the terminator.
    while let unit @ 1.. = unsafe { *text.add(units.len()) } {
        units.push(unit);
    }
    String::from_utf16(&units).unwrap()
}

/// `text` in an array of `max` characters.
fn array(text: &str, max: i32) -> Vec<u16> {
    let mut array = z(text);
    array.resize(usize::try_from(max).unwrap().max(array.len()), 0);
    array
}

struct Callbacks {
    number: i32,
    progress: ProgressProcW,
    log: LogProcW,
    request: RequestProcW,
}

static CRYPT: std::sync::Mutex<Option<(CryptProcW, i32)>> = std::sync::Mutex::new(None);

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
pub unsafe extern "system" fn FsInitW(
    number: i32,
    progress: ProgressProcW,
    log: LogProcW,
    request: RequestProcW,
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
pub unsafe extern "system" fn FsSetCryptCallbackW(crypt: CryptProcW, number: i32, flags: i32) {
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
    let mut name = [0xaaaau16; N];
    for (to, from) in name.iter_mut().zip(entry.name.encode_utf16().chain([0])) {
        *to = from;
    }
    let found = FindData::<u16, N> {
        attributes: entry.attr,
        created: NO_TIME.into(),
        accessed: NO_TIME.into(),
        modified: entry.modified.into(),
        size_high: (entry.size >> 32) as u32,
        size_low: entry.size as u32,
        reserved0: entry.mode,
        reserved1: 7,
        name,
        alternate_name: [0xaaaa; 14],
    };
    // SAFETY: by the caller.
    unsafe { data.cast::<FindData<u16, N>>().write(found) };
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
pub unsafe extern "system" fn FsFindFirstW(path: *const u16, data: *mut c_void) -> usize {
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
pub unsafe extern "system" fn FsFindNextW(handle: usize, data: *mut c_void) -> i32 {
    // SAFETY: made by `FsFindFirstW`.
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
    // SAFETY: made by `FsFindFirstW`, closed once.
    drop(unsafe { Box::from_raw(handle as *mut (String, Find)) });
    0
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsGetFileW(
    remote: *const u16,
    local: *const u16,
    flags: i32,
    info: *mut RemoteInfo,
) -> i32 {
    // SAFETY: what the app passes.
    unsafe { core::get(&text(remote), &text(local), flags, &*info) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsPutFileW(local: *const u16, remote: *const u16, flags: i32) -> i32 {
    // SAFETY: what the app passes.
    unsafe { core::put(&text(local), &text(remote), flags) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsDeleteFileW(path: *const u16) -> i32 {
    // SAFETY: what the app passes.
    unsafe { core::delete(&text(path)) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsRemoveDirW(path: *const u16) -> i32 {
    // SAFETY: what the app passes.
    unsafe { core::remove_dir(&text(path)) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsMkDirW(path: *const u16) -> i32 {
    // SAFETY: what the app passes.
    unsafe { core::make_dir(&text(path)) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsDisconnectW(path: *const u16) -> i32 {
    // SAFETY: what the app passes.
    unsafe { core::disconnect(&text(path)) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsStatusInfoW(path: *const u16, end: i32, operation: i32) {
    // SAFETY: what the app passes.
    unsafe { core::status(&text(path), end, operation) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsRenMovFileW(
    from: *const u16,
    to: *const u16,
    move_: i32,
    overwrite: i32,
    _info: *mut RemoteInfo,
) -> i32 {
    // SAFETY: what the app passes.
    unsafe { core::ren_mov(&text(from), &text(to), move_, overwrite) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsSetTimeW(
    path: *const u16,
    _created: *const FileTime,
    _accessed: *const FileTime,
    modified: *const FileTime,
) -> i32 {
    // SAFETY: what the app passes.
    unsafe { core::set_time(&text(path), *modified) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsExecuteFileW(_: usize, name: *mut u16, verb: *const u16) -> i32 {
    // SAFETY: what the app passes; the name's array takes any path.
    unsafe {
        let (code, path) = core::execute(&text(name), &text(verb));
        if let Some(path) = path {
            let path = z(&path);
            std::ptr::copy_nonoverlapping(path.as_ptr(), name, path.len());
        }
        code
    }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsGetLocalNameW(name: *mut u16, max: i32) -> i32 {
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
pub unsafe extern "system" fn FsContentGetValueW(
    path: *mut u16,
    field: i32,
    unit: i32,
    value: *mut c_void,
    max: i32,
    flags: i32,
) -> i32 {
    assert_eq!(flags, 0);
    // SAFETY: what the app passes.
    unsafe { content::value(&text(path), field, unit, value, max, true) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsContentStopGetValueW(path: *mut u16) {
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
pub unsafe extern "system" fn FsContentGetDefaultViewW(
    contents: *mut u16,
    headers: *mut u16,
    widths: *mut u16,
    options: *mut u16,
    max: i32,
) -> i32 {
    let Some(view) = content::default_view(max) else {
        return 0;
    };
    for (part, to) in view.iter().zip([contents, headers, widths, options]) {
        let units: Vec<u16> = part.encode_utf16().collect();
        // SAFETY: cleared, and not longer than the size given.
        unsafe { std::ptr::copy_nonoverlapping(units.as_ptr(), to, units.len()) };
    }
    1
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsExtractCustomIconW(
    name: *mut u16,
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
