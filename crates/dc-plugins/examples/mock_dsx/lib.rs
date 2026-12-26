// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A DSX plugin for tests. Every call goes into `calls` in the configuration
//! directory.

use std::{
    ffi::{CStr, CString, c_void},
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

use dc_plugins::{
    dsx::abi::*,
    wfx::abi::{DefaultParams, MAX_PATH_PASCAL},
};

mod script;
use script::{Act, Script};

/// Not 0, to see that it comes back.
const NUMBER: i32 = 7;

struct App {
    config: PathBuf,
    add: AddFileProc,
    status: UpdateStatusProc,
}

static APP: OnceLock<App> = OnceLock::new();
static CALLS: Mutex<()> = Mutex::new(());
static STOP: AtomicBool = AtomicBool::new(false);

fn app() -> &'static App {
    APP.get().expect("Init comes first")
}

fn script() -> Script {
    match fs::read(app().config.join("script.json")) {
        Ok(json) => serde_json::from_slice(&json).unwrap(),
        Err(_) => Script {
            acts: vec![Act::Folder],
            ..Script::default()
        },
    }
}

fn note(line: &str) {
    let _guard = CALLS.lock().unwrap();
    let path = app().config.join("calls");
    if let Ok(mut file) = fs::File::options().append(true).create(true).open(path) {
        writeln!(file, "{line}").unwrap();
    }
}

fn add(file: &[u8]) {
    let file = CString::new(file).unwrap();
    // SAFETY: a terminated string.
    unsafe { (app().add)(NUMBER, file.as_ptr()) };
}

fn status(text: &str) {
    let text = CString::new(text).unwrap();
    // SAFETY: a terminated string.
    unsafe { (app().status)(NUMBER, text.as_ptr(), 1) };
}

fn text(field: &[u8]) -> String {
    let text = CStr::from_bytes_until_nul(field).expect("terminated");
    text.to_string_lossy().into_owned()
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Init(
    params: *mut c_void,
    add: AddFileProc,
    status: UpdateStatusProc,
) -> i32 {
    // As a Free Pascal plugin would, the whole structure.
    // SAFETY: by the caller.
    let params = unsafe { params.cast::<DefaultParams<MAX_PATH_PASCAL>>().read() };
    assert_eq!((params.version_high, params.version_low), (0, 10));
    let ini = text(&params.default_ini_name);
    let ini = Path::new(&ini);
    assert_eq!(ini.file_name().unwrap(), "dsx.ini");
    let config = ini.parent().unwrap().to_owned();
    assert!(
        APP.set(App {
            config,
            add,
            status
        })
        .is_ok(),
        "initialised twice"
    );
    note("init");
    NUMBER
}

/// # Safety
/// As the SDK says.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn StartSearch(number: i32, record: *mut SearchRecord) {
    assert_eq!(number, NUMBER);
    // SAFETY: by the caller.
    let record = unsafe { (*record).clone() };
    assert_eq!(record.attributes, ANY_FILE);
    assert_eq!(record.is_replace_text, 0);
    let mut line = format!(
        "search {} {}",
        text(&record.start_path),
        text(&record.file_mask)
    );
    let (from, to) = (record.file_size_from, record.file_size_to);
    for (is, what) in [
        (record.case_sensitive, "case".to_owned()),
        (record.not_containing_text, "not".to_owned()),
        (record.is_find_text, text(&record.find_text)),
        (record.is_file_size_from, format!(">={from}")),
        (record.is_file_size_to, format!("<={to}")),
        (
            record.is_date_from & record.is_time_from,
            format!("from {:.3}", record.date_time_from),
        ),
        (
            record.is_date_to & record.is_time_to,
            format!("to {:.3}", record.date_time_to),
        ),
    ] {
        if is == 1 {
            line.push_str(&format!(" {what}"));
        }
    }
    line.push_str(&text(&record.attrib_str));
    note(&line);
    let script = script();
    if script.thread {
        thread::spawn(move || search(script.acts, &record));
    } else {
        search(script.acts, &record);
        note("returned");
    }
}

fn search(acts: Vec<Act>, record: &SearchRecord) {
    for act in acts {
        match act {
            Act::File(file) => add(&file),
            // SAFETY: tests that it is taken for the end.
            Act::Null => unsafe { (app().add)(NUMBER, std::ptr::null()) },
            Act::Many(count) => {
                for n in 0..count {
                    add(format!("/many/{n}").as_bytes());
                }
            }
            Act::Status(text) => status(&text),
            Act::Crash => std::process::abort(),
            Act::Endless => loop {
                thread::sleep(Duration::from_secs(1));
            },
            Act::UntilStopped => {
                while !STOP.load(Ordering::SeqCst) {
                    status("/busy");
                    thread::sleep(Duration::from_millis(2));
                }
            }
            Act::Folder => {
                let start = text(&record.start_path);
                let mask = text(&record.file_mask);
                let end = mask.trim_start_matches('*');
                for entry in fs::read_dir(start).unwrap().flatten() {
                    let path = entry.path().into_os_string().into_string().unwrap();
                    if path.ends_with(end) {
                        add(path.as_bytes());
                    }
                }
                add(b"");
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn StopSearch(number: i32) {
    assert_eq!(number, NUMBER);
    note("stop");
    STOP.store(true, Ordering::SeqCst);
    if script().crash_on_stop {
        std::process::abort();
    }
    // Plugins may call back once more from here.
    status("/stopping");
}

#[unsafe(no_mangle)]
pub extern "system" fn Finalize(number: i32) {
    assert_eq!(number, NUMBER);
    note("finalize");
}
