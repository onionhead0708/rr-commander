// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Running an archiver (upstream `TExProcess`, `doublecmd/src/un_process.pas`):
//! its output is read line by line while it runs, on threads of their own,
//! so it never waits for us; a cancel kills it.

use std::{
    ffi::OsString,
    io::{self, Read},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc::{self, RecvTimeoutError},
    time::Duration,
};

use dc_core::host::{self, Lifetime};

use super::MultiArcError;

/// How often the wait looks whether it was cancelled.
const POLL: Duration = Duration::from_millis(20);
/// As much as is kept of the error output for a message.
const ERRORS_KEPT: usize = 4096;

/// Which output a line came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    /// Standard output.
    Out,
    /// Standard error.
    Err,
}

/// What the program sent.
enum Event {
    Lines(Stream, Vec<Vec<u8>>),
    /// It asks for a password.
    Query,
}

/// How a program ended.
#[derive(Debug)]
pub struct Finished {
    /// Its exit code; `None` if a signal ended it.
    pub code: Option<i32>,
    /// The end of what it wrote to standard error.
    pub errors: String,
}

/// One program to run.
pub struct Job<'a> {
    /// The addon, for messages and logs.
    pub addon: &'a str,
    /// The program and its arguments.
    pub args: &'a [OsString],
    /// The directory it runs in.
    pub cwd: &'a Path,
    /// `PasswordQuery`: if it writes this, it wants a password.
    pub password_query: &'a str,
    /// `Output`/`Debug`: log every line.
    pub log_output: bool,
    /// Gives the password when the program asks for one (written to its
    /// standard input with a line end); `None` from it cancels. Without
    /// it, a question ends the run with [`MultiArcError::PasswordNeeded`].
    pub answer: Option<&'a dyn Fn() -> Option<String>>,
}

/// Splits what `reader` gives into lines (without `\n` and `\r`); a line
/// that is still open and holds `query` is reported at once.
fn read_lines(
    mut reader: impl Read,
    stream: Stream,
    query: Vec<u8>,
    sender: mpsc::SyncSender<Event>,
) -> io::Result<()> {
    let mut buffer = vec![0u8; 64 * 1024];
    let mut open: Vec<u8> = Vec::new();
    let mut lines = Vec::new();
    let mut asked = false;
    let send = |lines: &mut Vec<Vec<u8>>| sender.send(Event::Lines(stream, std::mem::take(lines)));
    loop {
        let n = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        let holds =
            |text: &[u8]| !query.is_empty() && text.windows(query.len()).any(|w| w == query);
        let mut rest = &buffer[..n];
        // A question whose line ended in the same read (the program gave
        // up at once on a closed input) is still a question.
        let mut ended_query = false;
        while let Some(at) = rest.iter().position(|b| *b == b'\n') {
            open.extend_from_slice(&rest[..at]);
            if open.last() == Some(&b'\r') {
                open.pop();
            }
            ended_query |= !asked && holds(&open);
            lines.push(std::mem::take(&mut open));
            rest = &rest[at + 1..];
        }
        open.extend_from_slice(rest);
        // What one read gave is handed over at once.
        if !lines.is_empty() && send(&mut lines).is_err() {
            return Ok(());
        }
        if !asked && (ended_query || holds(&open)) {
            asked = true;
            if !lines.is_empty() && send(&mut lines).is_err() {
                return Ok(());
            }
            if sender.send(Event::Query).is_err() {
                return Ok(());
            }
        }
    }
    if !open.is_empty() {
        lines.push(open);
    }
    if !lines.is_empty() {
        let _ = send(&mut lines);
    }
    Ok(())
}

/// Ends the program, whatever happens: with what it started, unless it
/// ended by itself.
struct Running {
    child: std::process::Child,
    ended: bool,
    #[cfg(windows)]
    tree: Option<dc_core::windows::Tree>,
}

impl Drop for Running {
    fn drop(&mut self) {
        if self.ended {
            // What it started may go on.
            #[cfg(windows)]
            if let Some(tree) = self.tree.take() {
                tree.release();
            }
            return;
        }
        #[cfg(windows)]
        if let Some(tree) = &self.tree {
            tree.end();
        }
        #[cfg(unix)]
        if let Ok(pid) = i32::try_from(self.child.id()) {
            // SAFETY: kill(2) only sends a signal; the negative pid names
            // the process group the child leads (`process_group(0)`), which
            // cannot have been reused: the child has not been reaped.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Runs `job`, handing every line to `on_line`, until the program ends or
/// `cancelled` says so (then it is killed). Standard input is empty unless
/// the job can answer a password question.
pub fn run(
    job: &Job<'_>,
    cancelled: &dyn Fn() -> bool,
    on_line: &mut dyn FnMut(Stream, &[u8]),
) -> Result<Finished, MultiArcError> {
    let (program, args) = job
        .args
        .split_first()
        .ok_or_else(|| MultiArcError::NoCommand {
            addon: job.addon.to_owned(),
            what: "anything".into(),
        })?;
    let mut command = Command::new(program);
    command.args(args).current_dir(job.cwd);
    let mut command = host::command(command, Lifetime::Ours);
    command
        .stdin(if job.answer.is_some() && !job.password_query.is_empty() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Its own session, and with it a process group: a Ctrl+C in our terminal
    // is not for it (upstream `poNewProcessGroup`), and a program that asks
    // the terminal for a password finds none, instead of being stopped there
    // for ever.
    #[cfg(unix)]
    // SAFETY: `setsid` is safe to call between fork and exec; it changes only
    // the new process.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut command, || match libc::setsid() {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
    let child = command.spawn().map_err(|source| MultiArcError::Spawn {
        program: program.into(),
        source,
    })?;
    let mut child = Running {
        #[cfg(windows)]
        tree: dc_core::windows::Tree::of(&child),
        child,
        ended: false,
    };
    let mut input = child.child.stdin.take();
    let (Some(out), Some(err)) = (child.child.stdout.take(), child.child.stderr.take()) else {
        unreachable!("both are piped");
    };
    let (sender, events) = mpsc::sync_channel::<Event>(16);
    let query = job.password_query.as_bytes().to_vec();
    let spawn = |name: &str, reader: Box<dyn Read + Send>, stream| {
        let sender = sender.clone();
        let query = query.clone();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                if let Err(err) = read_lines(reader, stream, query, sender) {
                    tracing::debug!("archiver output: {err}");
                }
            })
            .map_err(MultiArcError::Io)
    };
    spawn("multiarc-out", Box::new(out), Stream::Out)?;
    spawn("multiarc-err", Box::new(err), Stream::Err)?;
    drop(sender);
    let mut errors: Vec<u8> = Vec::new();
    loop {
        if cancelled() {
            return Err(MultiArcError::Cancelled);
        }
        match events.recv_timeout(POLL) {
            Ok(Event::Lines(stream, lines)) => {
                #[cfg(windows)]
                let lines: Vec<Vec<u8>> = lines
                    .iter()
                    .map(|line| dc_core::windows::CodePage::Oem.text(line).into_bytes())
                    .collect();
                for line in &lines {
                    if job.log_output {
                        tracing::info!(addon = job.addon, "{}", String::from_utf8_lossy(line));
                    }
                    if stream == Stream::Err {
                        errors.extend_from_slice(line);
                        errors.push(b'\n');
                        if errors.len() > ERRORS_KEPT {
                            errors.drain(..errors.len() - ERRORS_KEPT);
                        }
                    }
                    on_line(stream, line);
                }
            }
            Ok(Event::Query) => {
                let (Some(answer), Some(stdin)) = (job.answer, input.as_mut()) else {
                    return Err(MultiArcError::PasswordNeeded {
                        addon: job.addon.to_owned(),
                    });
                };
                let Some(password) = answer() else {
                    return Err(MultiArcError::Cancelled);
                };
                // A program that stopped meanwhile cannot read it; its
                // exit code tells.
                let mut line = password.into_bytes();
                line.push(b'\n');
                if let Err(err) = std::io::Write::write_all(stdin, &line) {
                    tracing::debug!(addon = job.addon, "password not written: {err}");
                }
                drop(line);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let status = loop {
        if cancelled() {
            return Err(MultiArcError::Cancelled);
        }
        match child.child.try_wait().map_err(MultiArcError::Io)? {
            Some(status) => break status,
            None => std::thread::sleep(POLL),
        }
    };
    child.ended = true;
    let errors = String::from_utf8_lossy(&errors).trim().to_owned();
    tracing::debug!(addon = job.addon, code = ?status.code(), "archiver ended");
    Ok(Finished {
        code: status.code(),
        errors,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::Instant,
    };

    fn sh(script: &str) -> Vec<OsString> {
        ["/bin/sh", "-c", script].map(OsString::from).into()
    }

    fn job<'a>(args: &'a [OsString], query: &'a str) -> Job<'a> {
        Job {
            addon: "test",
            args,
            cwd: Path::new("/"),
            password_query: query,
            log_output: false,
            answer: None,
        }
    }

    #[test]
    fn megabytes_on_both_streams() {
        // ~6 MB on stdout and ~3 MB on stderr, interleaved: neither pipe may
        // fill up while we wait for the other.
        let args = sh("i=0; while [ $i -lt 3 ]; do \
             head -c 3000000 /dev/zero | tr '\\0' 'x' | fold -w 99; \
             head -c 1000000 /dev/zero | tr '\\0' 'e' | fold -w 99 >&2; \
             i=$((i+1)); done; printf '\\nlast'; exit 3");
        let (mut out, mut err, mut last) = (0usize, 0usize, Vec::new());
        let finished = run(
            &job(&args, ""),
            &|| false,
            &mut |stream, line| match stream {
                Stream::Out => {
                    out += line.len();
                    last = line.to_vec();
                }
                Stream::Err => err += line.len(),
            },
        )
        .unwrap();
        assert_eq!(finished.code, Some(3));
        assert_eq!(out, 9_000_000 + 4);
        assert_eq!(err, 3_000_000);
        assert_eq!(last, b"last");
        assert!(finished.errors.len() <= ERRORS_KEPT);
    }

    #[test]
    fn cancel_kills_it() {
        let args = sh("while :; do echo tick; sleep 0.01; done");
        let stop = Arc::new(AtomicBool::new(false));
        let timer = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(150));
                stop.store(true, Ordering::SeqCst);
            })
        };
        let started = Instant::now();
        let mut lines = 0;
        let result = run(
            &job(&args, ""),
            &|| stop.load(Ordering::SeqCst),
            &mut |_, _| lines += 1,
        );
        timer.join().unwrap();
        assert!(matches!(result, Err(MultiArcError::Cancelled)));
        assert!(lines > 0);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_silent_program_that_hangs_is_cancelled_too() {
        let args = sh("sleep 30");
        let started = Instant::now();
        let deadline = started + Duration::from_millis(100);
        let result = run(
            &job(&args, ""),
            &|| Instant::now() > deadline,
            &mut |_, _| {},
        );
        assert!(matches!(result, Err(MultiArcError::Cancelled)));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn password_questions_are_answered_on_standard_input() {
        let args = sh("printf 'Enter password:'; read pw; [ \"$pw\" = s3cret ] && echo ok");
        let asked = std::cell::Cell::new(0);
        let answer = || {
            asked.set(asked.get() + 1);
            Some("s3cret".to_owned())
        };
        let asking = Job {
            answer: Some(&answer),
            ..job(&args, "Enter password")
        };
        let mut lines = Vec::new();
        let finished = run(&asking, &|| false, &mut |_, line| lines.push(line.to_vec())).unwrap();
        assert_eq!(finished.code, Some(0));
        assert_eq!(asked.get(), 1);
        assert!(lines.iter().any(|l| l.ends_with(b"ok")), "{lines:?}");
        // No answer: cancelled, and the program does not stay.
        let start = Instant::now();
        let args = sh("printf 'Enter password:'; read pw; sleep 30");
        let refusing = Job {
            answer: Some(&|| None),
            ..job(&args, "Enter password")
        };
        let result = run(&refusing, &|| false, &mut |_, _| {});
        assert!(
            matches!(result, Err(MultiArcError::Cancelled)),
            "{result:?}"
        );
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn password_queries() {
        let args = sh("printf 'line\\nEnter password (will not be echoed):'; sleep 30");
        let started = Instant::now();
        let result = run(&job(&args, "Enter password"), &|| false, &mut |_, _| {});
        assert!(matches!(result, Err(MultiArcError::PasswordNeeded { .. })));
        assert!(started.elapsed() < Duration::from_secs(5));
        // 7-Zip on a closed input: the question and its give-up in one write.
        let args =
            sh("printf 'Enter password (will not be echoed):\nBreak signaled\n' >&2; exit 255");
        let result = run(&job(&args, "Enter password"), &|| false, &mut |_, _| {});
        assert!(
            matches!(result, Err(MultiArcError::PasswordNeeded { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn errors_and_missing_programs() {
        let args = sh("echo oops >&2; exit 2");
        let finished = run(&job(&args, ""), &|| false, &mut |_, _| {}).unwrap();
        assert_eq!(finished.code, Some(2));
        assert_eq!(finished.errors, "oops");
        let args = vec![OsString::from("/nonexistent/program")];
        let result = run(&job(&args, ""), &|| false, &mut |_, _| {});
        assert!(matches!(result, Err(MultiArcError::Spawn { .. })));
        // CR LF line ends.
        let args = sh("printf 'a\\r\\nb\\r\\n'");
        let mut lines = Vec::new();
        run(&job(&args, ""), &|| false, &mut |_, l| {
            lines.push(l.to_vec())
        })
        .unwrap();
        assert_eq!(lines, [b"a".to_vec(), b"b".to_vec()]);
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::time::Instant;

    fn job<'a>(args: &'a [OsString], query: &'a str) -> Job<'a> {
        Job {
            addon: "test",
            args,
            cwd: Path::new("C:\\"),
            password_query: query,
            log_output: false,
            answer: None,
        }
    }

    fn cmd(line: &str) -> Vec<OsString> {
        ["cmd", "/D", "/C", line].map(OsString::from).into()
    }

    #[test]
    fn output_and_errors() {
        let args = cmd("echo a& echo b& echo oops>&2& exit 3");
        let mut lines = Vec::new();
        let finished = run(&job(&args, ""), &|| false, &mut |stream, line| {
            if stream == Stream::Out {
                lines.push(line.to_vec());
            }
        })
        .unwrap();
        assert_eq!(lines, [b"a".to_vec(), b"b".to_vec()]);
        assert_eq!((finished.code, &*finished.errors), (Some(3), "oops"));
    }

    /// The program starts others, which hold the pipes as well.
    #[test]
    fn cancel_ends_all_of_it() {
        let args = cmd("for /L %i in (0,0,1) do @cmd /D /C echo tick");
        let start = Instant::now();
        let mut lines = 0;
        let result = run(
            &job(&args, ""),
            &|| start.elapsed() > Duration::from_millis(700),
            &mut |_, _| lines += 1,
        );
        assert!(matches!(result, Err(MultiArcError::Cancelled)));
        assert!(lines > 0);
        assert!(start.elapsed() < Duration::from_secs(10));
    }
}
