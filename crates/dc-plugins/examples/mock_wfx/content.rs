// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Content fields, columns and icons of the mock file system plugins. What
//! is called while the plugin starts and ends goes into `content-calls`, not
//! into `calls`.

use std::{
    collections::HashMap,
    ffi::{c_char, c_void},
    fs,
    io::Write as _,
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use dc_plugins::{
    wdx::abi::{
        FT_DATETIME, FT_FIELDEMPTY, FT_FILEERROR, FT_NOMOREFIELDS, FT_NOSUCHFIELD, FT_NUMERIC_64,
        FT_STRING, FT_STRINGW,
    },
    wfx::abi::*,
};

static STOP: AtomicBool = AtomicBool::new(false);
/// A value is being read.
static READING: AtomicBool = AtomicBool::new(false);
/// Sizes of icons that were not freed.
static ICONS: Mutex<Option<HashMap<usize, usize>>> = Mutex::new(None);

/// Adds a line to the calls at the start and the end.
pub fn note(line: &str) {
    let path = super::config().join("content-calls");
    // When it ends the directory may be gone already.
    if let Ok(mut file) = fs::File::options().append(true).create(true).open(path) {
        writeln!(file, "{line}").unwrap();
    }
}

/// # Safety
/// `params` must be what `FsContentSetDefaultParams` gets.
pub unsafe fn set_default_params(params: *mut c_void) {
    // SAFETY: by the caller.
    let params = unsafe { params.cast::<DefaultParams<MAX_PATH_PASCAL>>().read() };
    assert_eq!((params.version_high, params.version_low), (1, 50));
    let ini = &params.default_ini_name;
    let len = ini.iter().position(|&b| b == 0).unwrap();
    assert!(ini[..len].ends_with(b"wdx.ini"));
    note("params");
}

/// # Safety
/// Two buffers of the size given.
pub unsafe fn supported_field(index: i32, name: *mut c_char, units: *mut c_char, max: i32) -> i32 {
    let usual = || {
        vec![
            ("Kind".to_owned(), String::new(), FT_STRING),
            ("Size".to_owned(), "bytes|kB|MB".to_owned(), FT_NUMERIC_64),
            ("Changed".to_owned(), String::new(), FT_DATETIME),
        ]
    };
    let script = super::script();
    let fields = script.fields.unwrap_or_else(usual);
    let index = if script.endless { 0 } else { index };
    let Some((field, choices, kind)) = fields.get(index as usize) else {
        note(&format!("fields {index}"));
        return FT_NOMOREFIELDS;
    };
    for (text, to) in [(field, name), (choices, units)] {
        assert!(text.len() < max as usize);
        // SAFETY: cleared, and shorter than the size given.
        unsafe { std::ptr::copy_nonoverlapping(text.as_ptr().cast(), to, text.len()) };
    }
    *kind
}

/// # Safety
/// A buffer of the size given.
pub unsafe fn detect_string(text: *mut c_char, max: i32) {
    let detect = super::script().detect;
    assert!(detect.len() < max as usize);
    // SAFETY: cleared, and shorter than the size given.
    unsafe { std::ptr::copy_nonoverlapping(detect.as_ptr().cast(), text, detect.len()) };
}

/// The parts of the default view, not longer than `max`.
pub fn default_view(max: i32) -> Option<[String; 4]> {
    note("view");
    let script = super::script();
    if script.no_view {
        return None;
    }
    if script.unterminated {
        return Some(["1"; 4].map(|text| text.repeat(max as usize)));
    }
    let usual = [
        r"[=<fs>.Kind]\n[=<fs>.Size.kB]\n[=<fs>.Changed]\n[=tc.attributestr]",
        r"Kind\nSize (kB)\nChanged\nAttributes",
        "200,50,100,-80,130,90",
        "-1|0",
    ];
    let view = script.view.unwrap_or_else(|| usual.map(str::to_owned));
    assert!(view.iter().all(|part| part.len() <= max as usize));
    Some(view)
}

pub fn wait_for_stop() {
    while !STOP.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(2));
    }
}

pub fn stop(path: &str) {
    super::note(&format!("stop {}", super::slashes(path)));
    assert!(READING.load(Ordering::SeqCst), "nothing to stop");
    STOP.store(true, Ordering::SeqCst);
}

/// `FsContentGetValue`
///
/// # Safety
/// A buffer of the size given.
pub unsafe fn value(
    path: &str,
    field: i32,
    unit: i32,
    value: *mut c_void,
    max: i32,
    wide: bool,
) -> i32 {
    STOP.store(false, Ordering::SeqCst);
    READING.store(true, Ordering::SeqCst);
    let (code, bytes) = answer(path, field, unit, wide);
    assert!(bytes.len() <= max as usize);
    // SAFETY: not more than the size given.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), value.cast(), bytes.len()) };
    READING.store(false, Ordering::SeqCst);
    code
}

fn answer(path: &str, field: i32, unit: i32, wide: bool) -> (i32, Vec<u8>) {
    let path = &super::slashes(path);
    let key = format!("{path} {field} {unit}");
    if let Err(code) = super::begin("value", &key) {
        return (code, Vec::new());
    }
    if let Some(value) = super::script().values.remove(&key) {
        return value;
    }
    let path = super::real(path);
    let Ok(meta) = fs::metadata(&path) else {
        return (FT_FILEERROR, Vec::new());
    };
    match field {
        0 => {
            let kind = match path.extension() {
                _ if meta.is_dir() => "folder".to_owned(),
                Some(extension) => format!("{} file", extension.to_str().unwrap()),
                None => "file".to_owned(),
            };
            if wide {
                let units = kind.encode_utf16().flat_map(u16::to_ne_bytes);
                (FT_STRINGW, units.collect())
            } else {
                (FT_STRING, kind.into_bytes())
            }
        }
        1 if meta.is_dir() => (FT_FIELDEMPTY, Vec::new()),
        1 => {
            let size = meta.len() as i64 >> (10 * unit);
            (FT_NUMERIC_64, size.to_ne_bytes().into())
        }
        2 => {
            let time = super::file_time(&meta) / 10_000_000 * 10_000_000;
            (FT_DATETIME, time.to_ne_bytes().into())
        }
        _ => (FT_NOSUCHFIELD, Vec::new()),
    }
}

unsafe extern "system" fn free(data: *mut c_void) {
    let len = ICONS
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .remove(&(data as usize));
    let len = len.expect("freed once");
    // SAFETY: made by `keep` with this length, and only now taken out.
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(data.cast::<u8>(), len)) });
    super::note("icon-free");
}

/// Gives away `data` until [`free`].
fn keep(data: Vec<u8>) -> *mut c_void {
    let len = data.len();
    let data = Box::into_raw(data.into_boxed_slice()).cast::<c_void>();
    let mut icons = ICONS.lock().unwrap();
    icons.get_or_insert_default().insert(data as usize, len);
    data
}

/// `FsExtractCustomIcon`: the result, and the name if it is another one.
pub fn icon(path: &str, flags: i32, icon: &mut WfxIcon) -> (i32, Option<String>) {
    let path = &super::slashes(path)[..];
    super::note(&format!("icon-flags {flags} {}", icon.size));
    if let Err(code) = super::begin("icon", path) {
        return (code, None);
    }
    if let Some(reply) = super::script().icons.remove(path) {
        icon.format = reply.format;
        icon.size = 0;
        if let Some(mut data) = reply.data {
            icon.size = reply.size.unwrap_or(data.len());
            data.resize(icon.size.max(1), 0);
            icon.data = keep(data);
        }
        icon.free = (!reply.no_free).then_some(free);
        return (reply.code, reply.name);
    }
    let name = path.trim_matches('/');
    if name.is_empty() || name.contains('/') {
        return (FS_ICON_USEDEFAULT, None);
    }
    let is_dir = path.ends_with('/');
    let color = match Path::new(name).extension() {
        _ if is_dir => [60, 120, 220],
        Some(_) => [220, 120, 40],
        None => [70, 170, 90],
    };
    let png = png(icon.size.clamp(1, 256) as u32, color);
    icon.size = png.len();
    icon.data = keep(png);
    icon.format = FS_ICON_FORMAT_BINARY;
    icon.free = Some(free);
    // All folders share theirs.
    let shared = is_dir.then(|| "mock-folder".to_owned());
    (FS_ICON_EXTRACTED_DESTROY, shared)
}

/// A disc of this colour as a PNG file, not compressed.
fn png(size: u32, color: [u8; 3]) -> Vec<u8> {
    let mut pixels = Vec::new();
    for y in 0..size as i32 {
        pixels.push(0);
        for x in 0..size as i32 {
            let [dx, dy] = [x, y].map(|at| 2 * at + 1 - size as i32);
            let inside = dx * dx + dy * dy <= (size * size) as i32;
            pixels.extend(color);
            pixels.push(if inside { 255 } else { 0 });
        }
    }
    let mut data = vec![0x78, 0x01];
    let mut blocks = pixels.chunks(0xffff).peekable();
    while let Some(block) = blocks.next() {
        let len = block.len() as u16;
        data.push(blocks.peek().is_none().into());
        data.extend(len.to_le_bytes());
        data.extend((!len).to_le_bytes());
        data.extend(block);
    }
    let (a, b) = pixels.iter().fold((1u32, 0u32), |(a, b), &byte| {
        let a = (a + u32::from(byte)) % 65521;
        (a, (b + a) % 65521)
    });
    data.extend((b << 16 | a).to_be_bytes());

    let mut head = Vec::new();
    head.extend(size.to_be_bytes());
    head.extend(size.to_be_bytes());
    head.extend([8, 6, 0, 0, 0]);
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in [(b"IHDR", head), (b"IDAT", data), (b"IEND", Vec::new())] {
        png.extend((data.len() as u32).to_be_bytes());
        let start = png.len();
        png.extend(kind);
        png.extend(data);
        let crc = png[start..].iter().fold(!0u32, |crc, &byte| {
            (0..8).fold(crc ^ u32::from(byte), |crc, _| {
                crc >> 1 ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
            })
        });
        png.extend((!crc).to_be_bytes());
    }
    png
}
