// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A WCX plugin for tests with only the Unicode functions, the extension API
//! and `GetPackerCaps`. Each entry says which layout its header has.

use std::{
    ffi::c_void,
    path::{Path, PathBuf},
    sync::Mutex,
};

use dc_plugins::abi::*;

mod core;
use core::{Archive, Strings};

#[derive(Clone, Copy, Default)]
struct Wide {
    progress: Option<ProcessDataProcW>,
    volume: Option<ChangeVolProcW>,
}

fn string(text: *const u16) -> String {
    let mut units = Vec::new();
    // SAFETY: the app passes terminated strings; the loop stops there.
    while let unit @ 1.. = unsafe { *text.add(units.len()) } {
        units.push(unit);
    }
    String::from_utf16(&units).unwrap()
}

impl Strings for Wide {
    fn progress(&self, size: i32) -> i32 {
        let name: Vec<u16> = "name\0".encode_utf16().collect();
        // SAFETY: the app's function and a terminated string.
        unsafe { self.progress.unwrap()(name.as_ptr(), size) }
    }

    fn volume(&self, path: &str, mode: i32) -> (i32, String) {
        let mut name = [0u16; MAX_PATH];
        for (to, from) in name.iter_mut().zip(path.encode_utf16()) {
            *to = from;
        }
        // SAFETY: the app's function; a terminated string in an array of
        // the size it expects.
        let go = unsafe { self.volume.unwrap()(name.as_mut_ptr(), mode) };
        (go, string(name.as_ptr()))
    }
}

type Mock = Archive<Wide>;

/// The callbacks for packing and deleting.
static GLOBAL: Mutex<Wide> = Mutex::new(Wide {
    progress: None,
    volume: None,
});

/// Which callbacks to set.
///
/// # Safety
/// The handle must be open or the one for none.
unsafe fn callbacks(handle: ArcHandle, set: impl FnOnce(&mut Wide)) {
    if handle == INVALID_HANDLE {
        set(&mut GLOBAL.lock().unwrap());
    } else {
        // SAFETY: by the caller.
        set(&mut unsafe { archive(handle) }.strings);
    }
}

/// The names in a list that ends with an empty one.
fn list(mut at: *const u16) -> Vec<Vec<u8>> {
    let mut names = Vec::new();
    loop {
        let name = string(at);
        if name.is_empty() {
            return names;
        }
        // SAFETY: not past the empty name at the end.
        at = unsafe { at.add(name.encode_utf16().count() + 1) };
        names.push(name.into_bytes());
    }
}

/// The archive behind a handle.
///
/// # Safety
/// The handle must be open.
unsafe fn archive<'a>(handle: ArcHandle) -> &'a mut Mock {
    // SAFETY: made by `Box::into_raw` in `OpenArchiveW`.
    unsafe { &mut *(handle as *mut Mock) }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ExtensionInitialize(info: *mut ExtensionStartupInfo) {
    core::set_info(info);
}

/// Leaves a mark in the configuration directory.
///
/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ExtensionFinalize(_: *mut c_void) {
    if let Some(dir) = core::config_dir() {
        let _ = std::fs::write(dir.join("finalized"), "");
    }
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetPackerCaps() -> i32 {
    core::changes().caps.unwrap_or(4 | 64 | 1 << 20)
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn PackFilesW(
    archive: *mut u16,
    sub_path: *mut u16,
    source: *mut u16,
    names: *mut u16,
    flags: i32,
) -> i32 {
    let strings = *GLOBAL.lock().unwrap();
    let sub_path = (!sub_path.is_null()).then(|| string(sub_path).into_bytes());
    let (archive, source) = (string(archive), string(source));
    core::pack(
        Path::new(&archive),
        sub_path,
        Path::new(&source),
        &list(names),
        flags,
        &strings,
    )
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DeleteFilesW(archive: *mut u16, names: *mut u16) -> i32 {
    let strings = *GLOBAL.lock().unwrap();
    core::delete(Path::new(&string(archive)), &list(names), &strings)
}

/// Returns a Boolean of 8 bits with garbage above, as Pascal plugins may.
///
/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn CanYouHandleThisFileW(name: *const u16) -> i32 {
    let json = std::fs::read(string(name)).unwrap_or_default();
    0x5a00 | i32::from(json.starts_with(b"{"))
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn OpenArchiveW(data: *mut OpenArchiveData<u16>) -> ArcHandle {
    // SAFETY: the app passes a valid structure.
    let data = unsafe { &mut *data };
    let path = PathBuf::from(string(data.arc_name));
    match Mock::open(&path, data.open_mode, Wide::default()) {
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
pub unsafe extern "system" fn ReadHeaderExW(handle: ArcHandle, header: *mut c_void) -> i32 {
    // SAFETY: an open handle.
    let archive = unsafe { archive(handle) };
    let entry = match archive.header() {
        Ok(entry) => entry,
        Err(code) => return code,
    };
    let size = entry.size.unwrap_or(entry.data.len() as i64) as u64;
    let name = String::from_utf8_lossy(&entry.name);
    // Both types have the same fields.
    macro_rules! fill {
        ($type:ty) => {{
            // SAFETY: a zeroed buffer with room for this type; the packed
            // one has no alignment.
            let header = unsafe { &mut *header.cast::<$type>() };
            let mut array = [0u16; 1024];
            for (to, from) in array.iter_mut().zip(name.encode_utf16()) {
                *to = from;
            }
            header.file_name = array;
            header.unp_size = size as u32;
            header.unp_size_high = (size >> 32) as u32;
            header.pack_size = entry.data.len() as u32;
            header.file_attr = core::file_attr(entry.attr);
            header.file_time = core::file_time(entry.time);
            header.mfile_time = entry.fine_time;
        }};
    }
    if entry.pascal {
        fill!(packed::HeaderDataExW);
    } else {
        fill!(HeaderDataExW);
    }
    E_SUCCESS
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ProcessFileW(
    handle: ArcHandle,
    operation: i32,
    _: *const u16,
    name: *const u16,
) -> i32 {
    let name = string(name);
    // SAFETY: an open handle.
    unsafe { archive(handle) }.process(operation, Some(Path::new(&name)))
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn CloseArchive(handle: ArcHandle) -> i32 {
    // SAFETY: made by `Box::into_raw` in `OpenArchiveW`, closed once.
    let mut archive = unsafe { Box::from_raw(handle as *mut Mock) };
    archive.finish();
    E_SUCCESS
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn SetProcessDataProcW(handle: ArcHandle, f: Option<ProcessDataProcW>) {
    // SAFETY: an open handle or none.
    unsafe { callbacks(handle, |own| own.progress = f) };
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn SetChangeVolProcW(handle: ArcHandle, f: Option<ChangeVolProcW>) {
    // SAFETY: an open handle or none.
    unsafe { callbacks(handle, |own| own.volume = f) };
}
