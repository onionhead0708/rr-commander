// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Files on the Windows clipboard, as Explorer puts them there (upstream
//! `doublecmd/src/platform/uClipboard.pas`): `CF_HDROP`, whether they were
//! cut, and their paths as text.

use std::{
    io,
    os::windows::ffi::{OsStrExt as _, OsStringExt as _},
    path::{Path, PathBuf},
    time::Duration,
};

use windows::{
    Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL},
        System::{
            DataExchange::{
                CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard,
                RegisterClipboardFormatW, SetClipboardData,
            },
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
            Ole::{CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE},
        },
        UI::Shell::{CFSTR_PREFERREDDROPEFFECT, DROPFILES},
    },
    core::Result,
};

use super::Pasted;

/// The clipboard, open for us until dropped.
struct Open;

impl Open {
    /// Another program may have it for a moment.
    fn new() -> Result<Self> {
        let mut tries = 0;
        loop {
            // SAFETY: no requirements; closed when dropped.
            match unsafe { OpenClipboard(None) } {
                Ok(()) => return Ok(Self),
                Err(err) if tries == 10 => return Err(err),
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
            tries += 1;
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: opened by `new`.
        let _ = unsafe { CloseClipboard() };
    }
}

/// `DROPFILES` and the paths behind it, each ending in zero, with another
/// zero at the end.
fn file_list(paths: &[PathBuf]) -> Vec<u8> {
    let header = size_of::<DROPFILES>();
    // `pFiles`: where the names begin. `pt`, `fNC` stay 0; `fWide` is 1.
    let mut bytes = vec![0u8; header];
    bytes[..4].copy_from_slice(&(header as u32).to_le_bytes());
    bytes[header - 4..].copy_from_slice(&1u32.to_le_bytes());
    for path in paths {
        for unit in path.as_os_str().encode_wide().chain([0]) {
            bytes.extend(unit.to_le_bytes());
        }
    }
    bytes.extend([0, 0]);
    bytes
}

fn names_in(bytes: &[u8]) -> Option<Vec<PathBuf>> {
    let number = |at: usize| {
        let bytes = bytes.get(at..at + 4)?;
        Some(u32::from_le_bytes(bytes.try_into().ok()?) as usize)
    };
    let (start, is_wide) = (number(0)?, number(size_of::<DROPFILES>() - 4)?);
    if is_wide == 0 {
        // Programs of the last century.
        return None;
    }
    let units: Vec<u16> = bytes
        .get(start..)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|unit| u16::from_le_bytes(*unit))
        .collect();
    let names = units.split(|unit| *unit == 0).take_while(|n| !n.is_empty());
    Some(
        names
            .map(|name| std::ffi::OsString::from_wide(name).into())
            .collect(),
    )
}

/// Puts `bytes` on the open and emptied clipboard.
fn put(format: u32, bytes: &[u8]) -> Result<()> {
    // SAFETY: the memory has room for `bytes`; it belongs to Windows once
    // `SetClipboardData` has taken it, and is freed here otherwise.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let place = GlobalLock(memory);
        if !place.is_null() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), place.cast(), bytes.len());
            let _ = GlobalUnlock(memory);
        }
        let given = SetClipboardData(format, Some(HANDLE(memory.0)));
        if given.is_err() {
            let _ = GlobalFree(Some(memory));
        }
        given.map(|_| ())
    }
}

/// What the open clipboard has in `format`.
fn get(format: u32) -> Option<Vec<u8>> {
    // SAFETY: the memory stays the clipboard's, which is open for us, and
    // is read while locked, as far as it goes.
    unsafe {
        let memory = HGLOBAL(GetClipboardData(format).ok()?.0);
        let place = GlobalLock(memory);
        if place.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(place.cast::<u8>(), GlobalSize(memory)).to_vec();
        let _ = GlobalUnlock(memory);
        Some(bytes)
    }
}

fn effect_format() -> u32 {
    // SAFETY: a constant text.
    unsafe { RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT) }
}

/// Puts `paths` on the clipboard, copied or cut.
pub fn write(paths: &[PathBuf], cut: bool) -> io::Result<()> {
    let lines: Vec<_> = paths.iter().map(|p| p.to_string_lossy()).collect();
    let text: Vec<u8> = (lines.join("\r\n").encode_utf16().chain([0]))
        .flat_map(u16::to_le_bytes)
        .collect();
    let effect = match cut {
        true => DROPEFFECT_MOVE,
        false => DROPEFFECT_COPY | DROPEFFECT_LINK,
    };
    let written = (|| {
        let _open = Open::new()?;
        // SAFETY: the clipboard is open for us.
        unsafe { EmptyClipboard() }?;
        put(CF_HDROP.0.into(), &file_list(paths))?;
        put(effect_format(), &effect.0.to_le_bytes())?;
        put(CF_UNICODETEXT.0.into(), &text)
    })();
    written.map_err(|err: windows::core::Error| io::Error::other(err.message()))
}

/// The files on the clipboard.
pub fn read() -> Option<Pasted> {
    let _open = Open::new().ok()?;
    let mut paths = names_in(&get(CF_HDROP.0.into())?)?;
    paths.retain(|path| Path::new(path).is_absolute());
    let effect = get(effect_format())
        .and_then(|bytes| Some(u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?)));
    let cut =
        effect.is_some_and(|e| e & (DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0) == DROPEFFECT_MOVE.0);
    (!paths.is_empty()).then_some(Pasted { paths, cut })
}

#[cfg(test)]
mod tests {
    use super::*;

    // One test: there is only one clipboard.
    #[test]
    fn files_there_and_back() {
        let paths = vec![PathBuf::from(r"C:\a b\ü.txt"), PathBuf::from(r"D:\x")];
        assert_eq!(names_in(&file_list(&paths)).unwrap(), paths);
        assert_eq!(names_in(&[0; 7]), None);
        for cut in [true, false] {
            write(&paths, cut).unwrap();
            let paths = paths.clone();
            assert_eq!(read(), Some(Pasted { paths, cut }));
        }
    }
}
