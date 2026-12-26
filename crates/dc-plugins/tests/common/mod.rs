// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What the integration tests share.
#![allow(dead_code)] // not every test binary uses everything

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, SystemTime},
};

use dc_core::{
    Control,
    ask::{Answer, Asker, Question},
    operation::{OpContext, OpError, OpOutcome, Operation, OperationEvent, Progress},
};
use dc_plugins::WcxPlugin;

/// `cargo test` builds the examples into `examples` of the profile's
/// directory. The test programs are in its `deps`, or with newer versions of
/// Cargo deeper, in `build/<package>/<hash>/out`.
/// Libraries are asked for by their name on Linux.
pub fn example(name: &str) -> PathBuf {
    #[cfg(windows)]
    let name = &match name.strip_suffix(".so") {
        Some(library) => format!("{}.dll", library.trim_start_matches("lib")),
        None => format!("{name}.exe"),
    };
    let program = std::env::current_exe().unwrap();
    program
        .ancestors()
        .skip(1)
        .map(|dir| dir.join("examples").join(name))
        .find(|path| path.exists())
        .unwrap_or_else(|| {
            panic!(
                "{name} is missing above {}: run `cargo build -p dc-plugins --examples`",
                program.display()
            )
        })
}

pub fn helper() -> PathBuf {
    example("plugin_helper")
}

pub fn ansi_plugin() -> PathBuf {
    example("libmock_wcx_ansi.so")
}

pub fn wide_plugin() -> PathBuf {
    example("libmock_wcx_wide.so")
}

/// `path` with the test helper and settings in `config`.
pub fn plugin(path: PathBuf, config: &Path) -> WcxPlugin {
    WcxPlugin::new(path, config.to_owned()).with_helper(helper())
}

pub fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

/// Runs `op`; the questions get the answers of `asker`. Also gives all
/// progress reports.
pub fn run_with(
    op: &mut dyn Operation,
    control: &Control,
    asker: Box<dyn Asker>,
) -> (Result<OpOutcome, OpError>, Vec<Progress>) {
    let (result, progress) = run_phases(op, control, asker);
    assert!(progress.is_sorted_by_key(|p| p.done_bytes), "goes back");
    (result, progress)
}

/// The same for an operation of several parts that each start from zero,
/// such as a move.
pub fn run_phases(
    op: &mut dyn Operation,
    control: &Control,
    asker: Box<dyn Asker>,
) -> (Result<OpOutcome, OpError>, Vec<Progress>) {
    let (sender, events) = mpsc::channel();
    let mut ctx = OpContext::new(
        control.clone(),
        asker,
        Some(Box::new(move |event| {
            let _ = sender.send(event);
        })),
    );
    let result = op.run(&mut ctx);
    drop(ctx);
    let progress: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            OperationEvent::Progress(progress) => Some(progress),
            _ => None,
        })
        .collect();
    for p in &progress {
        assert!(p.done_bytes <= p.total_bytes, "{p:?}");
        assert!(p.current_done_bytes <= p.current_total_bytes, "{p:?}");
        assert!(p.done_files <= p.total_files, "{p:?}");
    }
    (result, progress)
}

/// Runs `op`, which must not ask anything.
pub fn run(op: &mut dyn Operation) -> Result<OpOutcome, OpError> {
    let asker = |question: &Question| -> Answer { panic!("unexpected: {question:?}") };
    run_with(op, &Control::new(), Box::new(asker)).0
}

/// An asker that gives `answer` and keeps the questions.
pub fn recorder(answer: dc_core::ask::Choice) -> (Box<dyn Asker>, Arc<Mutex<Vec<Question>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let record = asked.clone();
    let asker = move |question: &Question| {
        record.lock().unwrap().push(question.clone());
        Answer::from(answer)
    };
    (Box::new(asker), asked)
}

/// A link to a file or directory; what it points to may be missing.
pub fn symlink(target: impl AsRef<Path>, link: impl AsRef<Path>) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    {
        // Windows has two kinds, and wants its own separators.
        let (target, link) = (target.as_ref(), link.as_ref());
        let target: PathBuf = target.components().collect();
        if link.parent().unwrap().join(&target).is_dir() {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        }
    }
}

/// Whether links can be made here. Wine says that it made one, and did not;
/// Windows allows them only to administrators and developers.
pub fn has_links() -> bool {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("link");
    let works = symlink("x", &link).is_ok() && std::fs::symlink_metadata(&link).is_ok();
    if !works {
        println!("skipped: no links here");
    }
    works
}

/// The permissions of `path`; on Windows there are none, so whatever is
/// `expected`.
pub fn mode(path: impl AsRef<Path>, expected: u32) -> u32 {
    let metadata = std::fs::metadata(path).unwrap();
    #[cfg(unix)]
    {
        let _ = expected;
        std::os::unix::fs::MetadataExt::mode(&metadata) & 0o7777
    }
    #[cfg(windows)]
    {
        let _ = metadata;
        expected
    }
}

/// Sets when a file or a directory was changed.
pub fn set_time(path: impl AsRef<Path>, time: SystemTime) {
    let mut options = std::fs::File::options();
    options.read(true);
    #[cfg(windows)]
    {
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        options.write(true);
        // Or a directory cannot be opened.
        std::os::windows::fs::OpenOptionsExt::custom_flags(
            &mut options,
            FILE_FLAG_BACKUP_SEMANTICS,
        );
    }
    options.open(path).unwrap().set_modified(time).unwrap();
}

/// Nothing on Windows.
pub fn set_mode(path: impl AsRef<Path>, mode: u32) {
    #[cfg(unix)]
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode)).unwrap();
    #[cfg(windows)]
    let _ = (path, mode);
}

/// `text` with the names of the mock plugins as this system has them.
pub fn named(text: &str) -> String {
    if !cfg!(windows) {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("libmock_") {
        let end = at + rest[at..].find(".so").unwrap();
        out.push_str(&rest[..at]);
        out.push_str(&rest[at + 3..end]);
        out.push_str(".dll");
        rest = &rest[end + 3..];
    }
    out + rest
}

/// Children of this process, zombies included.
#[cfg(target_os = "linux")]
pub fn children() -> usize {
    let own = std::process::id().to_string();
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|dir| std::fs::read_to_string(dir.path().join("stat")).ok())
        .filter(|stat| {
            // pid (name) state ppid …
            stat.rsplit_once(") ")
                .and_then(|(_, rest)| rest.split(' ').nth(1))
                == Some(&own)
        })
        .count()
}

/// Whether there is a process `id` that nobody has reaped yet.
#[cfg(unix)]
pub fn is_running(id: &str) -> bool {
    std::fs::read_to_string(format!("/proc/{id}/stat")).is_ok_and(|stat| !stat.contains(") Z"))
}

#[cfg(windows)]
pub fn is_running(id: &str) -> bool {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, WAIT_TIMEOUT},
        System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    };
    // SAFETY: plain system calls; the handle is closed.
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, id.parse().unwrap());
        let runs = !process.is_null() && WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
        if !process.is_null() {
            CloseHandle(process);
        }
        runs
    }
}
