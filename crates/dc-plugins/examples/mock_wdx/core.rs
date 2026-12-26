// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What the mock content plugins share. Every call goes into `calls` in the
//! configuration directory.

use std::{
    ffi::{c_char, c_void},
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use dc_plugins::wdx::abi::*;

#[path = "script.rs"]
mod script;
use script::{Act, Script};

static CONFIG: OnceLock<PathBuf> = OnceLock::new();
static CALLS: Mutex<()> = Mutex::new(());
static STOP: AtomicBool = AtomicBool::new(false);
/// Calls run one at a time.
static BUSY: AtomicBool = AtomicBool::new(false);

/// # Safety
/// `params` must be what `ContentSetDefaultParams` gets.
pub unsafe fn set_default_params(params: *mut c_void) {
    // As a Free Pascal plugin would, the whole structure.
    // SAFETY: by the caller.
    let params = unsafe { params.cast::<DefaultParams<MAX_PATH_PASCAL>>().read() };
    assert_eq!(params.size, 4108);
    assert_eq!((params.version_high, params.version_low), (1, 50));
    let ini = &params.default_ini_name;
    let len = ini.iter().position(|&b| b == 0).unwrap();
    let ini = Path::new(std::str::from_utf8(&ini[..len]).unwrap());
    assert_eq!(ini.file_name().unwrap(), "wdx.ini");
    let _ = CONFIG.set(ini.parent().unwrap().to_owned());
    note("params");
}

fn config() -> &'static Path {
    CONFIG.get().expect("the parameters come first")
}

fn script() -> Script {
    match fs::read(config().join("script.json")) {
        Ok(json) => serde_json::from_slice(&json).unwrap(),
        Err(_) => Script::default(),
    }
}

/// Adds a line to the calls.
pub fn note(line: &str) {
    let _guard = CALLS.lock().unwrap();
    let path = config().join("calls");
    // When it ends the directory may be gone already.
    let Ok(mut file) = fs::File::options().append(true).create(true).open(path) else {
        return;
    };
    writeln!(file, "{line}").unwrap();
}

/// # Safety
/// `to` must have room for `bytes`.
unsafe fn copy(bytes: &[u8], to: *mut u8) {
    // SAFETY: by the caller.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, bytes.len()) };
}

/// # Safety
/// Two buffers of the size given.
pub unsafe fn supported_field(index: i32, name: *mut c_char, units: *mut c_char, max: i32) -> i32 {
    let script = script();
    if script.crash_on_load {
        std::process::abort();
    }
    let max = max as usize;
    let field = script.fields.get(index as usize).cloned();
    let Some((field, choices, kind)) =
        field.or_else(|| script.endless.then(|| (b"more".to_vec(), Vec::new(), 8)))
    else {
        note(&format!("fields {index}"));
        return FT_NOMOREFIELDS;
    };
    // SAFETY: shortened to the size given.
    unsafe {
        for (text, to) in [(field, name.cast::<u8>()), (choices, units.cast())] {
            assert_eq!(to.read(), 0, "cleared for every field");
            if script.unterminated {
                to.write_bytes(b'u', max);
            } else {
                copy(&text[..text.len().min(max - 1)], to);
            }
        }
    }
    kind
}

/// # Safety
/// A buffer of the size given.
#[allow(dead_code)] // not every plugin has it
pub unsafe fn detect_string(text: *mut c_char, max: i32) {
    note("detect");
    let script = script();
    let text = text.cast::<u8>();
    // SAFETY: by the caller.
    unsafe {
        if script.unterminated {
            text.write_bytes(b'd', max as usize);
        } else {
            copy(&script.detect, text);
        }
    }
}

/// `ContentGetValue`; `name` is the last part of the path, readable.
///
/// # Safety
/// A buffer of the size given.
pub unsafe fn value(
    name: &str,
    field: i32,
    unit: i32,
    value: *mut c_void,
    max: i32,
    wide: bool,
) -> i32 {
    assert!(!BUSY.swap(true, Ordering::SeqCst), "two calls at a time");
    STOP.store(false, Ordering::SeqCst);
    // SAFETY: by the caller.
    let code = unsafe { answer(name, field, unit, value.cast(), max as usize, wide) };
    BUSY.store(false, Ordering::SeqCst);
    code
}

/// # Safety
/// As [`value`].
unsafe fn answer(name: &str, field: i32, unit: i32, value: *mut u8, max: usize, wide: bool) -> i32 {
    assert_eq!(value.align_offset(8), 0);
    note(&format!("value {name} {field} {unit}"));
    if unit == CLOSE_FULLTEXT && field == 2 {
        return FT_FIELDEMPTY;
    }
    let mut acts = script().acts;
    let acts = acts
        .remove(&format!("{name} {field}"))
        .or_else(|| acts.remove(&format!("* {field}")));
    for act in acts.unwrap_or_default() {
        match act {
            Act::Crash => std::process::abort(),
            Act::CrashLater => {
                thread::spawn(|| {
                    thread::sleep(Duration::from_millis(100));
                    std::process::abort();
                });
            }
            Act::Hang(code) => {
                while !STOP.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(2));
                }
                return code;
            }
            Act::Endless => loop {
                thread::sleep(Duration::from_secs(1));
            },
            Act::Busy(ms) => thread::sleep(Duration::from_millis(ms)),
            Act::Raw(code, bytes) | Act::Again(code, bytes) => {
                // SAFETY: the tests give less than there is room for.
                unsafe { copy(&bytes, value) };
                return code;
            }
            Act::Fill(code, byte) => {
                // SAFETY: the size given.
                unsafe { value.write_bytes(byte, max) };
                return code;
            }
            Act::Part { code, text, size } => {
                let rest = &text[(unit as usize).min(text.len())..];
                if rest.is_empty() {
                    return FT_FIELDEMPTY;
                }
                // Two for the end of a UTF-16 string.
                let size = size.min(max - 2).min(rest.len());
                // SAFETY: not more than the size given.
                unsafe { copy(&rest[..size], value) };
                return code;
            }
        }
    }
    let text = format!("{name} {field} {unit}");
    let text: Vec<u8> = if wide {
        text.encode_utf16().flat_map(u16::to_ne_bytes).collect()
    } else {
        text.into_bytes()
    };
    // SAFETY: file names are shorter than the buffer.
    unsafe { copy(&text, value) };
    if wide { FT_STRINGW } else { FT_STRING }
}

#[allow(dead_code)] // not every plugin has it
pub fn stop(name: &str) {
    note(&format!("stop {name}"));
    STOP.store(true, Ordering::SeqCst);
}

/// The name in a path for a function with `char*`.
///
/// # Safety
/// A terminated string. It is changed, as a plugin may.
#[allow(dead_code)] // not every plugin has it
pub unsafe fn ansi_name(path: *mut c_char) -> String {
    // SAFETY: by the caller.
    unsafe {
        let name = last_part(std::ffi::CStr::from_ptr(path).to_bytes());
        path.write(b'?' as c_char);
        name
    }
}

/// # Safety
/// As [`ansi_name`].
#[allow(dead_code)] // not every plugin has it
pub unsafe fn wide_name(path: *mut u16) -> String {
    // SAFETY: by the caller.
    unsafe {
        let len = (0..).take_while(|&i| path.add(i).read() != 0).count();
        let units = std::slice::from_raw_parts(path, len);
        let name = last_part(String::from_utf16(units).unwrap().as_bytes());
        path.write(b'?'.into());
        name
    }
}

fn last_part(path: &[u8]) -> String {
    if cfg!(windows) {
        assert!(path[1..].starts_with(b":\\"), "{path:?}");
    } else {
        assert_eq!(path[0], b'/', "{path:?}");
    }
    let is_separator = |&b: &u8| std::path::is_separator(b.into());
    let name = path.rsplit(is_separator).next().unwrap();
    String::from_utf8_lossy(name).into_owned()
}
