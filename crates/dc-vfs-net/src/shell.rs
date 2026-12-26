// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Files over SSH without SFTP, for servers that only have a shell
//! (upstream `sftp/scpsend.pas`). Every step is a small `sh` script of its
//! own; its exit status says whether it worked.

use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use dc_core::{Control, EntryKind, FileEntry};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, client};

use crate::{
    ftp::parse_list,
    remote::{Remote, RemoteReader, RemoteWriter, Step},
    runtime::{COMMAND, block, runtime},
    server::{Server, is_plain_name, os_string, path_bytes},
    sftp::{self, Client, Login, lost, ssh_error},
};

/// Links looked up by one script, so its text stays short.
const LINKS: usize = 100;
/// Bytes per message.
const CHUNK: usize = 32 * 1024;
/// More than this of a command's messages nobody reads.
const MAX_ERROR: usize = 4096;

/// GNU `ls`: names escaped, one entry a line, times to the second.
const GNU: &str = "ls -lanb --time-style=+%s";
/// Every other one: times to the minute or the day. BusyBox prints `?` for
/// each byte of a letter its character set does not have, and in `C` that is
/// everything but ASCII. Systems without this locale stay with `C`.
const PLAIN: &str = "LC_ALL=C.UTF-8 ls -lan";

/// A connection to a server's shell.
pub(crate) struct Shell {
    handle: client::Handle<Client>,
    home: PathBuf,
    gnu: bool,
}

/// Connects and logs in.
pub(crate) fn connect(server: &Server, login: &mut Login) -> io::Result<Shell> {
    let handle = sftp::log_in(server, login)?;
    let control: &Control = login.control;
    block(control, COMMAND, async {
        let mut shell = Shell {
            handle,
            home: "/".into(),
            gnu: false,
        };
        // The marker keeps out what a login script prints.
        let answer = shell.run(b"echo; echo \"home:$(pwd)\"").await?;
        let home = answer
            .split(|&b| b == b'\n')
            .find_map(|line| line.strip_prefix(b"home:"))
            .ok_or_else(|| io::Error::other("the server gives no shell for commands"))?;
        let home = PathBuf::from(os_string(home.to_vec()));
        if home.has_root() {
            shell.home = home;
        }
        shell.gnu = shell
            .run(format!("{GNU} -d / >/dev/null 2>&1").as_bytes())
            .await
            .is_ok();
        Ok(shell)
    })
}

/// `text` as one word of a shell.
fn quote(text: &[u8]) -> Vec<u8> {
    let mut word = vec![b'\''];
    for &byte in text {
        match byte {
            b'\'' => word.extend(b"'\\''"),
            byte => word.push(byte),
        }
    }
    word.push(b'\'');
    word
}

/// `template` with each `{}` replaced by the next path, quoted.
fn script(template: &str, paths: &[&Path]) -> Vec<u8> {
    let mut parts = template.split("{}");
    let mut text = parts.next().unwrap_or_default().as_bytes().to_vec();
    for (part, path) in parts.zip(paths) {
        text.extend(quote(&path_bytes(path)));
        text.extend(part.as_bytes());
    }
    text
}

/// What a command's message means.
fn failure(message: &[u8], status: Option<u32>) -> io::Error {
    let text = String::from_utf8_lossy(message);
    let text = text.trim();
    let kind = [
        ("No such file", io::ErrorKind::NotFound),
        ("nonexistent", io::ErrorKind::NotFound),
        ("ermission", io::ErrorKind::PermissionDenied),
        ("File exists", io::ErrorKind::AlreadyExists),
        ("No space left", io::ErrorKind::StorageFull),
    ]
    .into_iter()
    .find(|(what, _)| text.contains(what))
    .map_or(io::ErrorKind::Other, |(_, kind)| kind);
    match (text, status) {
        ("", Some(status)) => io::Error::other(format!("the command failed ({status})")),
        ("", None) => io::Error::other("the command was stopped"),
        (text, _) => io::Error::new(kind, text.to_owned()),
    }
}

/// A script at work on the server.
struct Running {
    read: ChannelReadHalf,
    /// `None` once closed.
    write: Option<ChannelWriteHalf<client::Msg>>,
    errors: Vec<u8>,
    status: Option<u32>,
    ended: bool,
}

impl Running {
    /// The next output; `None` when the script ended.
    async fn output(&mut self) -> Option<Vec<u8>> {
        while !self.ended {
            match self.read.wait().await {
                Some(ChannelMsg::Data { data }) => return Some(data.to_vec()),
                message => self.note(message),
            }
        }
        None
    }

    fn note(&mut self, message: Option<ChannelMsg>) {
        match message {
            Some(ChannelMsg::ExtendedData { data, .. }) => {
                let room = MAX_ERROR.saturating_sub(self.errors.len());
                self.errors.extend(&data[..data.len().min(room)]);
            }
            Some(ChannelMsg::ExitStatus { exit_status }) => self.status = Some(exit_status),
            Some(ChannelMsg::Close) | None => self.ended = true,
            _ => {}
        }
    }

    /// Output until the end, and whether the script was happy.
    async fn rest(&mut self) -> (Vec<u8>, io::Result<()>) {
        let mut all = Vec::new();
        while let Some(data) = self.output().await {
            all.extend(data);
        }
        (all, self.verdict())
    }

    /// After the end.
    fn verdict(&self) -> io::Result<()> {
        match self.status {
            Some(0) => Ok(()),
            // Not a word: the line is gone.
            None if self.errors.is_empty() => Err(lost("the command did not end")),
            status => Err(failure(&self.errors, status)),
        }
    }

    /// Waits for the line `ok`: the file is open. Returns what followed.
    async fn opened(&mut self) -> io::Result<Vec<u8>> {
        let mut got = Vec::new();
        loop {
            if let Some(end) = got.windows(4).position(|w| w == b"\nok\n") {
                return Ok(got.split_off(end + 4));
            }
            match self.output().await {
                Some(data) => got.extend(data),
                None => {
                    self.verdict()?;
                    return Err(io::Error::other("strange answer from the shell"));
                }
            }
        }
    }

    async fn send(&mut self, data: &[u8]) -> io::Result<()> {
        let Some(write) = self.write.take() else {
            return Err(io::ErrorKind::BrokenPipe.into());
        };
        // The script may fail meanwhile and never read the rest.
        let sent = {
            let mut sending = std::pin::pin!(write.data(data));
            loop {
                tokio::select! {
                    biased;
                    message = self.read.wait() => {
                        self.note(message);
                        if self.ended || self.status.is_some() {
                            break None;
                        }
                    }
                    sent = &mut sending => break Some(sent),
                }
            }
        };
        self.write = Some(write);
        match sent {
            Some(sent) => sent.map_err(ssh_error),
            None => {
                self.rest().await.1?;
                Err(io::Error::other("the command ended too early"))
            }
        }
    }

    async fn end_input(&self) -> io::Result<()> {
        match &self.write {
            Some(write) => write.eof().await.map_err(ssh_error),
            None => Ok(()),
        }
    }
}

impl Drop for Running {
    /// Stops the script if it still runs.
    fn drop(&mut self) {
        if let Some(write) = self.write.take() {
            runtime().spawn(async move { write.close().await });
        }
    }
}

impl Shell {
    async fn start(&self, script: &[u8]) -> io::Result<Running> {
        let channel = self
            .handle
            .channel_open_session()
            .await
            .map_err(ssh_error)?;
        // Whatever the user's shell is, `sh` runs the script; messages in
        // English, so we understand them.
        let script = [b"LC_ALL=C; export LC_ALL; ", script].concat();
        let command = [b"exec sh -c ".to_vec(), quote(&script)].concat();
        channel.exec(true, command).await.map_err(ssh_error)?;
        let (read, write) = channel.split();
        Ok(Running {
            read,
            write: Some(write),
            errors: Vec::new(),
            status: None,
            ended: false,
        })
    }

    /// Runs a script to its end; what it printed.
    async fn run(&self, script: &[u8]) -> io::Result<Vec<u8>> {
        let mut running = self.start(script).await?;
        running.end_input().await?;
        let (output, verdict) = running.rest().await;
        verdict.map(|()| output)
    }

    async fn run_on(&self, template: &str, paths: &[&Path]) -> io::Result<Vec<u8>> {
        self.run(&script(template, paths)).await
    }

    fn parse(&self, line: &[u8]) -> Option<FileEntry> {
        if self.gnu {
            parse_gnu(line)
        } else {
            let mut entry = parse_list(std::str::from_utf8(line).ok()?)?;
            if entry.kind == EntryKind::Special {
                entry.size = 0;
            }
            Some(entry)
        }
    }

    fn ls(&self) -> &'static str {
        if self.gnu { GNU } else { PLAIN }
    }

    /// Finds out which links lead to folders.
    async fn look_up_links(&self, dir: &Path, entries: &mut [FileEntry]) -> io::Result<()> {
        let mut links: Vec<&mut FileEntry> = entries
            .iter_mut()
            .filter(|entry| matches!(entry.kind, EntryKind::Symlink { .. }))
            .collect();
        for links in links.chunks_mut(LINKS) {
            let paths: Vec<PathBuf> = links.iter().map(|link| dir.join(&link.name)).collect();
            let paths: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
            let template = format!(
                "for f in {}; do if [ -d \"$f\" ]; then echo d; else echo f; fi; done",
                "{} ".repeat(paths.len())
            );
            let answer = self.run_on(&template, &paths).await?;
            for (link, line) in links.iter_mut().zip(answer.split(|&b| b == b'\n')) {
                if let EntryKind::Symlink { target_is_dir, .. } = &mut link.kind {
                    *target_is_dir = Some(line == b"d");
                }
            }
        }
        Ok(())
    }
}

/// Undoes the escapes of `ls -b`, up to an unescaped space.
fn unescape(text: &[u8]) -> (Vec<u8>, &[u8]) {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some((&byte, after)) = rest.split_first() {
        match byte {
            b' ' => break,
            b'\\' => {
                let digits = after.iter().take(3).take_while(|b| b.is_ascii_digit());
                let (byte, len) = match (digits.count(), after.first()) {
                    (3, _) => {
                        let value = after[..3]
                            .iter()
                            .fold(0u32, |n, d| n * 8 + u32::from(d - b'0'));
                        (value as u8, 3)
                    }
                    (_, Some(letter)) => {
                        let byte = match letter {
                            b'a' => 7,
                            b'b' => 8,
                            b't' => b'\t',
                            b'n' => b'\n',
                            b'v' => 11,
                            b'f' => 12,
                            b'r' => b'\r',
                            other => *other,
                        };
                        (byte, 1)
                    }
                    (_, None) => (b'\\', 0),
                };
                out.push(byte);
                rest = &after[len..];
            }
            byte => {
                out.push(byte);
                rest = after;
            }
        }
    }
    (out, rest)
}

/// A line of `ls` with [`GNU`]: mode, links, owner, group, size (or two
/// device numbers), seconds, name and a link's target.
fn parse_gnu(line: &[u8]) -> Option<FileEntry> {
    let mut rest = line;
    let mut word = || {
        let start = rest.iter().position(|&b| b != b' ')?;
        let text = &rest[start..];
        let end = text.iter().position(|&b| b == b' ')?;
        rest = &text[end + 1..];
        std::str::from_utf8(&text[..end]).ok()
    };
    let mode = word()?;
    word()?;
    let uid = word()?.parse().ok();
    let gid = word()?.parse().ok();
    let size = word()?;
    let size: u64 = match size.strip_suffix(',') {
        Some(_) => {
            word()?;
            0
        }
        None => size.parse().ok()?,
    };
    let seconds: i64 = word()?.parse().ok()?;
    let (name, rest) = unescape(rest);
    let (kind, bits) = match mode.as_bytes().first()? {
        b'-' => (EntryKind::File, 0o100_000),
        b'd' => (EntryKind::Dir, 0o040_000),
        b'l' => {
            let target = rest.strip_prefix(b" -> ").unwrap_or_default();
            let kind = EntryKind::Symlink {
                target: os_string(unescape(target).0).into(),
                target_is_dir: None,
            };
            (kind, 0o120_000)
        }
        b'c' => (EntryKind::Special, 0o020_000),
        b'b' => (EntryKind::Special, 0o060_000),
        b'p' => (EntryKind::Special, 0o010_000),
        _ => (EntryKind::Special, 0o140_000),
    };
    Some(FileEntry {
        name: os_string(name),
        size: if kind == EntryKind::File { size } else { 0 },
        kind,
        modified: if seconds < 0 {
            UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs()))
        } else {
            UNIX_EPOCH.checked_add(Duration::from_secs(seconds as u64))
        },
        accessed: None,
        created: None,
        mode: Some(bits | permissions(mode.as_bytes())?),
        uid,
        gid,
        attributes: None,
    })
}

/// `drwxr-sr-t` as bits.
fn permissions(text: &[u8]) -> Option<u32> {
    let mut mode = 0;
    for (index, &letter) in text.get(1..10)?.iter().enumerate() {
        let bit = 0o400 >> index;
        let special = [0o4000, 0o2000, 0o1000][index / 3];
        mode |= match letter {
            b'-' => 0,
            b'S' | b'T' => special,
            b's' | b't' => special | bit,
            _ => bit,
        };
    }
    Some(mode)
}

fn unsupported(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, text.to_owned())
}

/// Refuses to touch something that is there: `mv` would replace a file and
/// move into a folder, `ln` likewise. (Between the look and the step
/// somebody else could still be faster; a shell has nothing better.)
const FREE: &str = "if [ -e {} ] || [ -L {} ]; then echo 'File exists' >&2; exit 1; fi; ";

impl Remote for Shell {
    fn home(&self) -> &Path {
        &self.home
    }

    fn is_closed(&self) -> bool {
        self.handle.is_closed()
    }

    fn probe(&mut self) -> Step<'_, ()> {
        Box::pin(async { self.run(b":").await.map(|_| ()) })
    }

    fn list<'a>(&'a mut self, path: &'a Path) -> Step<'a, Vec<FileEntry>> {
        Box::pin(async move {
            // With "/." a link to a folder is that folder, and a file an
            // error.
            let inside = path.join(".");
            let mut running = self
                .start(&script(&format!("{} {{}}", self.ls()), &[&inside]))
                .await?;
            running.end_input().await?;
            let (output, verdict) = running.rest().await;
            // `ls` also complains about single entries.
            if output.is_empty() || running.status.is_none() {
                verdict?;
            }
            let mut entries = Vec::new();
            for line in output.split(|&b| b == b'\n') {
                if line.is_empty() || line.starts_with(b"total ") {
                    continue;
                }
                match self.parse(line) {
                    Some(entry) if entry.name == "." || entry.name == ".." => {}
                    Some(entry) if is_plain_name(&entry.name) => entries.push(entry),
                    _ => tracing::warn!(
                        line = %String::from_utf8_lossy(line),
                        "line of a listing not understood"
                    ),
                }
            }
            self.look_up_links(path, &mut entries).await?;
            Ok(entries)
        })
    }

    fn is_dir<'a>(&'a mut self, path: &'a Path) -> Step<'a, ()> {
        Box::pin(async move { self.run_on("cd {}", &[path]).await.map(|_| ()) })
    }

    fn stat<'a>(&'a mut self, path: &'a Path) -> Step<'a, FileEntry> {
        Box::pin(async move {
            let template = format!("{} -d {{}}", self.ls());
            let output = self.run_on(&template, &[path]).await?;
            let line = output.split(|&b| b == b'\n').next().unwrap_or_default();
            let mut entry = self
                .parse(line)
                .ok_or_else(|| io::Error::other("the listing cannot be read"))?;
            entry.name = path.file_name().map_or_else(OsString::new, Into::into);
            if let Some(parent) = path.parent() {
                self.look_up_links(parent, std::slice::from_mut(&mut entry))
                    .await?;
            }
            Ok(entry)
        })
    }

    fn mkdir<'a>(&'a mut self, path: &'a Path) -> Step<'a, ()> {
        Box::pin(async move { self.run_on("mkdir {}", &[path]).await.map(|_| ()) })
    }

    fn rmdir<'a>(&'a mut self, path: &'a Path) -> Step<'a, ()> {
        Box::pin(async move { self.run_on("rmdir {}", &[path]).await.map(|_| ()) })
    }

    fn remove<'a>(&'a mut self, path: &'a Path) -> Step<'a, ()> {
        // Without -f a missing file is an error; there is nobody to ask.
        Box::pin(async move { self.run_on("rm {} </dev/null", &[path]).await.map(|_| ()) })
    }

    fn rename<'a>(&'a mut self, from: &'a Path, to: &'a Path) -> Step<'a, ()> {
        Box::pin(async move {
            // Another spelling of the same name on a server that ignores
            // case: `-ef` says it is the same file.
            let template =
                format!("if [ {{}} -ef {{}} ] 2>/dev/null; then :; else {FREE}fi; mv -f {{}} {{}}");
            self.run_on(&template, &[from, to, to, to, from, to])
                .await
                .map(|_| ())
        })
    }

    fn symlink<'a>(&'a mut self, link: &'a Path, target: &'a Path) -> Step<'a, ()> {
        Box::pin(async move {
            self.run_on(
                &format!("{FREE}ln -s -- {{}} {{}}"),
                &[link, link, target, link],
            )
            .await
            .map(|_| ())
        })
    }

    fn set_attributes<'a>(
        &'a mut self,
        path: &'a Path,
        modified: Option<SystemTime>,
        mode: Option<u32>,
    ) -> Step<'a, ()> {
        Box::pin(async move {
            if let Some(modified) = modified {
                let time = jiff::Timestamp::try_from(modified)
                    .map_err(|_| unsupported("this time cannot be set"))?;
                let time = time.strftime("%Y%m%d%H%M.%S");
                self.run_on(&format!("TZ=UTC0 touch -c -m -t {time} {{}}"), &[path])
                    .await?;
            }
            if let Some(mode) = mode {
                // Five digits, so GNU also clears a folder's set-ID bits.
                self.run_on(&format!("chmod {:05o} {{}}", mode & 0o7777), &[path])
                    .await?;
            }
            Ok(())
        })
    }

    fn exact_time<'a>(&'a mut self, path: &'a Path) -> Step<'a, Option<SystemTime>> {
        Box::pin(async move {
            if self.gnu {
                return Ok(None);
            }
            // BusyBox, then the BSDs.
            let answer = self
                .run_on(
                    "stat -L -c %Y {} 2>/dev/null || stat -L -f %m {}",
                    &[path, path],
                )
                .await;
            Ok(answer
                .ok()
                .and_then(|text| String::from_utf8(text).ok()?.trim().parse().ok())
                .map(|secs| UNIX_EPOCH + Duration::from_secs(secs)))
        })
    }

    fn open_read<'a>(&'a mut self, path: &'a Path, at: u64) -> Step<'a, Box<dyn RemoteReader>> {
        Box::pin(async move {
            let send = match at {
                0 => "cat".to_owned(),
                at => format!("tail -c +{}", at.saturating_add(1)),
            };
            let text = format!("exec 3<{{}} && echo && echo ok && exec {send} <&3");
            let mut running = self.start(&script(&text, &[path])).await?;
            running.end_input().await?;
            let first = running.opened().await?;
            let reader: Box<dyn RemoteReader> = Box::new(ShellReader { running, first });
            Ok(reader)
        })
    }

    fn open_write<'a>(
        &'a mut self,
        path: &'a Path,
        at: Option<u64>,
    ) -> Step<'a, Box<dyn RemoteWriter>> {
        Box::pin(async move {
            let to = if at.is_some() { ">>" } else { ">" };
            let text = format!("exec 3{to}{{}} && echo && echo ok && exec cat >&3");
            let mut running = self.start(&script(&text, &[path])).await?;
            running.opened().await?;
            let writer: Box<dyn RemoteWriter> = Box::new(ShellWriter { running });
            Ok(writer)
        })
    }
}

struct ShellReader {
    running: Running,
    first: Vec<u8>,
}

impl RemoteReader for ShellReader {
    fn read(&mut self) -> Step<'_, Vec<u8>> {
        Box::pin(async {
            if !self.first.is_empty() {
                return Ok(std::mem::take(&mut self.first));
            }
            while let Some(data) = self.running.output().await {
                if !data.is_empty() {
                    return Ok(data);
                }
            }
            // Never a short file that looks whole.
            self.running.verdict()?;
            Ok(Vec::new())
        })
    }

    fn finish(mut self: Box<Self>) -> Step<'static, ()> {
        Box::pin(async move { self.running.rest().await.1 })
    }
}

struct ShellWriter {
    running: Running,
}

impl RemoteWriter for ShellWriter {
    fn write<'a>(&'a mut self, data: &'a [u8]) -> Step<'a, ()> {
        Box::pin(async move {
            for block in data.chunks(CHUNK) {
                self.running.send(block).await?;
            }
            Ok(())
        })
    }

    fn finish(mut self: Box<Self>) -> Step<'static, ()> {
        Box::pin(async move {
            self.running.end_input().await?;
            self.running.rest().await.1
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(quote(b"it's $HOME"), b"'it'\\''s $HOME'");
        assert_eq!(
            script("mv {} {}!", &[Path::new("/a b"), Path::new("/c")]),
            b"mv '/a b' '/c'!"
        );
        // A path with braces is only a path.
        assert_eq!(
            script("mv {} {}", &[Path::new("/{}"), Path::new("/c")]),
            b"mv '/{}' '/c'"
        );
    }

    #[test]
    fn gnu_lines() {
        let e = parse_gnu(b"-rwsr-xr-t   1 0 100 1234 1500000000 a\\ b\\nc\\303\\244\\\\").unwrap();
        assert_eq!(e.name, "a b\ncä\\");
        assert_eq!((e.size, e.mode), (1234, Some(0o105_755)));
        assert_eq!((e.uid, e.gid), (Some(0), Some(100)));
        assert_eq!(
            e.modified,
            Some(UNIX_EPOCH + Duration::from_secs(1_500_000_000))
        );
        let e = parse_gnu(b"lrwxrwxrwx 1 0 0 7 -5 l\\ -> -> to\\ x").unwrap();
        assert_eq!(e.name, "l ->");
        assert_eq!(
            e.kind,
            EntryKind::Symlink {
                target: "to x".into(),
                target_is_dir: None
            }
        );
        let e = parse_gnu(b"crw-rw-rw- 1 0 0 1, 3 1500000000 null").unwrap();
        assert_eq!(
            (e.name.to_str(), e.kind),
            (Some("null"), EntryKind::Special)
        );
        assert_eq!(parse_gnu(b"-????????? ? ? ? ?            ? x"), None);
    }

    #[test]
    fn messages() {
        let kind = |text: &str| failure(text.as_bytes(), Some(1)).kind();
        assert_eq!(
            kind("ls: /x: No such file or directory"),
            io::ErrorKind::NotFound
        );
        assert_eq!(
            kind("sh: 1: cannot create /x: Permission denied"),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(kind("what?"), io::ErrorKind::Other);
    }
}
