// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What the two mock file system plugins share. Their files are those in
//! `root` in the configuration directory; every call goes into `calls` there.

use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    thread,
    time::Duration,
};

use dc_plugins::wfx::abi::*;

#[path = "script.rs"]
mod script;
pub use script::{Act, Script};

#[path = "content.rs"]
pub mod content;

/// The app's callbacks.
pub trait App: Send + Sync {
    /// Whether to stop.
    fn progress(&self, percent: i32) -> bool;
    fn log(&self, kind: i32, text: &str);
    /// The result and the text afterwards.
    fn request(&self, kind: i32, title: &str, text: &str, value: &str, max: i32) -> (i32, String);
    fn crypt(&self, mode: i32, name: &str, password: &str, max: i32) -> (i32, String);
}

static APP: OnceLock<Box<dyn App>> = OnceLock::new();
static CONFIG: OnceLock<PathBuf> = OnceLock::new();
static CALLS: Mutex<()> = Mutex::new(());

pub fn init(app: Box<dyn App>) {
    note("init");
    let _ = APP.set(app);
}

/// # Safety
/// `params` must be what `FsSetDefaultParams` gets.
pub unsafe fn set_default_params(params: *mut std::ffi::c_void) {
    // As a Free Pascal plugin would, the whole structure.
    // SAFETY: by the caller.
    let params = unsafe { params.cast::<DefaultParams<MAX_PATH_PASCAL>>().read() };
    assert_eq!(params.size, 4108);
    assert_eq!((params.version_high, params.version_low), (2, 0));
    let ini = &params.default_ini_name;
    let len = ini.iter().position(|&b| b == 0).unwrap();
    let ini = Path::new(std::str::from_utf8(&ini[..len]).unwrap());
    assert_eq!(ini.file_name().unwrap(), "wfx.ini");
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
    let mut file = fs::File::options()
        .append(true)
        .create(true)
        .open(config().join("calls"))
        .unwrap();
    writeln!(file, "{line}").unwrap();
}

/// Remote paths have the system's separator (`wire_path`, checked in
/// [`find`]); in the calls and the script it is always `/`.
fn slashes(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    }
}

/// Of a path in either way.
fn real(path: &str) -> PathBuf {
    let path = path.replace(std::path::MAIN_SEPARATOR, "/");
    assert!(path.starts_with('/'), "{path}");
    config().join("root").join(path.trim_start_matches('/'))
}

fn app() -> &'static dyn App {
    &**APP.get().expect("initialized first")
}

fn foreign() {
    app().log(MSGTYPE_DETAILS, "from a thread");
    let stop = app().progress(1);
    let (asked, _) = app().request(RT_OTHER, "t", "thread?", "", 100);
    let (crypt, _) = app().crypt(FS_CRYPT_LOAD_PASSWORD, "x", "", 100);
    note(&format!(
        "thread: stop {stop}, asked {asked}, crypt {crypt}"
    ));
}

/// Notes the call and does what the script says. `Err` is what to return.
fn begin(call: &str, path: &str) -> Result<bool, i32> {
    let path = slashes(path);
    note(&format!("{call} {path}"));
    let mut short = false;
    let acts = script().acts.remove(&format!("{call} {path}"));
    for act in acts.unwrap_or_default() {
        match act {
            Act::Crash => std::process::abort(),
            Act::CrashLater => {
                thread::spawn(|| {
                    thread::sleep(Duration::from_millis(100));
                    std::process::abort();
                });
            }
            Act::Hang => {
                while !app().progress(10) {
                    thread::sleep(Duration::from_millis(5));
                }
                return Err(FS_FILE_USERABORT);
            }
            Act::Endless => loop {
                thread::sleep(Duration::from_secs(1));
            },
            Act::UntilStop => content::wait_for_stop(),
            Act::Busy(ms) => thread::sleep(Duration::from_millis(ms)),
            Act::Spawn => {
                let mut command =
                    std::process::Command::new(if cfg!(windows) { "cmd" } else { "sleep" });
                if cfg!(windows) {
                    command.args(["/D", "/C", "for /L %i in (0,0,1) do @rem"]);
                } else {
                    command.arg("600");
                }
                let child = command.spawn();
                note(&format!("spawned {}", child.unwrap().id()));
            }
            Act::Code(code) => return Err(code),
            Act::Nothing => return Err(FS_FILE_OK),
            Act::Short => short = true,
            Act::Log(kind, text) => app().log(kind, &text),
            Act::Request {
                kind,
                text,
                value,
                max,
            } => {
                let (done, text) = app().request(kind, "Title", &text, &value, max);
                note(&format!("answer {done} {text}"));
            }
            Act::Crypt {
                mode,
                name,
                password,
                max,
            } => {
                let (code, text) = app().crypt(mode, &name, &password, max);
                note(&format!("crypt {code} {text}"));
            }
            Act::Foreign { after: false } => thread::spawn(foreign).join().unwrap(),
            Act::Foreign { after: true } => {
                thread::spawn(|| {
                    thread::sleep(Duration::from_millis(100));
                    foreign();
                });
            }
        }
    }
    Ok(short)
}

pub struct Entry {
    pub name: String,
    pub attr: u32,
    pub mode: u32,
    pub size: i64,
    pub modified: u64,
}

pub struct Find {
    entries: std::vec::IntoIter<Entry>,
    pub pascal: bool,
}

impl Find {
    pub fn next(&mut self) -> Option<Entry> {
        self.entries.next()
    }
}

/// `FILETIME`: 100 ns steps since 1601.
pub fn file_time(meta: &fs::Metadata) -> u64 {
    let time = meta
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH);
    time.unwrap().as_nanos() as u64 / 100 + 11_644_473_600 * 10_000_000
}

#[cfg(unix)]
fn mode(meta: &fs::Metadata) -> u32 {
    std::os::unix::fs::MetadataExt::mode(meta)
}

#[cfg(windows)]
fn mode(meta: &fs::Metadata) -> u32 {
    match (meta.is_symlink(), meta.is_dir()) {
        (true, _) => 0o120777,
        (_, true) => 0o040700,
        _ => 0o100644,
    }
}

fn entry(script: &Script, path: &Path, name: String) -> Entry {
    let meta = fs::symlink_metadata(path).unwrap();
    let mut attr = 0;
    if fs::metadata(path).is_ok_and(|m| m.is_dir()) {
        attr |= FILE_ATTRIBUTE_DIRECTORY;
    }
    // With Unix modes it means a link to a directory.
    if meta.is_symlink() && (script.plain || attr != 0) {
        attr |= FILE_ATTRIBUTE_REPARSE_POINT;
    }
    if !script.plain {
        attr |= FILE_ATTRIBUTE_UNIX_MODE;
    }
    Entry {
        size: script
            .sizes
            .get(&name)
            .copied()
            .unwrap_or(meta.len() as i64),
        name,
        attr,
        mode: mode(&meta),
        modified: file_time(&meta),
    }
}

/// `None` if there is nothing: not a directory, or an empty one.
pub fn find(path: &str) -> Option<Find> {
    assert!(!cfg!(windows) || !path.contains('/'), "{path}");
    begin("list", path).ok()?;
    let script = script();
    let mut entries = Vec::new();
    for found in fs::read_dir(real(path)).ok()? {
        let found = found.unwrap();
        let name = found.file_name().into_string().unwrap();
        entries.push(entry(&script, &found.path(), name));
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let more = (0..script.many).map(|n| n.to_string());
    for name in script.names.iter().cloned().chain(more) {
        entries.push(Entry {
            name,
            attr: 0,
            mode: 0,
            size: 0,
            modified: NO_TIME,
        });
    }
    (!entries.is_empty()).then(|| Find {
        entries: entries.into_iter(),
        pascal: script.pascal,
    })
}

/// After the last entry of `path`.
pub fn find_end(path: &str) {
    let _ = begin("list-end", path);
}

/// Copies with a few callbacks.
fn copy(from: &Path, to: &Path, short: bool) -> i32 {
    let Ok(data) = fs::read(from) else {
        return FS_FILE_NOTFOUND;
    };
    for percent in [0, 50, 100] {
        if app().progress(percent) {
            return FS_FILE_USERABORT;
        }
    }
    let len = if short { data.len() / 2 } else { data.len() };
    match fs::write(to, &data[..len]) {
        Ok(()) => FS_FILE_OK,
        Err(_) => FS_FILE_WRITEERROR,
    }
}

fn is_there(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

pub fn get(remote: &str, local: &str, flags: i32, info: &RemoteInfo) -> i32 {
    note(&format!("get-info {flags} {} {}", info.size_low, info.attr));
    let dir = Path::new(local).parent().unwrap();
    let mode = mode(&fs::metadata(dir).unwrap()) & 0o777;
    note(&format!("get-dir {mode:o}"));
    match begin("get", remote) {
        Err(code) => code,
        Ok(_) if is_there(Path::new(local)) => FS_FILE_EXISTS,
        Ok(short) => copy(&real(remote), Path::new(local), short),
    }
}

pub fn put(local: &str, remote: &str, flags: i32) -> i32 {
    note(&format!("put-flags {flags}"));
    match begin("put", remote) {
        Err(code) => code,
        Ok(_) if script().taken => FS_FILE_EXISTS,
        Ok(_) if flags & FS_COPYFLAGS_OVERWRITE == 0 && is_there(&real(remote)) => FS_FILE_EXISTS,
        Ok(short) => copy(Path::new(local), &real(remote), short),
    }
}

pub fn ren_mov(from: &str, to: &str, move_: i32, overwrite: i32) -> i32 {
    note(&format!("renmov-to {} {move_} {overwrite}", slashes(to)));
    match begin("renmov", from) {
        Err(code) => return code,
        Ok(_) if overwrite == 0 && is_there(&real(to)) => return FS_FILE_EXISTS,
        _ => {}
    }
    let done = if move_ != 0 {
        fs::rename(real(from), real(to)).is_ok()
    } else {
        fs::copy(real(from), real(to)).is_ok()
    };
    if done { FS_FILE_OK } else { FS_FILE_WRITEERROR }
}

fn done(call: &str, path: &str, work: impl FnOnce(&Path) -> std::io::Result<()>) -> i32 {
    match begin(call, path) {
        // What `FS_FILE_*` is for the others: 0 means it worked.
        Err(code) => (code == FS_FILE_OK).into(),
        Ok(_) => work(&real(path)).is_ok().into(),
    }
}

pub fn delete(path: &str) -> i32 {
    done("delete", path, |path| {
        // For Windows a link to a folder is a kind of folder.
        if cfg!(windows) && path.is_symlink() && path.is_dir() {
            fs::remove_dir(path)
        } else {
            fs::remove_file(path)
        }
    })
}

pub fn remove_dir(path: &str) -> i32 {
    // Like the worst of them: with everything in it.
    done("rmdir", path, |path| fs::remove_dir_all(path))
}

pub fn make_dir(path: &str) -> i32 {
    done("mkdir", path, |path| fs::create_dir(path))
}

pub fn disconnect(path: &str) -> i32 {
    done("disconnect", path, |_| Ok(()))
}

/// The time in seconds since 1970.
pub fn set_time(path: &str, modified: FileTime) -> i32 {
    let secs = (modified.value() / 10_000_000).saturating_sub(11_644_473_600);
    done("settime", path, |path| {
        let time = std::time::UNIX_EPOCH + Duration::from_secs(secs);
        // Windows wants it open for writing.
        let file = fs::File::options()
            .read(true)
            .write(cfg!(windows))
            .open(path)?;
        file.set_modified(time)
    })
}

pub fn status(path: &str, end: i32, operation: i32) {
    let end = if end == FS_STATUS_START {
        "start"
    } else {
        "end"
    };
    let _ = begin(&format!("{end}-{operation}"), path);
}

/// The result, and the path if it is another one.
pub fn execute(path: &str, verb: &str) -> (i32, Option<String>) {
    note(&format!("verb {verb}"));
    match begin("execute", path) {
        Err(FS_EXEC_SYMLINK) => (FS_EXEC_SYMLINK, Some(script().go_to)),
        Err(code) => (code, None),
        Ok(_) => (FS_EXEC_OK, None),
    }
}

pub fn local_name(path: &str) -> Option<String> {
    let _ = begin("localname", path);
    let path = real(path);
    (script().local_names && path.exists()).then(|| path.into_os_string().into_string().unwrap())
}

pub fn links_to_local() -> i32 {
    script().links_to_local.into()
}
