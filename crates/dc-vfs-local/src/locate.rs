// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Finds files in the database of `plocate` or `locate` (ADR-000073).
//!
//! In place of upstream's plugin `dsxlocate`
//! (`doublecmd/plugins/dsx/DSXLocate`), which blocks for ever on more output
//! than a pipe holds, and gives `plocate` two patterns of which it wants
//! both to match. The output is read here while the program runs.

use std::{
    ffi::{OsStr, OsString},
    io::{self, BufRead as _, BufReader, Read as _},
    os::unix::ffi::{OsStrExt as _, OsStringExt as _},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, RecvTimeoutError},
    time::Duration,
};

use dc_core::Control;

use crate::search::{FileIndex, IndexEvent, IndexQuery};

/// In the order they are tried.
const PROGRAMS: [&str; 2] = ["plocate", "locate"];
/// How often a wait looks whether the search was cancelled.
const POLL: Duration = Duration::from_millis(25);
/// Files reported together.
const BATCH: usize = 256;
/// Batches that may wait before the program has to.
const BATCHES: usize = 16;
/// As much as is kept of an error message.
const MESSAGE_LEN: u64 = 4096;

/// The locate database. It finds rather too much: its patterns apply to
/// whole paths, so what it finds has to be checked, as
/// [`crate::search::Searcher::run_index`] does on request.
#[derive(Clone, Debug)]
pub struct Locate {
    programs: Vec<PathBuf>,
}

impl Default for Locate {
    fn default() -> Self {
        Self {
            programs: PROGRAMS.map(PathBuf::from).into(),
        }
    }
}

/// Ends the program, whatever happens.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        // Fails if it has ended.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// One pattern for everything below `query.start` that may fit the mask:
/// `*` also stands for slashes there, and `plocate` wants all of several
/// patterns to match.
fn pattern(query: &IndexQuery) -> OsString {
    let mut pattern: Vec<u8> = (query.start.as_os_str().as_bytes().iter())
        .map(|byte| match byte {
            b'*' | b'?' | b'[' | b']' | b'\\' => b'?',
            byte => *byte,
        })
        .collect();
    while pattern.last() == Some(&b'/') {
        pattern.pop();
    }
    pattern.extend(b"/*");
    for c in query.mask.chars() {
        match c {
            '[' | ']' | '\\' => pattern.push(b'?'),
            // Upper and lower case may depend on the locale.
            c if !c.is_ascii() => pattern.push(b'*'),
            c => pattern.push(c as u8),
        }
    }
    OsString::from_vec(pattern)
}

impl Locate {
    /// Uses `program` instead of those on the `PATH`.
    pub fn with_program(program: PathBuf) -> Self {
        Self {
            programs: vec![program],
        }
    }

    fn start(&self, pattern: &OsStr) -> Result<(Running, &Path), String> {
        for program in &self.programs {
            let mut command = Command::new(program);
            command.args(["-0", "-i", "--"]).arg(pattern);
            let child = dc_core::host::command(command, dc_core::host::Lifetime::Ours)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn();
            match child {
                Ok(child) => return Ok((Running(child), program)),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(format!("{}: {err}", program.display())),
            }
        }
        Err("plocate is not installed (nor locate)".into())
    }
}

impl FileIndex for Locate {
    fn find(
        &self,
        query: &IndexQuery,
        control: &Control,
        on_event: &mut dyn FnMut(IndexEvent) -> bool,
    ) -> Result<(), String> {
        let (mut child, program) = self.start(&pattern(query))?;
        let name = program.file_name().unwrap_or_default().to_string_lossy();
        let failed = |err: io::Error| format!("{name}: {err}");
        let (Some(output), Some(errors)) = (child.0.stdout.take(), child.0.stderr.take()) else {
            unreachable!("both are piped");
        };
        // Both are read on threads of their own: the program must not wait
        // for us, nor we for it after a cancel. They end with the pipes, or
        // when nobody listens any more.
        let (sender, batches) = mpsc::sync_channel::<io::Result<Vec<PathBuf>>>(BATCHES);
        let thread = |name: &str| std::thread::Builder::new().name(name.into());
        thread("locate-output")
            .spawn(move || {
                let mut files = Vec::new();
                for file in BufReader::new(output).split(0) {
                    let file = match file {
                        Ok(file) => PathBuf::from(OsString::from_vec(file)),
                        Err(err) => {
                            let _ = sender.send(Err(err));
                            return;
                        }
                    };
                    files.push(file);
                    if files.len() >= BATCH && sender.send(Ok(std::mem::take(&mut files))).is_err()
                    {
                        return;
                    }
                }
                let _ = sender.send(Ok(files));
            })
            .map_err(failed)?;
        let (sender, message) = mpsc::channel();
        thread("locate-errors")
            .spawn(move || {
                let mut errors = errors;
                let mut text = Vec::new();
                let _ = errors.by_ref().take(MESSAGE_LEN).read_to_end(&mut text);
                let _ = sender.send(text);
                let _ = io::copy(&mut errors, &mut io::sink());
            })
            .map_err(failed)?;

        let mut found = false;
        loop {
            // Cancelled: the caller knows.
            if control.is_cancelled() {
                return Ok(());
            }
            match batches.recv_timeout(POLL) {
                Ok(Ok(files)) => {
                    found |= !files.is_empty();
                    if !on_event(IndexEvent::Files(files)) {
                        return Ok(());
                    }
                }
                Ok(Err(err)) => return Err(failed(err)),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        let status = loop {
            if control.is_cancelled() {
                return Ok(());
            }
            match child.0.try_wait().map_err(failed)? {
                Some(status) => break status,
                None => std::thread::sleep(POLL),
            }
        };
        let message = message.recv_timeout(Duration::from_secs(1));
        let message = String::from_utf8_lossy(&message.unwrap_or_default())
            .trim()
            .to_owned();
        if !message.is_empty() {
            tracing::debug!("{name}: {message}");
        }
        // "Nothing found" is status 1 too, but without a message.
        match status.code() {
            Some(0) => Ok(()),
            Some(1) if found || message.is_empty() => Ok(()),
            _ if message.is_empty() => Err(format!("{name} failed ({status})")),
            _ => Err(message),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::search::{SearchEvent, SearchQuery, Searcher};

    fn query(start: &str, mask: &str) -> IndexQuery {
        IndexQuery {
            start: start.into(),
            mask: mask.into(),
            ..IndexQuery::default()
        }
    }

    /// A stand-in for the program, in shell. Another process writes it: were
    /// it open for writing here, a process started by another test meanwhile
    /// would inherit that and running it fail with "Text file busy".
    fn program(dir: &Path, script: &str) -> Locate {
        let path = dir.join("locate");
        let status = Command::new("/bin/sh")
            .args(["-c", r#"printf '%s' "$2" > "$1" && chmod 755 "$1""#, "sh"])
            .arg(&path)
            .arg(format!("#!/bin/sh\n{script}\n"))
            .status();
        assert!(status.unwrap().success());
        Locate::with_program(path)
    }

    fn find(locate: &Locate) -> Result<usize, String> {
        let mut count = 0;
        locate.find(&query("/s", "*"), &Control::new(), &mut |event| {
            if let IndexEvent::Files(files) = event {
                count += files.len();
            }
            true
        })?;
        Ok(count)
    }

    #[test]
    fn one_pattern_for_all_below() {
        assert_eq!(pattern(&query("/a b", "*.txt")), "/a b/**.txt");
        assert_eq!(pattern(&query("/", "x?")), "/*x?");
        assert_eq!(pattern(&query("/a[1]*\\", "B[ä]")), "/a?1???/*B?*?");
    }

    #[test]
    fn more_than_a_pipe_holds() {
        let dir = tempfile::tempdir().unwrap();
        // 2 MB of names, and as much of complaints.
        let script = "i=0; while [ $i -lt 20000 ]; do\n\
                      printf '/s/%0100d\\0' $i; printf '%0100d' $i >&2; i=$((i+1)); done";
        assert_eq!(find(&program(dir.path(), script)), Ok(20_000));
    }

    #[test]
    fn failures_and_nothing_found() {
        let dir = tempfile::tempdir().unwrap();
        let run = |script: &str| find(&program(dir.path(), script));
        assert_eq!(run("exit 1"), Ok(0));
        assert_eq!(run("printf '/s/a\\0'; echo old >&2; exit 1"), Ok(1));
        assert_eq!(
            run("echo no database >&2; exit 1"),
            Err("no database".into())
        );
        assert!(run("exit 3").unwrap_err().contains("locate failed"));
        let none = Locate::with_program(dir.path().join("none"));
        assert!(find(&none).unwrap_err().contains("not installed"));
    }

    #[test]
    fn it_ends_when_no_more_is_wanted() {
        let dir = tempfile::tempdir().unwrap();
        let start = Instant::now();
        // Still writing, and silent.
        for script in ["exec yes", "exec sleep 60"] {
            let locate = program(dir.path(), script);
            let control = Control::new();
            let cancel = control.clone();
            let timer = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                cancel.cancel();
            });
            let result = locate.find(&query("/s", "*"), &control, &mut |_| true);
            assert_eq!(result, Ok(()));
            timer.join().unwrap();
        }
        let locate = program(dir.path(), "while :; do printf '/s/a\\0'; done");
        let mut calls = 0;
        let result = locate.find(&query("/s", "*"), &Control::new(), &mut |_| {
            calls += 1;
            false
        });
        assert_eq!((result, calls), (Ok(()), 1));
        assert!(start.elapsed() < Duration::from_secs(20));
    }

    /// With a real `plocate`: `DBLCMDR_TEST_LOCATE` is a program that asks a
    /// database of `DBLCMDR_TEST_TREE`.
    #[test]
    #[ignore = "needs plocate and a database"]
    fn real_locate() {
        let var = |name: &str| PathBuf::from(std::env::var_os(name).unwrap());
        let locate = Locate::with_program(var("DBLCMDR_TEST_LOCATE"));
        for masks in ["*", "*.RS;*.toml", "mod.rs", "*[*", "*ä*"] {
            let searcher = Searcher::new(SearchQuery {
                start: var("DBLCMDR_TEST_TREE"),
                masks: masks.into(),
                ..SearchQuery::default()
            })
            .unwrap();
            let names = |found: &mut Vec<PathBuf>, event| {
                if let SearchEvent::Found { path, .. } = event {
                    found.push(path);
                }
            };
            let (mut walked, mut located) = (Vec::new(), Vec::new());
            let control = Control::new();
            searcher
                .run(&control, &mut |event| names(&mut walked, event))
                .unwrap();
            searcher
                .run_index(&locate, true, &control, &mut |event| {
                    names(&mut located, event)
                })
                .unwrap();
            walked.sort();
            located.sort();
            println!("{masks}: {} files", walked.len());
            assert!(walked == located, "{masks}: {}", located.len());
        }
    }
}
