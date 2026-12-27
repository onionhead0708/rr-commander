// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What both mock plugins do, whatever their strings look like.

use std::{
    ffi::{CStr, c_char, c_void},
    io::Write as _,
    path::{Path, PathBuf},
    ptr,
    sync::{
        Mutex,
        atomic::{AtomicPtr, Ordering},
    },
    time::Duration,
};

use dc_plugins::abi::*;

#[path = "script.rs"]
mod script;
pub use script::{Act, Change, Changes, Entry, Script};

/// The app's callbacks, in the plugin's kind of strings.
pub trait Strings {
    fn progress(&self, size: i32) -> i32;
    /// The answer, and the path afterwards.
    fn volume(&self, path: &str, mode: i32) -> (i32, String);
}

pub struct Archive<S> {
    script: Script,
    listing: bool,
    position: usize,
    /// What is still to be written ([`Script::late`]).
    late: Vec<(usize, i32, Option<PathBuf>)>,
    pub strings: S,
}

impl<S: Strings> Archive<S> {
    /// Before the archive is closed.
    pub fn finish(&mut self) {
        self.script.late = false;
        for (position, operation, dest) in std::mem::take(&mut self.late) {
            self.position = position;
            if self.process(operation, dest.as_deref()) == E_EABORTED {
                return;
            }
        }
    }
}

static INFO: AtomicPtr<ExtensionStartupInfo> = AtomicPtr::new(ptr::null_mut());

#[allow(dead_code)] // the ANSI plugin has no extension API
pub fn set_info(info: *mut ExtensionStartupInfo) {
    INFO.store(info, Ordering::Relaxed);
}

/// The extension API, if the app offers it.
fn info() -> Option<&'static ExtensionStartupInfo> {
    // SAFETY: the app keeps the structure as long as the plugin.
    unsafe { INFO.load(Ordering::Relaxed).as_ref() }
}

/// Where the plugin may keep its settings.
pub fn config_dir() -> Option<PathBuf> {
    let set = CONFIG_DIR.lock().unwrap().clone();
    set.or_else(|| info().map(|info| text(&info.plugin_conf_dir).into()))
}

static CONFIG_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// For a plugin that is not told through the extension API.
#[allow(dead_code)]
pub fn set_config_dir(dir: &Path) {
    *CONFIG_DIR.lock().unwrap() = Some(dir.to_owned());
}

pub fn changes() -> Changes {
    config_dir()
        .and_then(|dir| std::fs::read(dir.join("change.json")).ok())
        .map_or_else(Changes::default, |json| {
            serde_json::from_slice(&json).unwrap()
        })
}

/// Writes down how it was called, for the tests.
fn log(line: String) {
    let path = config_dir().unwrap().join("calls");
    let mut file = std::fs::File::options()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(file, "{line}").unwrap();
}

/// A path in bytes: on Windows UTF-8, the helper's code page.
#[cfg(unix)]
pub fn os_path(bytes: &[u8]) -> PathBuf {
    let text: &std::ffi::OsStr = std::os::unix::ffi::OsStrExt::from_bytes(bytes);
    text.into()
}

#[cfg(windows)]
pub fn os_path(bytes: &[u8]) -> PathBuf {
    std::str::from_utf8(bytes).unwrap().into()
}

/// The script has times and modes of Unix. A plugin gives those of its
/// system.
#[cfg(unix)]
pub fn file_time(time: i32) -> i32 {
    time
}

#[cfg(unix)]
pub fn file_attr(attr: i32) -> i32 {
    attr
}

/// A DOS time, in local time.
#[cfg(windows)]
pub fn file_time(time: i32) -> i32 {
    if time == 0 {
        return 0;
    }
    let time = jiff::Timestamp::from_second(time.into())
        .unwrap()
        .to_zoned(jiff::tz::TimeZone::system());
    let date =
        (i32::from(time.year()) - 1980) << 9 | i32::from(time.month()) << 5 | i32::from(time.day());
    let clock = i32::from(time.hour()) << 11
        | i32::from(time.minute()) << 5
        | (i32::from(time.second()) / 2);
    date << 16 | clock
}

#[cfg(windows)]
pub fn file_attr(attr: i32) -> i32 {
    match attr & 0o170000 {
        0o040000 => 0x10,
        0o120000 => 0x400,
        _ if attr == 0x20 || attr == 0 => attr,
        _ => 0x20,
    }
}

#[cfg(windows)]
fn crash() -> ! {
    // SAFETY: ends the process as a wild pointer does.
    unsafe {
        std::arch::asm!("mov byte ptr [{0}], 0", in(reg) 0usize);
    }
    std::process::abort()
}

#[cfg(unix)]
fn crash() -> ! {
    // SAFETY: ends the process as a wild pointer would.
    unsafe {
        libc::signal(libc::SIGSEGV, libc::SIG_DFL);
        libc::raise(libc::SIGSEGV);
    }
    std::process::abort()
}

fn hang() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn text(array: &[u8]) -> String {
    let end = array.iter().position(|&b| b == 0).unwrap();
    String::from_utf8(array[..end].to_vec()).unwrap()
}

fn input(masked: bool, value: &str) -> Option<String> {
    let info = info()?;
    let mut buffer = [0 as c_char; 32];
    for (to, from) in buffer.iter_mut().zip(value.bytes()) {
        *to = from as c_char;
    }
    let ask = { info.input_box }.unwrap();
    // SAFETY: terminated strings, and the length of the buffer.
    unsafe {
        let ok = ask(
            c"Mock".as_ptr(),
            c"Password:".as_ptr(),
            masked.into(),
            buffer.as_mut_ptr(),
            buffer.len() as i32,
        );
        (ok != 0).then(|| CStr::from_ptr(buffer.as_ptr()).to_str().unwrap().to_owned())
    }
}

fn dialogs(info: &ExtensionStartupInfo) -> String {
    let mut out = [0 as c_char; 16];
    let null = ptr::null_mut::<c_void>();
    let data: *const c_void = c"object".as_ptr().cast();
    let name = c"x".as_ptr();
    // SAFETY: the arguments are valid for what the SDK documents.
    unsafe {
        let results = [
            { info.dialog_box_lfm }.unwrap()(data, 6, None) as isize,
            { info.dialog_box_lrs }.unwrap()(data, 6, None) as isize,
            { info.dialog_box_lfm_file }.unwrap()(name, None) as isize,
            { info.dialog_box_param }.unwrap()(data, 6, None, 0, null, null) as isize,
            { info.send_dlg_msg }.unwrap()(0, name, 1, 0, 0),
            { info.set_property }.unwrap()(0, name, name, null, 1),
            { info.get_property }.unwrap()(0, name, name, null, 1, 0),
            { info.create_component }.unwrap()(0, name, name, name, null) as isize,
        ];
        let len = { info.translate_string }.unwrap()(
            null,
            name,
            c"Original".as_ptr(),
            out.as_mut_ptr(),
            out.len() as i32,
        );
        let translated = CStr::from_ptr(out.as_ptr()).to_str().unwrap();
        format!("{results:?} {len} {translated}")
    }
}

impl<S: Strings> Archive<S> {
    /// Opens the script at `path`, or the error code.
    pub fn open(path: &Path, mode: i32, strings: S) -> Result<Box<Self>, i32> {
        let json = std::fs::read(path).map_err(|_| E_EOPEN)?;
        let mut script: Script = serde_json::from_slice(&json).map_err(|_| E_UNKNOWN_FORMAT)?;
        if script.open != 0 {
            return Err(script.open);
        }
        if script.locked && input(true, "").as_deref() != Some("secret") {
            return Err(E_EABORTED);
        }
        let listing = mode == PK_OM_LIST;
        let volume = path.with_extension("2");
        if script.split && !volume.exists() {
            // Its callbacks are not set yet when a real one is opened; it
            // asks in the first `ReadHeader`.
            script.entries.truncate(1);
        }
        if script.reverse && !listing {
            script.entries.reverse();
        }
        Ok(Box::new(Self {
            script,
            listing,
            position: 0,
            late: Vec::new(),
            strings,
        }))
    }

    /// The next entry, or the code.
    pub fn header(&self) -> Result<&Entry, i32> {
        if self.script.split && self.position == 1 && self.script.entries.len() == 1 {
            self.strings.volume("/vol/2", PK_VOL_ASK);
            return Err(E_EOPEN);
        }
        if self.listing && self.position == 1 {
            if self.script.crash_in_list {
                crash();
            }
            if self.script.hang_in_list {
                hang();
            }
        }
        self.script
            .entries
            .get(self.position)
            .ok_or(self.script.end.unwrap_or(E_END_ARCHIVE))
    }

    pub fn process(&mut self, operation: i32, dest: Option<&Path>) -> i32 {
        let Some(entry) = self.script.entries.get(self.position).cloned() else {
            return E_END_ARCHIVE;
        };
        self.position += 1;
        if operation == PK_SKIP {
            return E_SUCCESS;
        }
        if self.script.late {
            let dest = dest.map(Path::to_owned);
            self.late.push((self.position - 1, operation, dest));
            return E_SUCCESS;
        }
        let dest = dest.filter(|_| operation == PK_EXTRACT);
        let write = |data: &[u8]| match dest {
            Some(dest) if std::fs::write(dest, data).is_err() => E_ECREATE,
            _ => E_SUCCESS,
        };
        let half = || write(&entry.data[..entry.data.len() / 2]);
        match &entry.act {
            Act::Write => {
                for end in (0..=entry.data.len()).step_by(4) {
                    let start = end.saturating_sub(4);
                    if self.strings.progress((end - start) as i32) == 0 {
                        let _ = write(&entry.data[..end]);
                        return E_EABORTED;
                    }
                }
                write(&entry.data)
            }
            Act::Quiet => write(&entry.data),
            Act::Report(sizes) => {
                for size in sizes {
                    self.strings.progress(*size);
                }
                write(&entry.data)
            }
            Act::Fail(code) => {
                half();
                *code
            }
            Act::Crash => {
                half();
                crash()
            }
            Act::Exit(code) => {
                half();
                std::process::exit(*code)
            }
            Act::Hang => {
                half();
                hang()
            }
            Act::Endless => {
                half();
                while self.strings.progress(1) != 0 {
                    std::thread::sleep(Duration::from_millis(1));
                }
                // Leaves the partial file: the app has to clean up.
                E_EABORTED
            }
            Act::Nothing => E_SUCCESS,
            Act::Link(target) => match dest {
                Some(dest) if symlink(target, dest).is_err() => E_ECREATE,
                _ => E_SUCCESS,
            },
            Act::Print => {
                // Past the test harness' capture, as a C plugin would.
                let line = b"{\"closed\":null} printed by the plugin\n";
                // SAFETY: a valid buffer.
                unsafe { libc::write(1, line.as_ptr().cast(), line.len() as _) };
                println!("and once more");
                write(&entry.data)
            }
            Act::Input { masked } => match input(*masked, "start") {
                Some(text) => write(text.as_bytes()),
                None => E_EABORTED,
            },
            Act::Message(flags) => {
                let ask = { info().unwrap().message_box }.unwrap();
                // SAFETY: a terminated string; the caption may be null.
                let button = unsafe { ask(c"Go on?".as_ptr(), ptr::null(), *flags) };
                write(button.to_string().as_bytes())
            }
            Act::Choice => {
                let ask = { info().unwrap().msg_choice_box }.unwrap();
                let buttons = [c"One".as_ptr(), c"Two".as_ptr(), ptr::null()];
                // SAFETY: terminated strings in an array that ends with null.
                let button = unsafe {
                    ask(
                        c"Which?".as_ptr(),
                        c"Mock".as_ptr(),
                        buttons.as_ptr(),
                        0,
                        -1,
                    )
                };
                write(button.to_string().as_bytes())
            }
            Act::Volume => {
                self.strings.volume("/vol/notify", PK_VOL_NOTIFY);
                match self.strings.volume("/vol/2", PK_VOL_ASK) {
                    (0, _) => E_EABORTED,
                    (_, path) => write(path.as_bytes()),
                }
            }
            Act::Dialogs => write(dialogs(info().unwrap()).as_bytes()),
            Act::Info => {
                let info = info().unwrap();
                let text = format!(
                    "{}\n{}\n{}\n{}",
                    text(&info.plugin_dir),
                    text(&info.plugin_conf_dir),
                    { info.version_api },
                    { info.struct_size },
                );
                write(text.as_bytes())
            }
        }
    }
}

/// Changes the script at `path` with `work`, or does what `change.json` says
/// instead. `work` tells whether something was found.
fn change(
    path: &Path,
    strings: &impl Strings,
    changes: &Changes,
    work: impl FnOnce(&mut Script),
) -> i32 {
    let old = std::fs::read(path);
    let mut script: Script = match &old {
        Ok(json) => match serde_json::from_slice(json) {
            Ok(script) => script,
            Err(_) => return E_UNKNOWN_FORMAT,
        },
        Err(_) => Script::default(),
    };
    let others = script.entries.clone();
    let break_it = || {
        let old = old.unwrap_or_default();
        std::fs::write(path, &old[..old.len() / 2]).unwrap();
    };
    match &changes.act {
        Change::Fail(code) => {
            break_it();
            return *code;
        }
        Change::Told => {
            break_it();
            if let Some(info) = info() {
                // SAFETY: a terminated string; the caption may be null.
                unsafe { { info.message_box }.unwrap()(c"Go on?".as_ptr(), ptr::null(), 0x10) };
            }
            return E_HANDLED;
        }
        Change::Crash => {
            break_it();
            crash();
        }
        Change::CrashWithChild => {
            let dir = path.parent().unwrap();
            #[cfg(windows)]
            {
                let name = path.file_name().unwrap();
                let line = "for /L %i in (0,0,1) do @echo x>%random%.x";
                #[allow(clippy::zombie_processes)] // it outlives the plugin
                let child = std::process::Command::new("cmd")
                    .args(["/D", "/C", line])
                    .current_dir(dir)
                    .spawn()
                    .unwrap();
                while std::fs::read_dir(dir)
                    .unwrap()
                    .all(|f| f.unwrap().file_name() == name)
                {
                    std::thread::sleep(Duration::from_millis(1));
                }
                std::fs::write(dir.join("../child"), child.id().to_string()).unwrap();
                crash();
            }
            #[cfg(unix)]
            let script = "echo $$ > \"$0/../child\"; while :; do echo > \"$0/$(date +%N)\"; done";
            #[cfg(unix)]
            {
                #[allow(clippy::zombie_processes)] // it outlives the plugin
                std::process::Command::new("/bin/sh")
                    .args(["-c".as_ref(), script.as_ref(), dir.as_os_str()])
                    .spawn()
                    .unwrap();
                while !dir.join("../child").exists() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                crash();
            }
        }
        Change::Hang => {
            break_it();
            hang();
        }
        Change::Endless => {
            break_it();
            while strings.progress(1) != 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
            return E_EABORTED;
        }
        Change::Nothing => return E_SUCCESS,
        Change::Remove => {
            std::fs::remove_file(path).unwrap();
            return E_SUCCESS;
        }
        Change::Password if input(true, "").as_deref() != Some("secret") => return E_EABORTED,
        Change::Volume => {
            strings.volume("/vol/2", PK_VOL_ASK);
        }
        Change::Report(sizes) => {
            for size in sizes {
                strings.progress(*size);
            }
        }
        _ => {
            for entry in &script.entries {
                if strings.progress(entry.data.len() as i32) == 0 {
                    return E_EABORTED;
                }
            }
        }
    }
    work(&mut script);
    let entries = &mut script.entries;
    let is_other = |entry: &Entry| others.contains(entry);
    match &changes.act {
        Change::Lose => {
            let at = entries.iter().position(is_other).unwrap();
            entries.remove(at);
        }
        Change::Cut => {
            let entry = entries.iter_mut().rfind(|e| is_other(e)).unwrap();
            entry.data.pop();
        }
        Change::Half => {
            for entry in entries.iter_mut().filter(|e| !is_other(e)) {
                entry.data.truncate(entry.data.len() / 2);
            }
        }
        Change::Meddle => {
            let name = path.file_name().unwrap();
            let archive = path.parent().unwrap().parent().unwrap().join(name);
            std::fs::write(archive, "somebody else's").unwrap();
        }
        Change::Split => {
            script.split = true;
            std::fs::write(path.with_extension("2"), "").unwrap();
        }
        _ => {}
    }
    if script.entries.is_empty() && changes.remove_empty {
        std::fs::remove_file(path).unwrap();
        return E_SUCCESS;
    }
    // Written anew, as many plugins do.
    let _ = std::fs::remove_file(path);
    std::fs::write(path, serde_json::to_vec(&script).unwrap()).unwrap();
    E_SUCCESS
}

/// Names for the log.
fn show(names: &[Vec<u8>]) -> String {
    let names: Vec<_> = names.iter().map(|n| n.escape_ascii().to_string()).collect();
    format!("{names:?}")
}

pub fn pack(
    path: &Path,
    sub_path: Option<Vec<u8>>,
    source: &Path,
    names: &[Vec<u8>],
    flags: i32,
    strings: &impl Strings,
) -> i32 {
    let changes = changes();
    // With the system's separators; in the script it is always `/`.
    let slashes = |name: &Vec<u8>| -> Vec<u8> {
        assert!(!cfg!(windows) || !name.contains(&b'/'));
        let slash = |&b| if cfg!(windows) && b == b'\\' { b'/' } else { b };
        name.iter().map(slash).collect()
    };
    let names: Vec<Vec<u8>> = names.iter().map(slashes).collect();
    let names = &names[..];
    let sub_path = sub_path.as_ref().map(slashes);
    let sub = sub_path.as_ref().map(|s| s.escape_ascii().to_string());
    log(format!("pack {sub:?} {} {flags}", show(names)));
    assert!(
        (source.as_os_str().as_encoded_bytes()).ends_with(std::path::MAIN_SEPARATOR_STR.as_bytes())
    );
    change(path, strings, &changes, |script| {
        for name in names {
            let local = source.join(os_path(name));
            let metadata = std::fs::symlink_metadata(&local).unwrap();
            assert_eq!(metadata.is_dir(), name.ends_with(b"/"));
            if metadata.is_dir() && changes.no_dirs {
                continue;
            }
            let data = if metadata.is_file() {
                std::fs::read(&local).unwrap()
            } else {
                Vec::new()
            };
            let mut full = sub_path.clone().unwrap_or_default();
            if !full.is_empty() {
                full.push(b'/');
            }
            full.extend(name);
            if changes.no_names {
                full = b"data".to_vec();
            }
            script.entries.retain(|entry| entry.name != full);
            script.entries.push(Entry {
                name: full,
                attr: mode(&metadata),
                time: metadata
                    .modified()
                    .unwrap()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs() as i32,
                size: changes.no_sizes.then_some(-1),
                data,
                ..Entry::default()
            });
        }
    })
}

#[cfg(unix)]
fn symlink(target: &str, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn symlink(target: &str, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_file(target, link)
}

#[cfg(unix)]
fn mode(metadata: &std::fs::Metadata) -> i32 {
    std::os::unix::fs::MetadataExt::mode(metadata) as i32
}

#[cfg(windows)]
fn mode(metadata: &std::fs::Metadata) -> i32 {
    match (metadata.is_symlink(), metadata.is_dir()) {
        (true, _) => 0o120777,
        (_, true) => 0o040755,
        _ => 0o100644,
    }
}

/// Whether `name` matches `mask`, in which `*` stands for anything.
fn matches(name: &[u8], mask: &[u8]) -> bool {
    match mask.split_first() {
        None => name.is_empty(),
        Some((b'*', rest)) => (0..=name.len()).any(|at| matches(&name[at..], rest)),
        Some((first, rest)) => name.first() == Some(first) && matches(&name[1..], rest),
    }
}

pub fn delete(path: &Path, names: &[Vec<u8>], strings: &impl Strings) -> i32 {
    let changes = changes();
    log(format!("delete {}", show(names)));
    change(path, strings, &changes, |script| {
        for name in names {
            let dir = name
                .strip_suffix(b"*.*")
                .filter(|dir| dir.ends_with(b"/") || dir.ends_with(b"\\"));
            let hit = |entry: &Entry| {
                // The app leaves out a separator at the start.
                let own = entry.name.strip_prefix(b"/").unwrap_or(&entry.name);
                match dir {
                    Some(dir) => own.starts_with(dir) || own == &dir[..dir.len() - 1],
                    None if changes.wildcards => matches(own, name),
                    None => own == name,
                }
            };
            if changes.one_by_one {
                if let Some(at) = script.entries.iter().rposition(hit) {
                    script.entries.remove(at);
                }
            } else {
                script.entries.retain(|entry| !hit(entry));
            }
        }
    })
}
