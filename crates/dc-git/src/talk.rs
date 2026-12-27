// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Running a git that may take long: it tells how far it is, and can be
//! stopped.

use std::{
    io::Read,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, RecvTimeoutError},
    time::{Duration, Instant},
};

use dc_core::host::{self, Lifetime};

use crate::{
    commit::plain,
    run::{Git, GitError},
};

/// How often the wait looks whether it was stopped.
const POLL: Duration = Duration::from_millis(50);
/// A helper that stays (a cache of passwords) keeps the output open.
const DRAIN: Duration = Duration::from_millis(500);
/// The time git gets to remove its lock files when it is stopped.
#[cfg(unix)]
const MERCY: Duration = Duration::from_secs(2);

/// How the caller follows it.
pub struct Talk<'a> {
    pub stopped: &'a dyn Fn() -> bool,
    /// Gets each line, and how many percent it says are done.
    pub said: &'a mut dyn FnMut(&str, Option<u8>),
}

/// What git printed, without its progress.
pub(crate) struct Said {
    pub success: bool,
    pub out: String,
    pub err: String,
}

impl Said {
    /// For the user.
    pub fn error(&self) -> GitError {
        let text = match self.err.trim() {
            "" => self.out.trim(),
            err => err,
        };
        match text {
            "" => GitError::Failed("git failed without saying why".into()),
            text => GitError::Failed(text.to_owned()),
        }
    }
}

/// Ends git with all it started, unless it ended by itself.
struct Running {
    child: Child,
    ended: bool,
    #[cfg(windows)]
    tree: Option<dc_core::windows::Tree>,
}

impl Running {
    #[cfg(unix)]
    fn signal(&self, signal: i32) {
        if let Ok(pid) = i32::try_from(self.child.id()) {
            // SAFETY: kill(2) only sends a signal; the negative pid names the
            // process group the child leads (`setsid`), which cannot have
            // been reused: the child has not been reaped.
            unsafe {
                libc::kill(-pid, signal);
            }
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if self.ended {
            // What it started may go on, such as cleaning up.
            #[cfg(windows)]
            if let Some(tree) = self.tree.take() {
                tree.release();
            }
            return;
        }
        #[cfg(unix)]
        {
            self.signal(libc::SIGTERM);
            let start = Instant::now();
            while start.elapsed() < MERCY {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            self.signal(libc::SIGKILL);
        }
        #[cfg(windows)]
        if let Some(tree) = &self.tree {
            tree.end();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// How many percent a line of progress says, such as
/// `Receiving objects:  45% (9/20)`.
fn percent(line: &str) -> Option<u8> {
    let (before, _) = line.split_once("% (")?;
    before.rsplit([' ', ':']).next()?.parse().ok()
}

/// Sends the lines of `reader`; `\r` ends one too.
fn read_lines(mut reader: impl Read, error: bool, sender: &mpsc::Sender<(bool, String)>) {
    let mut buffer = [0u8; 8192];
    let mut open = Vec::new();
    while let Ok(n) = reader.read(&mut buffer) {
        if n == 0 {
            break;
        }
        for &byte in &buffer[..n] {
            if !matches!(byte, b'\n' | b'\r') {
                open.push(byte);
                continue;
            }
            let line = plain(&String::from_utf8_lossy(&open));
            open.clear();
            if sender.send((error, line)).is_err() {
                return;
            }
        }
    }
    if !open.is_empty() {
        let _ = sender.send((error, plain(&String::from_utf8_lossy(&open))));
    }
}

impl Git {
    pub(crate) fn follow(command: Command, talk: &mut Talk<'_>) -> Result<Said, GitError> {
        let mut command = host::command(command, Lifetime::Ours);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Its own session: ssh would ask for a password in the terminal we
        // were started from, where nobody looks.
        #[cfg(unix)]
        // SAFETY: `setsid` is safe to call between fork and exec; it changes
        // only the new process.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut command, || match libc::setsid() {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
        let child = command.spawn()?;
        let mut running = Running {
            #[cfg(windows)]
            tree: dc_core::windows::Tree::of(&child),
            child,
            ended: false,
        };
        let (sender, lines) = mpsc::channel();
        if let Some(out) = running.child.stdout.take() {
            let sender = sender.clone();
            std::thread::spawn(move || read_lines(out, false, &sender));
        }
        if let Some(err) = running.child.stderr.take() {
            std::thread::spawn(move || read_lines(err, true, &sender));
        }

        let (mut out, mut err) = (String::new(), String::new());
        let mut status = None;
        let mut ended = Instant::now();
        loop {
            match lines.recv_timeout(POLL) {
                Ok((error, line)) => {
                    let line = line.trim_end();
                    let done = percent(line);
                    if !line.is_empty() {
                        (talk.said)(line, done);
                    }
                    if done.is_none() {
                        let text = if error { &mut err } else { &mut out };
                        text.push_str(line);
                        text.push('\n');
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if status.is_none() {
                if (talk.stopped)() {
                    return Err(GitError::Stopped);
                }
                status = running.child.try_wait()?;
                running.ended = status.is_some();
                ended = Instant::now();
            } else if ended.elapsed() > DRAIN {
                break;
            }
        }
        let status = match status {
            Some(status) => status,
            None => loop {
                // It closed its output, and is about to end.
                if let Some(status) = running.child.try_wait()? {
                    running.ended = true;
                    break status;
                }
                if (talk.stopped)() {
                    return Err(GitError::Stopped);
                }
                std::thread::sleep(Duration::from_millis(5));
            },
        };
        Ok(Said {
            success: status.success(),
            out,
            err,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::percent;

    #[test]
    fn progress() {
        assert_eq!(percent("Receiving objects:  45% (9/20), 1 MiB"), Some(45));
        assert_eq!(
            percent("remote: Counting objects: 100% (5/5), done."),
            Some(100)
        );
        assert_eq!(percent("fatal: 45% of nothing"), None);
        assert_eq!(percent("% ("), None);
    }
}
