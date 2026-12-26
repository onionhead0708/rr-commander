// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! `SysUtils`: files, names and programs for scripts (`RegisterPackages`,
//! `doublecmd/src/uluapas.pas`), and what upstream adds to `os`.

use std::{
    fs::{self, FileTimes, Metadata, ReadDir},
    io::{self, Read as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant, SystemTime},
};

use dc_core::{
    entry::mode_text,
    host::{self, Lifetime},
    mask::{MaskOptions, matches_mask},
    params::{quote, replace_env_vars},
};
use dc_platform::{apps::mime_for_file, users};
use dc_vfs_local::{descript, link};
use mlua::{AnyUserData, Error, FromLuaMulti, IntoLua, IntoLuaMulti, Lua, Table, Value, Variadic};
use tempfile::TempDir;

use super::{Bytes, Int, MaybeInt, check_cancel, is_cancelled, path_bytes, text::map_valid};

const READ_ONLY: i64 = 0x1;
const HIDDEN: i64 = 0x2;
const SYSTEM: i64 = 0x4;
const DIRECTORY: i64 = 0x10;
const ARCHIVE: i64 = 0x20;
const SYMLINK: i64 = 0x400;

/// How often a wait looks for a cancel.
const POLL: Duration = Duration::from_millis(20);

/// Where `GetTempName` has its files; there once it was called.
struct Temp(TempDir);

pub(crate) fn remove_temp_dir(lua: &Lua) {
    if let Some(Temp(dir)) = lua.remove_app_data()
        && let Err(err) = dir.close()
    {
        tracing::debug!("the temporary directory of a script: {err}");
    }
}

fn mode(metadata: &Metadata) -> u32 {
    #[cfg(unix)]
    return std::os::unix::fs::MetadataExt::mode(metadata);
    #[cfg(not(unix))]
    match (metadata.is_dir(), metadata.permissions().readonly()) {
        (true, _) => 0o040755,
        (false, true) => 0o100444,
        (false, false) => 0o100644,
    }
}

fn is_hidden(name: &[u8]) -> bool {
    matches!(name, [b'.', second, ..] if *second != b'.')
}

fn read_only(mode: u32) -> i64 {
    if mode & 0o200 == 0 { READ_ONLY } else { 0 }
}

/// `UnixToWinFileAttr`
fn portable_attributes(name: &[u8], metadata: &Metadata) -> i64 {
    let (mode, kind) = (mode(metadata), metadata.file_type());
    let kind = if kind.is_file() {
        ARCHIVE
    } else if kind.is_symlink() {
        SYMLINK
    } else if kind.is_dir() {
        DIRECTORY
    } else {
        SYSTEM
    };
    kind | read_only(mode) | if is_hidden(name) { HIDDEN } else { 0 }
}

/// Free Pascal's `FileGetAttr`, which is not quite the same; -1 if there is
/// no such file.
fn file_attributes(path: &Path) -> i64 {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return -1;
    };
    let kind = metadata.file_type();
    let mut attributes = ARCHIVE | read_only(mode(&metadata));
    if kind.is_dir() || kind.is_symlink() && path.is_dir() {
        attributes |= DIRECTORY;
    }
    if kind.is_symlink() {
        attributes |= SYMLINK;
    } else if !kind.is_dir() && !kind.is_file() {
        attributes |= SYSTEM;
    }
    if path
        .file_name()
        .is_some_and(|name| is_hidden(name.as_encoded_bytes()))
    {
        attributes |= HIDDEN;
    }
    attributes
}

fn unix_time(time: io::Result<SystemTime>) -> Option<i64> {
    let time = time.ok()?;
    Some(match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => after.as_secs() as i64,
        Err(before) => -(before.duration().as_secs_f64().ceil() as i64),
    })
}

/// A search with `FindFirst` (`FindFirstEx`, `doublecmd/src/platform/ufindex.pas`).
struct Find {
    dir: PathBuf,
    mask: String,
    /// Upstream gives these two as well.
    dots: std::array::IntoIter<&'static str, 2>,
    entries: Option<ReadDir>,
}

struct Found {
    name: Vec<u8>,
    metadata: Metadata,
}

impl Find {
    fn new(path: &[u8]) -> Option<(Self, Found)> {
        let (dir, name) = split(path);
        let dir = match dir {
            b"" => PathBuf::from("."),
            dir => Bytes(dir.to_owned()).path(),
        };
        if !name.is_empty() && !name.iter().any(|byte| b"*?".contains(byte)) {
            let metadata = fs::symlink_metadata(Bytes(path.to_owned()).path()).ok()?;
            let find = Self {
                dir,
                mask: String::new(),
                dots: exhausted(),
                entries: None,
            };
            let name = name.to_owned();
            return Some((find, Found { name, metadata }));
        }
        let mut find = Self {
            entries: Some(fs::read_dir(&dir).ok()?),
            dir,
            mask: match name {
                b"" => "*".into(),
                name => String::from_utf8_lossy(name).into_owned(),
            },
            dots: [".", ".."].into_iter(),
        };
        let first = find.next()?;
        Some((find, first))
    }

    fn matches(&self, name: &[u8]) -> bool {
        let name = String::from_utf8_lossy(name);
        matches_mask(&name, &self.mask, MaskOptions::default())
    }

    fn next(&mut self) -> Option<Found> {
        self.entries.as_ref()?;
        while let Some(dot) = self.dots.next() {
            let name = dot.as_bytes().to_owned();
            if self.matches(&name)
                && let Ok(metadata) = fs::symlink_metadata(self.dir.join(dot))
            {
                return Some(Found { name, metadata });
            }
        }
        while let Some(entry) = self.entries.as_mut()?.next() {
            let Ok(entry) = entry else { continue };
            let name = path_bytes(Path::new(&entry.file_name()));
            if self.matches(&name)
                && let Ok(metadata) = entry.metadata()
            {
                return Some(Found { name, metadata });
            }
        }
        None
    }
}

fn exhausted() -> std::array::IntoIter<&'static str, 2> {
    let mut dots = ["", ""].into_iter();
    dots.by_ref().for_each(drop);
    dots
}

impl IntoLua for Found {
    fn into_lua(self, lua: &Lua) -> mlua::Result<Value> {
        let table = lua.create_table()?;
        // That of a directory says nothing.
        let size = match self.metadata.is_dir() {
            true => 0,
            false => self.metadata.len(),
        };
        table.set("Time", unix_time(self.metadata.modified()))?;
        table.set("Size", size)?;
        table.set("Attr", portable_attributes(&self.name, &self.metadata))?;
        table.set("Name", lua.create_string(self.name)?)?;
        Ok(Value::Table(table))
    }
}

/// The path up to the last `/` and with it, and the rest
/// (`ExtractFilePath`, `ExtractFileName`).
fn split(path: &[u8]) -> (&[u8], &[u8]) {
    let is_separator = |&byte: &u8| std::path::is_separator(byte.into());
    let at = path.iter().rposition(is_separator).map_or(0, |at| at + 1);
    path.split_at(at)
}

/// `ExtractFileDir`: without the `/`, unless it is all there is.
fn file_dir(path: &[u8]) -> &[u8] {
    let (dir, _) = split(path);
    match dir {
        [.., before, _] if !std::path::is_separator((*before).into()) => &dir[..dir.len() - 1],
        dir => dir,
    }
}

/// `ExtractFileExt`, with the dot; `.profile` has none.
fn file_ext(path: &[u8]) -> &[u8] {
    let (_, name) = split(path);
    match name.iter().rposition(|&byte| byte == b'.') {
        None | Some(0) => b"",
        Some(at) => &name[at..],
    }
}

/// `mbReadAllLinks`: where a chain of links ends; `None` if that does not
/// exist, or it is no link.
fn read_all_links(path: &Path) -> Option<PathBuf> {
    fs::read_link(path).ok()?;
    let mut path = path.to_owned();
    // As many as Linux follows.
    for _ in 0..40 {
        let Ok(target) = fs::read_link(&path) else {
            return fs::symlink_metadata(&path).is_ok().then_some(path);
        };
        path = link::absolute(path.parent().unwrap_or(Path::new("")), &target);
    }
    None
}

/// `RunCommand`: what a program writes, if it ends without an error. Its
/// error messages are dropped.
fn run(program: Bytes, args: Variadic<Bytes>) -> mlua::Result<Option<Vec<u8>>> {
    let mut command = Command::new(program.path());
    command.args(args.into_iter().map(Bytes::path));
    let child = host::command(command, Lifetime::Ours)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return Ok(None);
    };
    let Some(mut pipe) = child.stdout.take() else {
        unreachable!("it is piped");
    };
    let (sender, output) = mpsc::channel();
    thread::spawn(move || {
        let mut text = Vec::new();
        let read = pipe.read_to_end(&mut text);
        let _ = sender.send(read.map(|_| text));
    });
    let mut text = None;
    loop {
        if is_cancelled() {
            // Not the programs it has started itself: those end with the
            // helper. They may keep the pipe open, so nobody waits for it.
            let _ = child.kill();
            let _ = child.wait();
            check_cancel()?;
        }
        if text.is_none() {
            match output.recv_timeout(POLL) {
                Ok(Ok(all)) => text = Some(all),
                Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => text = Some(Vec::new()),
                Err(RecvTimeoutError::Timeout) => {}
            }
            continue;
        }
        match child.try_wait() {
            Ok(None) => thread::sleep(POLL),
            Ok(Some(status)) => return Ok(text.filter(|_| status.success())),
            Err(_) => return Ok(None),
        }
    }
}

/// `ExecCmdFork`: a command line for the shell that goes on by itself.
fn execute(command: Bytes) -> bool {
    #[cfg(unix)]
    let shell = {
        let mut shell = Command::new("/bin/sh");
        // Not always valid Unicode.
        shell.arg("-c").arg(command.path());
        shell
    };
    #[cfg(not(unix))]
    let shell = host::shell(&command.path().to_string_lossy());
    let mut shell = host::command(shell, Lifetime::Detached);
    shell.stdin(Stdio::null());
    // Not ended together with the helper.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut shell, 0);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        std::os::windows::process::CommandExt::creation_flags(
            &mut shell,
            CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB,
        );
    }
    let Ok(mut child) = shell.spawn() else {
        return false;
    };
    thread::spawn(move || child.wait());
    true
}

/// `GetFileProperty`: the numbers are those of `fsfSize` and so on.
fn property(lua: &Lua, path: &Path, which: i64) -> mlua::Result<Value> {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return Ok(Value::Nil);
    };
    #[cfg(unix)]
    let (uid, gid, changed) = {
        use std::os::unix::fs::MetadataExt as _;
        (metadata.uid(), metadata.gid(), Some(metadata.ctime()))
    };
    #[cfg(not(unix))]
    let (uid, gid, changed) = (0, 0, None::<i64>);
    let is_dir = || metadata.is_dir() || metadata.is_symlink() && path.is_dir();
    match which {
        0 if is_dir() => 0.into_lua(lua),
        0 => metadata.len().into_lua(lua),
        1 => mode_text(mode(&metadata)).into_lua(lua),
        2 => users::group_name(gid)
            .unwrap_or_else(|| gid.to_string())
            .into_lua(lua),
        3 => users::user_name(uid)
            .unwrap_or_else(|| uid.to_string())
            .into_lua(lua),
        4 => unix_time(metadata.modified()).into_lua(lua),
        5 => unix_time(metadata.created()).into_lua(lua),
        6 => unix_time(metadata.accessed()).into_lua(lua),
        7 => changed.into_lua(lua),
        8 => mime_for_file(path).into_lua(lua),
        9 => {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let dir = path.parent().unwrap_or(Path::new(""));
            let comment = descript::read_comment(dir, &name).ok().flatten();
            comment.unwrap_or_default().into_lua(lua)
        }
        _ => Ok(Value::Nil),
    }
}

/// `FileSetTime`: 0 leaves a time as it is. The time of creation cannot be
/// changed.
fn set_times(path: &Path, modified: i64, accessed: i64) -> io::Result<()> {
    let time = |secs: i64| match secs {
        0 => None,
        1.. => SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(secs as u64)),
        _ => SystemTime::UNIX_EPOCH.checked_sub(Duration::from_secs(secs.unsigned_abs())),
    };
    let mut times = FileTimes::new();
    if let Some(time) = time(modified) {
        times = times.set_modified(time);
    }
    if let Some(time) = time(accessed) {
        times = times.set_accessed(time);
    }
    if !fs::metadata(path)?.is_file() && !path.is_dir() {
        // Opening a pipe would wait for its other end.
        return Err(io::ErrorKind::InvalidInput.into());
    }
    dc_vfs_local::set_file_times(path, times)
}

fn remove_directory(path: &Path) -> bool {
    // Of a link to a directory only the link goes.
    path.is_dir() && fs::remove_dir_all(path).is_ok() || !path.is_dir()
}

/// The bits of upstream's `TMaskOptions` (case, accents, Windows);
/// Chinese is not looked up by its sound.
fn mask_options(bits: i64) -> MaskOptions {
    MaskOptions {
        case_sensitive: bits & 1 != 0,
        ignore_accents: bits & 2 != 0,
        windows: bits & 4 != 0,
    }
}

/// `MatchesMaskList`: `separators` is a set of characters.
fn matches_list(name: &str, masks: &str, separators: &str, options: MaskOptions) -> bool {
    masks
        .split(|c| separators.contains(c))
        .any(|mask| matches_mask(name, mask, options))
}

/// Adds functions to a table.
struct Adder<'a> {
    lua: &'a Lua,
    table: Table,
}

impl Adder<'_> {
    fn add<A: FromLuaMulti, R: IntoLuaMulti>(
        &self,
        name: &str,
        function: impl Fn(&Lua, A) -> mlua::Result<R> + 'static,
    ) -> mlua::Result<()> {
        self.table.set(name, self.lua.create_function(function)?)
    }

    /// A function from a name to a part of it.
    fn add_part(&self, name: &str, part: fn(&[u8]) -> &[u8]) -> mlua::Result<()> {
        self.add(name, move |lua, Bytes(path): Bytes| {
            lua.create_string(part(&path))
        })
    }

    /// A question about a path.
    fn add_test(&self, name: &str, test: fn(&Path) -> bool) -> mlua::Result<()> {
        self.add(name, move |_, path: Bytes| Ok(test(&path.path())))
    }
}

pub(super) fn table(lua: &Lua) -> mlua::Result<Table> {
    let to = Adder {
        lua,
        table: lua.create_table()?,
    };
    to.table.set("PathDelim", std::path::MAIN_SEPARATOR_STR)?;

    let start = Instant::now();
    to.add("GetTickCount", move |_, ()| {
        Ok(start.elapsed().as_millis() as u64)
    })?;
    to.add("Sleep", |_, Int(millis): Int| {
        let (start, time) = (
            Instant::now(),
            Duration::from_millis(millis.try_into().unwrap_or(0)),
        );
        while let Some(left) = time.checked_sub(start.elapsed()) {
            check_cancel()?;
            thread::sleep(left.min(POLL));
        }
        Ok(())
    })?;

    to.add("FindFirst", |lua, Bytes(path): Bytes| {
        Ok(match Find::new(&path) {
            Some((find, first)) => (Some(lua.create_any_userdata(find)?), Some(first)),
            None => (None, None),
        })
    })?;
    to.add("FindNext", |_, find: Option<AnyUserData>| {
        let Some(find) = find else {
            return Ok((None, None));
        };
        let next = find.borrow_mut::<Find>()?.next();
        Ok((next.is_some().then_some(find), next))
    })?;
    to.add("FindClose", |_, find: Option<AnyUserData>| {
        // Scripts may close twice: the second time there is nothing.
        if let Some(find) = find {
            let mut find = find.borrow_mut::<Find>()?;
            find.entries = None;
        }
        Ok(())
    })?;

    to.add_test("FileExists", |path| {
        fs::metadata(path).is_ok_and(|metadata| !metadata.is_dir())
    })?;
    to.add_test("DirectoryExists", Path::is_dir)?;
    to.add_test("CreateDirectory", |path| fs::create_dir_all(path).is_ok())?;
    to.add_test("RemoveDirectory", remove_directory)?;
    to.add("FileGetAttr", |_, path: Bytes| {
        Ok(file_attributes(&path.path()))
    })?;

    to.add("CreateHardLink", |_, (file, link): (Bytes, Bytes)| {
        Ok(fs::hard_link(file.path(), link.path()).is_ok())
    })?;
    to.add("CreateSymbolicLink", |_, (file, link): (Bytes, Bytes)| {
        #[cfg(unix)]
        return Ok(std::os::unix::fs::symlink(file.path(), link.path()).is_ok());
        // Windows phase.
        #[cfg(not(unix))]
        {
            let _ = (file, link);
            Ok(false)
        }
    })?;
    to.add(
        "ReadSymbolicLink",
        |lua, (path, all): (Bytes, Option<bool>)| {
            let path = path.path();
            let target = match all {
                Some(true) => read_all_links(&path),
                _ => fs::read_link(&path).ok(),
            };
            lua.create_string(path_bytes(&target.unwrap_or_default()))
        },
    )?;

    to.add_part("ExtractFileExt", file_ext)?;
    to.add_part("ExtractFileDir", file_dir)?;
    to.add_part("ExtractFilePath", |path| split(path).0)?;
    to.add_part("ExtractFileName", |path| split(path).1)?;
    // Windows phase.
    to.add_part("ExtractFileDrive", |_| b"")?;
    to.add("GetAbsolutePath", |lua, (path, base): (Bytes, Bytes)| {
        let path = path.path();
        let path = match path.as_os_str().is_empty() {
            true => path,
            false => link::absolute(&base.path(), &path),
        };
        lua.create_string(path_bytes(&path))
    })?;
    to.add("GetRelativePath", |lua, (path, base): (Bytes, Bytes)| {
        let path = link::relative_path(&path.path(), &base.path());
        lua.create_string(path_bytes(&path))
    })?;

    to.add(
        "MatchesMask",
        |_, (name, mask, Int(options)): (Bytes, Bytes, Int)| {
            let options = mask_options(options);
            Ok(matches_mask(&name.text(), &mask.text(), options))
        },
    )?;
    to.add(
        "MatchesMaskList",
        |_, (name, masks, separators, Int(options)): (Bytes, Bytes, Option<Bytes>, Int)| {
            let separators = separators.map_or_else(|| ";".into(), |set| set.text());
            let options = mask_options(options);
            Ok(matches_list(
                &name.text(),
                &masks.text(),
                &separators,
                options,
            ))
        },
    )?;

    to.add("Execute", |_, command: Bytes| Ok(execute(command)))?;
    to.add("EscapeStr", |lua, Bytes(text): Bytes| {
        lua.create_string(map_valid(&text, quote))
    })?;
    to.add("ExpandEnv", |lua, Bytes(text): Bytes| {
        let get = |name: &str| std::env::var(name).ok();
        lua.create_string(map_valid(&text, |text| replace_env_vars(text, &get)))
    })?;
    to.add(
        "RunCommand",
        |lua, (program, args): (Bytes, Variadic<Bytes>)| {
            Ok(match run(program, args)? {
                Some(text) => (true, Some(lua.create_string(text)?)),
                None => (false, None),
            })
        },
    )?;
    to.add(
        "FileSetTime",
        |_, (path, Int(modified), _created, Int(accessed)): (Bytes, Int, Value, Int)| {
            Ok(set_times(&path.path(), modified, accessed).is_ok())
        },
    )?;
    to.add(
        "GetFileProperty",
        |lua, (path, MaybeInt(which)): (Bytes, MaybeInt)| match which {
            Some(which) => property(lua, &path.path(), which),
            None => Ok(Value::Nil),
        },
    )?;
    to.add("GetTempName", |lua, ()| {
        if lua.app_data_ref::<Temp>().is_none() {
            let dir = tempfile::Builder::new().prefix("dblcmdr-lua-").tempdir();
            lua.set_app_data(Temp(dir.map_err(Error::external)?));
        }
        let Some(temp) = lua.app_data_ref::<Temp>() else {
            unreachable!("it was just made");
        };
        // Nobody else writes there, so the name stays free.
        let mut number = 0;
        let path = loop {
            let path = temp.0.path().join(format!("{number}"));
            if fs::symlink_metadata(&path).is_err() {
                break path;
            }
            number += 1;
        };
        lua.create_string(path_bytes(&path))
    })?;
    Ok(to.table)
}

/// `os.setenv` and `os.unsetenv` (`ReplaceLibrary`,
/// `doublecmd/src/uluastd.pas`); 0 if it worked.
pub(super) fn extend_os(lua: &Lua) -> mlua::Result<()> {
    let to = Adder {
        lua,
        table: lua.globals().get("os")?,
    };
    // What `set_var` would panic at.
    let is_name = |name: &[u8]| !name.is_empty() && !name.contains(&b'=') && !name.contains(&0);
    to.add("setenv", move |_, (name, value): (Bytes, Bytes)| {
        if !is_name(&name.0) || value.0.contains(&0) {
            return Ok(-1);
        }
        // SAFETY: scripts run on the main thread of the helper, and its
        // other threads only wait for pipes and processes: none of them
        // reads the environment.
        unsafe { std::env::set_var(name.path(), value.path()) };
        Ok(0)
    })?;
    to.add("unsetenv", move |_, name: Bytes| {
        if !is_name(&name.0) {
            return Ok(-1);
        }
        // SAFETY: as above.
        unsafe { std::env::remove_var(name.path()) };
        Ok(0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_of_names() {
        let dirs: [(&str, &str, &str); 7] = [
            // path, ExtractFileDir, ExtractFileExt
            ("/a/b.tar.gz", "/a", ".gz"),
            ("/a", "/", ""),
            ("a.c", "", ".c"),
            ("/a//b", "/a//", ""),
            ("/a/.profile", "/a", ""),
            ("/a.d/b", "/a.d", ""),
            ("/a/b.", "/a", "."),
        ];
        for (path, dir, ext) in dirs {
            assert_eq!(file_dir(path.as_bytes()), dir.as_bytes(), "{path}");
            assert_eq!(file_ext(path.as_bytes()), ext.as_bytes(), "{path}");
        }
        assert_eq!(split(b"/a/b"), (&b"/a/"[..], &b"b"[..]));
        assert_eq!(split(b"/a/"), (&b"/a/"[..], &b""[..]));
    }

    #[test]
    fn lists_of_masks() {
        let matches =
            |masks, separators, bits| matches_list("a.TXT", masks, separators, mask_options(bits));
        assert!(matches("*.c;*.txt", ";", 0) && !matches("*.c;*.txt", ";", 1));
        assert!(!matches("*.c,*.txt", ";", 0) && matches("*.c,*.txt", ";,", 0));
        assert!(!matches("", ";", 0) && !matches(";", ";", 0));
    }
}
