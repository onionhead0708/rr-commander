// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A WCX plugin for tests with only the ANSI functions, in the C layout.
//! No extension API, as the plugins of Total Commander.

use std::{
    ffi::{CStr, c_char, c_void},
    path::PathBuf,
    sync::Mutex,
};

use dc_plugins::abi::*;

mod core;
use core::{Archive, Strings};

#[derive(Clone, Copy, Default)]
struct Ansi {
    progress: Option<ProcessDataProc>,
    volume: Option<ChangeVolProc>,
}

impl Strings for Ansi {
    fn progress(&self, size: i32) -> i32 {
        // SAFETY: the app's function; the name may be null.
        unsafe { self.progress.unwrap()(std::ptr::null(), size) }
    }

    fn volume(&self, path: &str, mode: i32) -> (i32, String) {
        let mut name = [0 as c_char; MAX_PATH];
        for (to, from) in name.iter_mut().zip(path.bytes()) {
            *to = from as c_char;
        }
        // SAFETY: the app's function; a terminated string in an array of
        // the size it expects.
        unsafe {
            let go = self.volume.unwrap()(name.as_mut_ptr(), mode);
            let path = CStr::from_ptr(name.as_ptr()).to_str().unwrap();
            (go, path.to_owned())
        }
    }
}

type Mock = Archive<Ansi>;

/// The callbacks for packing and deleting.
static GLOBAL: Mutex<Ansi> = Mutex::new(Ansi {
    progress: None,
    volume: None,
});

/// Which callbacks to set.
///
/// # Safety
/// The handle must be open or the one for none.
unsafe fn callbacks(handle: ArcHandle, set: impl FnOnce(&mut Ansi)) {
    if handle == INVALID_HANDLE {
        set(&mut GLOBAL.lock().unwrap());
    } else {
        // SAFETY: by the caller.
        set(&mut unsafe { archive(handle) }.strings);
    }
}

/// The names in a list that ends with an empty one.
///
/// # Safety
/// It must be such a list.
unsafe fn list(mut at: *const c_char) -> Vec<Vec<u8>> {
    let mut names = Vec::new();
    loop {
        // SAFETY: not past the empty name at the end.
        let name = unsafe { CStr::from_ptr(at) }.to_bytes();
        if name.is_empty() {
            return names;
        }
        names.push(name.to_vec());
        // SAFETY: as above.
        at = unsafe { at.add(name.len() + 1) };
    }
}

/// The archive behind a handle.
///
/// # Safety
/// The handle must be open.
unsafe fn archive<'a>(handle: ArcHandle) -> &'a mut Mock {
    // SAFETY: made by `Box::into_raw` in `OpenArchive`.
    unsafe { &mut *(handle as *mut Mock) }
}

unsafe fn path(text: *const c_char) -> PathBuf {
    // SAFETY: the app passes terminated strings.
    core::os_path(unsafe { CStr::from_ptr(text) }.to_bytes())
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn OpenArchive(data: *mut OpenArchiveData<c_char>) -> ArcHandle {
    // SAFETY: the app passes a valid structure.
    let (data, path) = unsafe { (&mut *data, path((*data).arc_name)) };
    match Mock::open(&path, data.open_mode, Ansi::default()) {
        Ok(archive) => Box::into_raw(archive) as ArcHandle,
        Err(code) => {
            data.open_result = code;
            0
        }
    }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ReadHeader(handle: ArcHandle, header: *mut c_void) -> i32 {
    // SAFETY: an open handle and a structure of this type.
    let (archive, header) = unsafe { (archive(handle), &mut *header.cast::<HeaderData>()) };
    let entry = match archive.header() {
        Ok(entry) => entry,
        Err(code) => return code,
    };
    header.file_name[..entry.name.len()].copy_from_slice(&entry.name);
    header.unp_size = entry.size.unwrap_or(entry.data.len() as i64) as i32;
    header.pack_size = entry.data.len() as i32;
    header.file_attr = core::file_attr(entry.attr);
    header.file_time = core::file_time(entry.time);
    E_SUCCESS
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ProcessFile(
    handle: ArcHandle,
    operation: i32,
    _: *const c_char,
    name: *const c_char,
) -> i32 {
    // SAFETY: an open handle and a terminated string.
    unsafe { archive(handle).process(operation, Some(&path(name))) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn CloseArchive(handle: ArcHandle) -> i32 {
    // SAFETY: made by `Box::into_raw` in `OpenArchive`, closed once.
    let mut archive = unsafe { Box::from_raw(handle as *mut Mock) };
    archive.finish();
    E_SUCCESS
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn SetProcessDataProc(handle: ArcHandle, f: Option<ProcessDataProc>) {
    // SAFETY: an open handle or none.
    unsafe { callbacks(handle, |own| own.progress = f) };
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn SetChangeVolProc(handle: ArcHandle, f: Option<ChangeVolProc>) {
    // SAFETY: an open handle or none.
    unsafe { callbacks(handle, |own| own.volume = f) };
}

/// Tells this plugin where its settings are.
///
/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn PackSetDefaultParams(params: *mut PackDefaultParams) {
    // SAFETY: the app passes a valid structure.
    let name = unsafe { path((*params).default_ini_name.as_ptr().cast()) };
    core::set_config_dir(name.parent().unwrap());
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetPackerCaps() -> i32 {
    core::changes().caps.unwrap_or(0)
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn PackFiles(
    archive: *mut c_char,
    sub_path: *mut c_char,
    source: *mut c_char,
    names: *mut c_char,
    flags: i32,
) -> i32 {
    let strings = *GLOBAL.lock().unwrap();
    // SAFETY: terminated strings, the second may be null, and a list.
    unsafe {
        let sub_path = (!sub_path.is_null()).then(|| CStr::from_ptr(sub_path).to_bytes().to_vec());
        core::pack(
            &path(archive),
            sub_path,
            &path(source),
            &list(names),
            flags,
            &strings,
        )
    }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DeleteFiles(archive: *mut c_char, names: *mut c_char) -> i32 {
    let strings = *GLOBAL.lock().unwrap();
    // SAFETY: a terminated string and a list.
    unsafe { core::delete(&path(archive), &list(names), &strings) }
}
