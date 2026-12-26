// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Copy, move, delete and make folder with at least one side on a server
//! (upstream `uwfxplugincopy*operation.pas` with the plugin's `FsGetFileW`,
//! `FsPutFileW`, `FsRenMovFileW`, `ftpfunc.pas`).
//!
//! One engine for download, upload and server to server: the data passes
//! through a block at a time, so a copy between servers needs no temporary
//! file. A connection that breaks ends the current file with a question;
//! "Retry" connects again.

use dc_core::journal::{Action, Area};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs, io,
    io::{Read as _, Seek as _, Write as _},
    path::{Path, PathBuf},
    time::SystemTime,
};

use dc_core::{
    Control, EntryKind, FileEntry, OpContext, OpError, OpOutcome, Operation, Progress,
    ask::{Choice, Question},
    options::{DirExists, Symlinks},
};
use dc_vfs_local::{
    CopyOptions,
    chmod::{MODE_BITS, try_change},
    conflict::{FileConflicts, Resolution, TargetTree, ask_error},
    rename::{BatchRenameOperation, RenameTree},
};

use crate::{
    network::Network,
    server::{Protocol, Server, normalize},
    session::{Lease, Reader, Writer, is_connection_error},
};

/// Folders inside folders, at most: ends link loops.
const MAX_DEPTH: usize = 100;
/// Bytes read from a local file at once.
const BLOCK: usize = 256 * 1024;

/// A directory, here or on a server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// A local directory.
    Local(PathBuf),
    /// A directory of a server.
    Remote(Server, PathBuf),
}

impl Place {
    fn path(&self) -> &Path {
        match self {
            Self::Local(path) | Self::Remote(_, path) => path,
        }
    }

    /// `rel` below it.
    fn join(&self, rel: &Path) -> Self {
        match self {
            Self::Local(path) => Self::Local(path.join(rel)),
            Self::Remote(server, path) => Self::Remote(server.clone(), normalize(&path.join(rel))),
        }
    }

    /// For questions and progress.
    fn show(&self, path: &Path) -> PathBuf {
        match self {
            Self::Local(_) => path.to_owned(),
            Self::Remote(server, _) => format!("{server}{}", dc_core::slashes(path)).into(),
        }
    }

    /// Whether a rename gets from here to `other`: not from one Windows
    /// share to another.
    fn same_volume(&self, other: &Self) -> bool {
        let share = |place: &Self| match place {
            Self::Remote(server, path) if server.protocol == Protocol::Smb => {
                path.components().nth(1).map(|c| c.as_os_str().to_owned())
            }
            _ => None,
        };
        self.same_tree(other) && share(self) == share(other)
    }

    fn same_tree(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Local(_), Self::Local(_)) => true,
            (Self::Remote(a, _), Self::Remote(b, _)) => a == b,
            _ => false,
        }
    }
}

/// One side of a transfer: the same steps on the local disk or a server.
struct End {
    place: Place,
    network: Network,
    control: Control,
    lease: Option<Lease>,
    /// Folders of a server already listed, by path.
    listed: HashMap<PathBuf, HashMap<OsString, FileEntry>>,
}

enum Source {
    Local(fs::File),
    Remote(Reader),
}

enum Sink {
    /// Written under another name and renamed at the end, so a broken
    /// transfer never costs the file it would have replaced.
    Local {
        file: fs::File,
        part: PathBuf,
    },
    /// The end of a file that was there.
    LocalEnd {
        file: fs::File,
        add: Add,
    },
    Remote(Writer),
    RemoteEnd(Writer),
}

/// Writing to the end of an existing file.
#[derive(Clone, Copy)]
struct Add {
    /// Only what the target lacks.
    resume: bool,
    /// The target's length before.
    at: u64,
}

impl End {
    fn new(network: &Network, place: &Place, control: &Control) -> Self {
        Self {
            place: place.clone(),
            network: network.clone(),
            control: control.clone(),
            lease: None,
            listed: HashMap::new(),
        }
    }

    /// The connection; a new one when the last broke.
    fn lease(&mut self) -> io::Result<&mut Lease> {
        let Place::Remote(server, _) = &self.place else {
            return Err(io::Error::other("a local folder has no connection"));
        };
        if self.lease.as_ref().is_some_and(|lease| lease.broken) {
            self.lease = None;
        }
        match &mut self.lease {
            Some(lease) => Ok(lease),
            none => Ok(none.insert(self.network.lease(server, &self.control)?)),
        }
    }

    fn is_local(&self) -> bool {
        matches!(self.place, Place::Local(_))
    }

    fn list(&mut self, dir: &Path) -> io::Result<Vec<FileEntry>> {
        if !self.is_local() {
            return self.lease()?.list(dir);
        }
        let mut entries = Vec::new();
        for entry in fs::read_dir(dir)? {
            entries.push(dc_vfs_local::stat_entry(&entry?.path())?);
        }
        Ok(entries)
    }

    /// What is at `path`. On a server its folder is listed once.
    fn look(&mut self, path: &Path) -> io::Result<Option<FileEntry>> {
        if self.is_local() {
            return match dc_vfs_local::stat_entry(path) {
                Ok(entry) => Ok(Some(entry)),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(err) => Err(err),
            };
        }
        let parent = path.parent().unwrap_or(Path::new("/"));
        if !self.listed.contains_key(parent) {
            let entries = match self.list(parent) {
                // Nothing can be in a folder that is not there.
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
                entries => entries?,
            };
            let entries = entries.into_iter().map(|e| (e.name.clone(), e)).collect();
            self.listed.insert(parent.to_owned(), entries);
        }
        Ok(self.listed[parent]
            .get(path.file_name().unwrap_or_default())
            .cloned())
    }

    /// A better time for `path` than its listing had.
    fn exact_time(&mut self, path: &Path) -> io::Result<Option<SystemTime>> {
        match &self.place {
            Place::Remote(server, _) if server.protocol != Protocol::Sftp => {
                self.lease()?.exact_time(path)
            }
            _ => Ok(None),
        }
    }

    /// Remembers what an own step changed.
    fn put(&mut self, path: &Path, entry: Option<FileEntry>) {
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
            && let Some(listed) = self.listed.get_mut(parent)
        {
            match entry {
                Some(entry) => listed.insert(name.to_owned(), entry),
                None => listed.remove(name),
            };
        }
    }

    fn mkdir(&mut self, path: &Path) -> io::Result<()> {
        if self.is_local() {
            return fs::create_dir(path);
        }
        self.lease()?.mkdir(path)?;
        self.listed.insert(path.to_owned(), HashMap::new());
        self.put(path, Some(plain_entry(path, EntryKind::Dir)));
        Ok(())
    }

    fn rmdir(&mut self, path: &Path) -> io::Result<()> {
        if self.is_local() {
            dc_vfs_local::remove_dir(path)
        } else {
            self.lease()?.rmdir(path)?;
            self.put(path, None);
            Ok(())
        }
    }

    fn remove(&mut self, path: &Path) -> io::Result<()> {
        if self.is_local() {
            dc_vfs_local::remove_file(path)
        } else {
            self.lease()?.remove(path)?;
            self.put(path, None);
            Ok(())
        }
    }

    fn symlink(&mut self, link: &Path, target: &Path) -> io::Result<()> {
        if !self.is_local() {
            return self.lease()?.symlink(link, target);
        }
        dc_vfs_local::make_symlink(target, link, None)
    }

    fn set_attributes(
        &mut self,
        path: &Path,
        modified: Option<SystemTime>,
        mode: Option<u32>,
    ) -> io::Result<()> {
        if !self.is_local() {
            return self.lease()?.set_attributes(path, modified, mode);
        }
        // The time first: a read-only mode would forbid it.
        if let Some(modified) = modified {
            dc_vfs_local::set_modified(path, modified)?;
        }
        #[cfg(unix)]
        if let Some(mode) = mode {
            use std::os::unix::fs::PermissionsExt as _;
            // Never set-user-id and the like from a server.
            fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o777))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        Ok(())
    }

    fn open_read(&mut self, path: &Path) -> io::Result<Source> {
        if self.is_local() {
            return Ok(Source::Local(fs::File::open(path)?));
        }
        Ok(Source::Remote(self.lease()?.open_read(path)?))
    }

    /// The next block; empty at the end.
    fn read(&mut self, source: &mut Source) -> io::Result<Vec<u8>> {
        match source {
            Source::Local(file) => {
                let mut data = Vec::with_capacity(BLOCK);
                io::Read::by_ref(file)
                    .take(BLOCK as u64)
                    .read_to_end(&mut data)?;
                Ok(data)
            }
            Source::Remote(reader) => self.current()?.read(reader),
        }
    }

    /// The connection a file is open on: never a new one.
    fn current(&mut self) -> io::Result<&mut Lease> {
        self.lease
            .as_mut()
            .ok_or_else(|| io::ErrorKind::NotConnected.into())
    }

    fn close_read(&mut self, source: Source) -> io::Result<()> {
        match source {
            Source::Local(_) => Ok(()),
            Source::Remote(reader) => self.current()?.close_read(reader),
        }
    }

    fn abandon_read(&mut self, source: Source) {
        if let (Source::Remote(reader), Some(lease)) = (source, &mut self.lease) {
            lease.abandon_read(reader);
            // An FTP connection is stuck in the transfer.
            self.lease = None;
        }
    }

    fn open_write(&mut self, path: &Path) -> io::Result<Sink> {
        if !self.is_local() {
            return Ok(Sink::Remote(self.lease()?.open_write(path)?));
        }
        let name = path.file_name().unwrap_or_default();
        for n in 0..1000 {
            let mut part = OsString::from(".");
            part.push(name);
            part.push(format!(".{n}.part"));
            let part = path.with_file_name(part);
            match fs::File::create_new(&part) {
                Ok(file) => return Ok(Sink::Local { file, part }),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    /// [`Self::open_read`] from the byte `at` on.
    fn open_read_at(&mut self, path: &Path, at: u64) -> io::Result<Source> {
        if at == 0 {
            return self.open_read(path);
        }
        if !self.is_local() {
            return Ok(Source::Remote(self.lease()?.open_read_at(path, at)?));
        }
        let mut file = fs::File::open(path)?;
        file.seek(io::SeekFrom::Start(at))?;
        Ok(Source::Local(file))
    }

    /// How long the file is now.
    fn length(&mut self, path: &Path) -> io::Result<u64> {
        if self.is_local() {
            return Ok(fs::metadata(path)?.len());
        }
        Ok(self.lease()?.stat(path)?.size)
    }

    /// Opens the end of `path`. Also how much is there already of what an
    /// earlier try added.
    fn open_end(&mut self, path: &Path, add: Add) -> io::Result<(Sink, u64)> {
        let now = self.length(path)?;
        if now < add.at {
            return Err(io::Error::other("the file became shorter"));
        }
        match &self.place {
            Place::Local(_) => {
                let mut file = fs::OpenOptions::new().write(true).open(path)?;
                file.set_len(add.at)?;
                file.seek(io::SeekFrom::End(0))?;
                Ok((Sink::LocalEnd { file, add }, 0))
            }
            Place::Remote(server, _) => {
                // SFTP writes the same place again; FTP and a shell only
                // know the end.
                let more = server.protocol.is_ftp() || server.protocol == Protocol::Scp;
                let writer = self.lease()?.open_write_at(path, add.at)?;
                Ok((Sink::RemoteEnd(writer), if more { now - add.at } else { 0 }))
            }
        }
    }

    fn write(&mut self, sink: &mut Sink, data: &[u8]) -> io::Result<()> {
        match sink {
            Sink::Local { file, .. } | Sink::LocalEnd { file, .. } => file.write_all(data),
            Sink::Remote(writer) | Sink::RemoteEnd(writer) => self.current()?.write(writer, data),
        }
    }

    fn close_write(&mut self, sink: Sink, path: &Path) -> io::Result<()> {
        match sink {
            Sink::Local { file, part } => {
                drop(file);
                fs::rename(&part, path).inspect_err(|_| {
                    let _ = fs::remove_file(&part);
                })
            }
            Sink::LocalEnd { .. } => Ok(()),
            Sink::Remote(writer) | Sink::RemoteEnd(writer) => self.current()?.close_write(writer),
        }
    }

    /// Gives up a file in the middle; what is there of it goes.
    fn abandon_write(&mut self, sink: Sink, path: &Path) {
        match sink {
            Sink::Local { part, .. } => {
                let _ = fs::remove_file(part);
            }
            Sink::LocalEnd { file, add } => {
                if !add.resume
                    && let Err(err) = file.set_len(add.at)
                {
                    tracing::warn!(path = %path.display(), "partly appended: {err}");
                }
            }
            Sink::RemoteEnd(writer) => {
                if let Some(lease) = &mut self.lease {
                    lease.abandon_write(writer);
                }
                self.lease = None;
            }
            Sink::Remote(writer) => {
                if let Some(lease) = &mut self.lease {
                    lease.abandon_write(writer);
                }
                self.lease = None;
                self.put(path, None);
                // Cancelled means now: no new connection for tidying up.
                if !self.control.is_cancelled()
                    && let Err(err) = self.lease().and_then(|lease| lease.remove(path))
                {
                    tracing::debug!(path = %path.display(), "partial file stays: {err}");
                }
            }
        }
    }
}

/// [`FileConflicts`] on an [`End`]; the folder of the target is listed by
/// then.
struct Tree<'a>(RefCell<&'a mut End>);

impl TargetTree for Tree<'_> {
    fn exists(&self, path: &Path) -> bool {
        // When in doubt the name is taken.
        self.0.borrow_mut().look(path).map_or(true, |e| e.is_some())
    }

    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        rename(self.0.get_mut(), from, to)
    }

    fn show(&self, path: &Path) -> PathBuf {
        self.0.borrow().place.show(path)
    }
}

impl RenameTree for Tree<'_> {
    fn look(&mut self, path: &Path) -> io::Result<Option<FileEntry>> {
        let end = self.0.get_mut();
        let Some(entry) = end.look(path)? else {
            return Ok(None);
        };
        // "Overwrite older" must not go by a rough listing.
        let exact = end.exact_time(path)?;
        Ok(Some(FileEntry {
            modified: exact.or(entry.modified),
            ..entry
        }))
    }

    fn same_file(&self, a: &Path, b: &Path) -> bool {
        a == b
    }

    fn clear(&mut self, path: &Path) -> io::Result<()> {
        self.0.get_mut().remove(path)
    }
}

/// Renames many files on a server at once.
pub struct RenameRemoteOperation {
    network: Network,
    server: Server,
    renames: BatchRenameOperation,
}

impl RenameRemoteOperation {
    /// Does `renames`, whose paths are the server's.
    pub fn new(network: Network, server: Server, renames: BatchRenameOperation) -> Self {
        Self {
            network,
            server,
            renames,
        }
    }
}

impl Operation for RenameRemoteOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.set_area(Area::Remote);
        let place = Place::Remote(self.server.clone(), "/".into());
        let mut end = End::new(&self.network, &place, ctx.control());
        self.renames.run_in(&mut Tree(RefCell::new(&mut end)), ctx)
    }
}

/// Changes permissions and times on a server.
pub struct ChangeRemoteModeOperation {
    network: Network,
    dir: Place,
    names: Vec<OsString>,
    set: u32,
    clear: u32,
    recursive: bool,
    modified: Option<SystemTime>,
}

impl ChangeRemoteModeOperation {
    /// Sets the permission bits `set` and clears `clear` on `names` of
    /// `dir`, and below them when `recursive`. Links are left alone.
    pub fn new(
        network: Network,
        server: Server,
        dir: PathBuf,
        names: Vec<OsString>,
        (set, clear): (u32, u32),
        recursive: bool,
    ) -> Self {
        Self {
            network,
            dir: Place::Remote(server, dir),
            names,
            set: set & MODE_BITS,
            clear: clear & MODE_BITS & !set,
            recursive,
            modified: None,
        }
    }

    /// Sets the modification time too.
    pub fn with_modified(mut self, modified: Option<SystemTime>) -> Self {
        self.modified = modified;
        self
    }
}

impl Operation for ChangeRemoteModeOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.set_area(Area::Remote);
        let mut end = End::new(&self.network, &self.dir, ctx.control());
        let ftp = matches!(&self.dir, Place::Remote(server, _) if server.protocol.is_ftp());
        let mut skip_errors = false;
        let mut complete = true;
        let mut progress = Progress::default();
        let mut pending: Vec<PathBuf> = self.names.iter().rev().map(PathBuf::from).collect();
        progress.total_files = pending.len() as u64;
        while let Some(rel) = pending.pop() {
            ctx.check()?;
            let path = self.dir.join(&rel).path().to_owned();
            let show = self.dir.show(&path);
            progress.current_from = show.clone();
            ctx.progress(&progress);
            let mut below = Vec::new();
            complete &= try_change(ctx, &show, &mut skip_errors, || {
                let entry = end.look(&path)?.ok_or(io::ErrorKind::NotFound)?;
                if entry.is_symlink() {
                    return Ok(());
                }
                if self.recursive && entry.kind == EntryKind::Dir {
                    // Before the change, which may forbid it.
                    below = end.list(&path)?;
                }
                let old = entry.mode.map(|mode| mode & MODE_BITS);
                let new = match old {
                    Some(old) => Some((old | self.set) & !self.clear).filter(|&new| new != old),
                    None if self.set | self.clear != 0 => {
                        return Err(io::Error::other("the server does not say its permissions"));
                    }
                    None => None,
                };
                if ftp && new.is_some_and(|new| new & 0o7000 != 0) {
                    return Err(io::Error::other(
                        "FTP cannot set or keep the set-ID and sticky bits",
                    ));
                }
                if new.is_some() || self.modified.is_some() {
                    end.set_attributes(&path, self.modified, new)?;
                }
                Ok(())
            })?;
            progress.done_files += 1;
            progress.total_files += below.len() as u64;
            pending.extend(below.into_iter().rev().map(|entry| rel.join(entry.name)));
        }
        ctx.progress_now(&progress);
        Ok(OpOutcome { complete })
    }
}

fn rename(end: &mut End, from: &Path, to: &Path) -> io::Result<()> {
    if end.is_local() {
        return fs::rename(from, to);
    }
    end.lease()?.rename(from, to)?;
    let moved = end.look(from).ok().flatten();
    end.put(from, None);
    end.put(
        to,
        moved.map(|entry| FileEntry {
            name: to.file_name().unwrap_or_default().to_owned(),
            ..entry
        }),
    );
    Ok(())
}

fn plain_entry(path: &Path, kind: EntryKind) -> FileEntry {
    FileEntry {
        name: path.file_name().unwrap_or_default().to_owned(),
        kind,
        size: 0,
        modified: None,
        accessed: None,
        created: None,
        mode: None,
        uid: None,
        gid: None,
        attributes: None,
    }
}

/// What to do with a link.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Links {
    Follow,
    Keep,
}

/// Something to transfer or delete.
struct Item {
    /// Below the source directory.
    rel: PathBuf,
    entry: FileEntry,
    /// The selected entry it belongs to, by index.
    top: usize,
}

/// Copies or moves entries when a server is involved.
pub struct TransferOperation {
    network: Network,
    from: Place,
    names: Vec<OsString>,
    to: Place,
    new_name: Option<OsString>,
    move_: bool,
    options: CopyOptions,
}

impl TransferOperation {
    /// Copies (or, with `move_`, moves) the entries `names` of `from` into
    /// `to`. `names` may be relative paths (flat view); what they name lands
    /// directly in `to`. `new_name` renames a single one.
    pub fn new(
        network: Network,
        from: Place,
        names: Vec<OsString>,
        to: Place,
        new_name: Option<OsString>,
        move_: bool,
        options: CopyOptions,
    ) -> Self {
        Self {
            network,
            from,
            names,
            to,
            new_name,
            move_,
            options,
        }
    }
}

struct Transfer<'a> {
    ctx: &'a mut OpContext,
    from: End,
    to: End,
    options: CopyOptions,
    symlinks: Symlinks,
    conflicts: FileConflicts,
    dir_exists: DirExists,
    skip_errors: bool,
    skip_links: bool,
    skip_same: bool,
    complete: bool,
    progress: Progress,
}

impl Operation for TransferOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.set_area(Area::Remote);
        let control = ctx.control().clone();
        let mut t = Transfer {
            from: End::new(&self.network, &self.from, &control),
            to: End::new(&self.network, &self.to, &control),
            ctx,
            symlinks: if self.move_ {
                // As locally: a move never follows links.
                Symlinks::DontFollow
            } else {
                self.options.symlinks
            },
            conflicts: FileConflicts {
                file_exists: self.options.file_exists,
                duplicate_rename: self.options.duplicate_rename,
                append: false,
            },
            dir_exists: self.options.dir_exists,
            options: self.options.clone(),
            skip_errors: false,
            skip_links: false,
            skip_same: false,
            complete: true,
            progress: Progress::default(),
        };
        // A selected entry's new path below the target.
        let targets: Vec<PathBuf> = self
            .names
            .iter()
            .map(|name| match &self.new_name {
                Some(new_name) => new_name.into(),
                None => Path::new(name).file_name().unwrap_or(name).into(),
            })
            .collect();
        if self.from.same_tree(&self.to) {
            for name in &self.names {
                let source = self.from.join(Path::new(name));
                if self.to.path().starts_with(source.path()) {
                    return Err(OpError::Invalid(format!(
                        "{}: cannot copy a folder into itself",
                        name.display()
                    )));
                }
            }
            if self.move_ && self.from.same_volume(&self.to) {
                return t.rename_all(&self.names, &targets);
            }
        }
        t.run(&self.names, &targets, self.move_)
    }
}

impl Transfer<'_> {
    /// Asks about `err` at `path`: whether to try again. `Err` when the
    /// user cancelled, which also ends steps with an error.
    fn failed(
        &mut self,
        path: PathBuf,
        action: &'static str,
        err: &io::Error,
    ) -> Result<bool, OpError> {
        self.ctx.check()?;
        if crate::runtime::is_cancelled(err) {
            // No was said to a question of the connection.
            return Err(OpError::Aborted);
        }
        let retry = ask_error(self.ctx, &mut self.skip_errors, &path, action, err)?;
        self.complete &= retry;
        Ok(retry)
    }

    /// Runs `step` until it works; `None` when skipped.
    fn attempt<T>(
        &mut self,
        show: &Path,
        action: &'static str,
        mut step: impl FnMut(&mut Self) -> io::Result<T>,
    ) -> Result<Option<T>, OpError> {
        loop {
            self.ctx.check()?;
            match step(self) {
                Ok(value) => return Ok(Some(value)),
                Err(err) => {
                    if !self.failed(show.to_owned(), action, &err)? {
                        return Ok(None);
                    }
                }
            }
        }
    }

    /// Move within one server: renames.
    fn rename_all(
        &mut self,
        names: &[OsString],
        targets: &[PathBuf],
    ) -> Result<OpOutcome, OpError> {
        self.progress.total_files = names.len() as u64;
        for (name, target) in names.iter().zip(targets) {
            let source = self.from.place.join(Path::new(name)).path().to_owned();
            let target = self.to.place.join(target).path().to_owned();
            self.progress.current_from = self.from.place.show(&source);
            self.progress.current_to = self.to.place.show(&target);
            self.ctx.progress(&self.progress);
            self.rename_one(&source, target)?;
            self.progress.done_files += 1;
        }
        self.ctx.progress_now(&self.progress);
        Ok(OpOutcome {
            complete: self.complete,
        })
    }

    fn rename_one(&mut self, source: &Path, mut target: PathBuf) -> Result<(), OpError> {
        let show = self.from.place.show(source);
        if source == target {
            return self.same_file(&show);
        }
        let Some(entry) = self.attempt(&show, "read", |t| {
            t.to.look(source)?
                .ok_or_else(|| io::ErrorKind::NotFound.into())
        })?
        else {
            return Ok(());
        };
        let is_dir = entry.kind == EntryKind::Dir;
        match self.clear_the_way(source, &entry, is_dir, false, &mut target)? {
            Way::Free => {}
            Way::Merge => {
                // Servers cannot merge folders.
                let err = io::Error::other("a folder with this name is in the way");
                let shown = self.to.place.show(&target);
                self.complete = false;
                self.ask_skip(&shown, "move", &err)?;
                return Ok(());
            }
            Way::Skip | Way::Add { .. } => return Ok(()),
        }
        if self
            .attempt(&show, "rename", |t| rename(&mut t.to, source, &target))?
            .is_some()
        {
            let shown = self.to.place.show(&target);
            self.ctx.done(Action::Move, &show, Some(&shown));
        }
        Ok(())
    }

    /// A problem where trying again does not help.
    fn ask_skip(
        &mut self,
        path: &Path,
        action: &'static str,
        err: &io::Error,
    ) -> Result<(), OpError> {
        self.complete = false;
        self.ctx.failed(action, path, err);
        if self.skip_errors {
            return Ok(());
        }
        let answer = self.ctx.ask(Question {
            choices: vec![Choice::Skip, Choice::SkipAll, Choice::Abort],
            default: Choice::Skip,
            on_close: Choice::Abort,
            ..Question::error(path.to_owned(), action, err)
        });
        self.ctx.check()?;
        match answer.choice {
            Choice::Skip => Ok(()),
            Choice::SkipAll => {
                self.skip_errors = true;
                Ok(())
            }
            _ => Err(OpError::Aborted),
        }
    }

    fn same_file(&mut self, show: &Path) -> Result<(), OpError> {
        self.complete = false;
        if self.skip_same {
            return Ok(());
        }
        let answer = self.ctx.ask(Question::same_file(show.to_owned()));
        self.ctx.check()?;
        match answer.choice {
            Choice::Abort => Err(OpError::Aborted),
            Choice::SkipAll => {
                self.skip_same = true;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Looks what is at `target` and applies the rules or asks.
    fn clear_the_way(
        &mut self,
        source: &Path,
        entry: &FileEntry,
        is_dir: bool,
        append: bool,
        target: &mut PathBuf,
    ) -> Result<Way, OpError> {
        let show = &self.from.place.show(source);
        loop {
            let shown = self.to.place.show(target);
            let path = target.clone();
            let Some(existing) = self.attempt(&shown, "read", |t| t.to.look(&path))? else {
                return Ok(Way::Skip);
            };
            let Some(existing) = existing else {
                return Ok(Way::Free);
            };
            if existing.is_dir_like() && (is_dir || existing.kind == EntryKind::Dir) {
                return self.dir_exists(show, &shown, is_dir);
            }
            if is_dir {
                let err = io::Error::other("a file with this name is in the way");
                self.ask_skip(&shown, "create directory", &err)?;
                return Ok(Way::Skip);
            }
            // "Overwrite older" must not go by a listing that only knows
            // the minute or the day.
            let exact = self.attempt(&shown, "read", |t| t.to.exact_time(&path))?;
            let facts = (existing.size, exact.flatten().or(existing.modified));
            let same_server = self.from.place.same_tree(&self.to.place);
            let exact = self.attempt(show, "read", |t| {
                // A rename only has the one connection.
                let end = if same_server { &mut t.to } else { &mut t.from };
                end.exact_time(source)
            })?;
            let entry = &FileEntry {
                modified: exact.flatten().or(entry.modified),
                ..entry.clone()
            };
            self.conflicts.append =
                append && entry.kind == EntryKind::File && existing.kind == EntryKind::File;
            let resolution = self.conflicts.resolve_in(
                &mut Tree(RefCell::new(&mut self.to)),
                self.ctx,
                show,
                entry,
                target,
                facts,
            );
            self.conflicts.append = false;
            match resolution? {
                Resolution::Add { resume } => return Ok(Way::Add { resume }),
                Resolution::Skip => {
                    self.complete = false;
                    return Ok(Way::Skip);
                }
                Resolution::Renamed => {}
                Resolution::Overwrite => {
                    // Never write through a link; and a rename needs the
                    // name free.
                    let path = target.clone();
                    let replaces = entry.is_symlink() || self.from.place.same_tree(&self.to.place);
                    if existing.is_symlink() || replaces {
                        let removed = self.attempt(&shown, "delete", |t| t.to.remove(&path))?;
                        if removed.is_none() {
                            return Ok(Way::Skip);
                        }
                    }
                    return Ok(Way::Free);
                }
            }
        }
    }

    fn dir_exists(&mut self, show: &Path, shown: &Path, can_merge: bool) -> Result<Way, OpError> {
        let merge = match self.dir_exists {
            DirExists::Skip => false,
            DirExists::CopyInto if can_merge => true,
            _ => {
                let question = Question::dir_exists(shown.to_owned(), show.to_owned(), can_merge);
                let answer = self.ctx.ask(question);
                self.ctx.check()?;
                match answer.choice {
                    Choice::CopyInto => true,
                    Choice::CopyIntoAll => {
                        self.dir_exists = DirExists::CopyInto;
                        true
                    }
                    Choice::SkipAll => {
                        self.dir_exists = DirExists::Skip;
                        false
                    }
                    Choice::Cancel => return Err(OpError::Aborted),
                    _ => false,
                }
            }
        };
        if merge {
            Ok(Way::Merge)
        } else {
            self.complete = false;
            Ok(Way::Skip)
        }
    }

    /// Copy, and for a move delete what was copied.
    fn run(
        &mut self,
        names: &[OsString],
        targets: &[PathBuf],
        move_: bool,
    ) -> Result<OpOutcome, OpError> {
        let items = self.collect(names)?;
        for item in &items {
            if item.entry.kind != EntryKind::Dir {
                self.progress.total_files += 1;
                self.progress.total_bytes += item.entry.size;
            }
        }
        // Where each folder went; a folder missing here was skipped, and
        // everything in it is too.
        let mut dirs: HashMap<&Path, PathBuf> = HashMap::new();
        let mut made: Vec<(PathBuf, &FileEntry)> = Vec::new();
        // Source folders that still hold something.
        let mut kept: HashSet<&Path> = HashSet::new();
        for item in &items {
            self.ctx.check()?;
            let top = Path::new(&names[item.top]);
            let target = if item.rel == top {
                self.to.place.join(&targets[item.top]).path().to_owned()
            } else {
                match item.rel.parent().and_then(|parent| dirs.get(parent)) {
                    Some(parent) => parent.join(item.rel.file_name().unwrap_or_default()),
                    None => {
                        if item.entry.kind != EntryKind::Dir {
                            self.progress.done_files += 1;
                            self.progress.done_bytes += item.entry.size;
                        }
                        keep(&mut kept, &item.rel);
                        continue;
                    }
                }
            };
            if item.entry.kind == EntryKind::Dir {
                match self.make_dir(item, target)? {
                    Some((target, new)) => {
                        if new {
                            made.push((target.clone(), &item.entry));
                        }
                        dirs.insert(&item.rel, target);
                    }
                    None => keep(&mut kept, &item.rel),
                }
                continue;
            }
            let source = self.from.place.join(&item.rel).path().to_owned();
            let done = self.file(item, &source, target)?;
            if !done {
                self.complete = false;
                keep(&mut kept, &item.rel);
            } else if move_ {
                let show = self.from.place.show(&source);
                if self
                    .attempt(&show, "delete", |t| t.from.remove(&source))?
                    .is_none()
                {
                    keep(&mut kept, &item.rel);
                } else {
                    self.ctx.done(Action::Delete, &show, None);
                }
            }
        }
        // Deepest first, after their contents changed them.
        for (path, entry) in made.iter().rev() {
            let (modified, mode) = self.attributes(entry);
            if let Err(err) = self.to.set_attributes(path, modified, mode) {
                self.ctx.check()?;
                tracing::debug!(path = %path.display(), "folder attributes: {err}");
            }
        }
        if move_ {
            for item in items.iter().rev() {
                if item.entry.kind == EntryKind::Dir && !kept.contains(item.rel.as_path()) {
                    let source = self.from.place.join(&item.rel).path().to_owned();
                    let show = self.from.place.show(&source);
                    self.attempt(&show, "delete", |t| t.from.rmdir(&source))?;
                }
            }
        }
        self.ctx.progress_now(&self.progress);
        Ok(OpOutcome {
            complete: self.complete,
        })
    }

    /// What to carry over of `entry`.
    fn attributes(&self, entry: &FileEntry) -> (Option<SystemTime>, Option<u32>) {
        (
            entry.modified.filter(|_| self.options.attributes.times),
            entry
                .mode
                .filter(|m| self.options.attributes.mode && m & 0o777 != 0),
        )
    }

    /// Everything selected, folders before their contents.
    fn collect(&mut self, names: &[OsString]) -> Result<Vec<Item>, OpError> {
        let mut items = Vec::new();
        for (top, name) in names.iter().enumerate() {
            let rel = PathBuf::from(name);
            let path = self.from.place.join(&rel).path().to_owned();
            let show = self.from.place.show(&path);
            let entry = self.attempt(&show, "read", |t| {
                t.from
                    .look(&path)?
                    .ok_or_else(|| io::ErrorKind::NotFound.into())
            })?;
            if let Some(entry) = entry {
                self.collect_item(Item { rel, entry, top }, 0, &mut items)?;
            }
        }
        Ok(items)
    }

    fn collect_item(
        &mut self,
        mut item: Item,
        depth: usize,
        items: &mut Vec<Item>,
    ) -> Result<(), OpError> {
        let path = self.from.place.join(&item.rel).path().to_owned();
        let show = self.from.place.show(&path);
        if let EntryKind::Symlink { target_is_dir, .. } = item.entry.kind {
            match self.links(&show)? {
                None => return Ok(()),
                Some(Links::Keep) => {}
                Some(Links::Follow) => {
                    // The size is only known while reading.
                    item.entry = plain_entry(
                        &item.rel,
                        if target_is_dir == Some(true) {
                            EntryKind::Dir
                        } else {
                            EntryKind::File
                        },
                    );
                }
            }
        }
        if item.entry.kind != EntryKind::Dir {
            items.push(item);
            return Ok(());
        }
        if depth >= MAX_DEPTH {
            let err = io::Error::other("too many folders inside each other (a link loop?)");
            return self.ask_skip(&show, "read", &err);
        }
        let Some(entries) = self.attempt(&show, "read", |t| t.from.list(&path))? else {
            return Ok(());
        };
        let (rel, top) = (item.rel.clone(), item.top);
        items.push(item);
        for entry in entries {
            let rel = rel.join(&entry.name);
            self.collect_item(Item { rel, entry, top }, depth + 1, items)?;
        }
        Ok(())
    }

    /// Follow the link at `show`? `None`: leave it out.
    fn links(&mut self, show: &Path) -> Result<Option<Links>, OpError> {
        match self.symlinks {
            Symlinks::Follow => return Ok(Some(Links::Follow)),
            Symlinks::DontFollow => return Ok(Some(Links::Keep)),
            Symlinks::Ask => {}
        }
        let answer = self.ctx.ask(Question::follow_symlink(show.to_owned()));
        self.ctx.check()?;
        Ok(Some(match answer.choice {
            Choice::Yes => Links::Follow,
            Choice::All => {
                self.symlinks = Symlinks::Follow;
                Links::Follow
            }
            Choice::SkipAll => {
                self.symlinks = Symlinks::DontFollow;
                Links::Keep
            }
            _ => Links::Keep,
        }))
    }

    /// The folder for `item`, and whether it is new.
    fn make_dir(
        &mut self,
        item: &Item,
        mut target: PathBuf,
    ) -> Result<Option<(PathBuf, bool)>, OpError> {
        let source = self.from.place.join(&item.rel).path().to_owned();
        match self.clear_the_way(&source, &item.entry, true, false, &mut target)? {
            Way::Skip | Way::Add { .. } => Ok(None),
            Way::Merge => Ok(Some((target, false))),
            Way::Free => {
                let shown = self.to.place.show(&target);
                let made = self.attempt(&shown, "create directory", |t| t.to.mkdir(&target))?;
                if made.is_some() {
                    self.ctx.done(Action::MakeDir, &shown, None);
                }
                Ok(made.map(|()| (target, true)))
            }
        }
    }

    /// One file or link; whether it arrived.
    fn file(&mut self, item: &Item, source: &Path, mut target: PathBuf) -> Result<bool, OpError> {
        let show = self.from.place.show(source);
        self.progress.current_from = show.clone();
        self.progress.current_to = self.to.place.show(&target);
        self.progress.current_total_bytes = item.entry.size;
        self.progress.current_done_bytes = 0;
        self.ctx.progress(&self.progress);
        let before = self.progress.done_bytes;
        let result = self.file_inner(item, source, &show, &mut target);
        if matches!(result, Ok(true)) {
            let shown = self.to.place.show(&target);
            self.ctx.done(Action::Copy, &show, Some(&shown));
        }
        self.progress.done_files += 1;
        self.progress.done_bytes = before + item.entry.size;
        self.ctx.progress(&self.progress);
        result
    }

    fn file_inner(
        &mut self,
        item: &Item,
        source: &Path,
        show: &Path,
        target: &mut PathBuf,
    ) -> Result<bool, OpError> {
        if item.entry.kind == EntryKind::Special {
            tracing::debug!(path = %show.display(), "special file not copied");
            return Ok(false);
        }
        if self.from.place.same_tree(&self.to.place) && source == target {
            if !self.options.auto_rename_itself {
                self.same_file(show)?;
                return Ok(false);
            }
            // `cm_CopySamePanel`: a copy next to it.
            let path = target.clone();
            if self.attempt(show, "read", |t| t.to.look(&path))?.is_none() {
                return Ok(false);
            }
            let tree = Tree(RefCell::new(&mut self.to));
            *target = dc_core::names::next_copy_name(
                target,
                false,
                self.options.duplicate_rename,
                |path| tree.exists(path),
            );
        }
        let way = self.clear_the_way(source, &item.entry, false, true, target)?;
        let shown = self.to.place.show(target);
        let add = match way {
            Way::Free => None,
            Way::Add { resume } => {
                // The listing may be old.
                let path = target.clone();
                let Some(at) = self.attempt(&shown, "read", |t| t.to.length(&path))? else {
                    return Ok(false);
                };
                Some(Add { resume, at })
            }
            Way::Merge | Way::Skip => return Ok(false),
        };
        self.progress.current_to = shown.clone();
        if let EntryKind::Symlink { target: text, .. } = &item.entry.kind {
            if self.skip_links {
                return Ok(false);
            }
            return match self.to.symlink(target, text) {
                Ok(()) => {
                    self.to.put(target, Some(item.entry.clone()));
                    Ok(true)
                }
                Err(err) => {
                    self.ctx.check()?;
                    self.ask_skip(&shown, "create link", &err)?;
                    self.skip_links |= err.kind() == io::ErrorKind::Unsupported;
                    Ok(false)
                }
            };
        }
        let before = self.progress.done_bytes;
        loop {
            self.ctx.check()?;
            self.progress.done_bytes = before;
            self.progress.current_done_bytes = 0;
            match self.stream(source, target, add)? {
                Ok(()) => break,
                Err((path, action, err)) => {
                    let path = if path { shown.as_path() } else { show };
                    if !self.failed(path.to_owned(), action, &err)? {
                        return Ok(false);
                    }
                }
            }
        }
        let name = target.file_name().unwrap_or_default().to_owned();
        self.to.put(
            target,
            Some(FileEntry {
                name,
                size: match add {
                    Some(Add { resume: false, at }) => at + item.entry.size,
                    _ => item.entry.size,
                },
                ..item.entry.clone()
            }),
        );
        let (mut modified, mode) = self.attributes(&item.entry);
        if modified.is_some()
            && let Some(lease) = &mut self.from.lease
            && let Ok(Some(exact)) = lease.exact_time(source)
        {
            modified = Some(exact);
        }
        if let Err(err) = self.to.set_attributes(target, modified, mode) {
            // Upstream's plugin does not report this either; many FTP
            // servers cannot do it.
            self.ctx.check()?;
            tracing::debug!(path = %shown.display(), "attributes not set: {err}");
        }
        Ok(true)
    }

    /// Copies the bytes. The inner error says where (`true`: the target)
    /// and doing what.
    #[allow(clippy::type_complexity)]
    fn stream(
        &mut self,
        source: &Path,
        target: &Path,
        add: Option<Add>,
    ) -> Result<Result<(), (bool, &'static str, io::Error)>, OpError> {
        let (mut writer, skip) = match add {
            None => (None, 0),
            Some(add) => match self.to.open_end(target, add) {
                Ok((writer, more)) => {
                    let skip = if add.resume { add.at + more } else { more };
                    (Some(writer), skip)
                }
                Err(err) => return Ok(Err((true, "write", err))),
            },
        };
        let mut reader = match self.from.open_read_at(source, skip) {
            Ok(reader) => reader,
            Err(err) => {
                if let Some(writer) = writer.take() {
                    self.to.abandon_write(writer, target);
                }
                return Ok(Err((false, "read", err)));
            }
        };
        let writer = match writer {
            Some(writer) => Ok(writer),
            None => self.to.open_write(target),
        };
        let mut writer = match writer {
            Ok(writer) => writer,
            Err(err) => {
                self.from.abandon_read(reader);
                return Ok(Err((true, "write", err)));
            }
        };
        self.progress.current_done_bytes += skip;
        self.progress.done_bytes += skip;
        let result = loop {
            if let Err(err) = self.ctx.check() {
                break Err(Err(err));
            }
            let data = match self.from.read(&mut reader) {
                Ok(data) => data,
                Err(err) => break Err(Ok((false, "read", err))),
            };
            if data.is_empty() {
                break Ok(());
            }
            if let Err(err) = self.to.write(&mut writer, &data) {
                break Err(Ok((true, "write", err)));
            }
            self.progress.current_done_bytes += data.len() as u64;
            self.progress.done_bytes += data.len() as u64;
            self.ctx.progress(&self.progress);
        };
        match result {
            // An FTP server says only now whether that was all.
            Ok(()) => match self.from.close_read(reader) {
                Ok(()) => Ok(self
                    .to
                    .close_write(writer, target)
                    .map_err(|err| (true, "write", err))),
                Err(err) => {
                    self.to.abandon_write(writer, target);
                    Ok(Err((false, "read", err)))
                }
            },
            Err(stop) => {
                self.from.abandon_read(reader);
                self.to.abandon_write(writer, target);
                match stop {
                    Ok(failed) => Ok(Err(failed)),
                    Err(err) => Err(err),
                }
            }
        }
    }
}

/// What is at the place something shall go to.
enum Way {
    /// Nothing (any more).
    Free,
    /// A folder, to be merged into.
    Merge,
    /// A file, to be written to at its end.
    Add { resume: bool },
    /// Leave the source where it is.
    Skip,
}

/// Marks the folders above `rel` as not empty.
fn keep<'a>(kept: &mut HashSet<&'a Path>, rel: &'a Path) {
    for path in rel.ancestors() {
        if !kept.insert(path) && path != rel {
            break;
        }
    }
}

/// Downloads without questions ([`crate::source::download`]).
pub(crate) fn fetch(
    network: &Network,
    from: &Place,
    dest: &Path,
    control: &Control,
) -> io::Result<()> {
    let path = from.path().to_owned();
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let (Some(dest_dir), Some(dest_name)) = (dest.parent(), dest.file_name()) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let base = match from {
        Place::Remote(server, _) => Place::Remote(server.clone(), dir.to_owned()),
        Place::Local(_) => Place::Local(dir.to_owned()),
    };
    // The first error ends it and is the result.
    let failure = std::sync::Arc::new(std::sync::Mutex::new(None));
    let asker = {
        let failure = failure.clone();
        move |question: &Question| {
            if let dc_core::ask::QuestionKind::Error { message, .. } = &question.kind {
                *failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(message.clone());
            }
            Choice::Abort.into()
        }
    };
    let mut ctx = OpContext::new(control.clone(), Box::new(asker), None);
    let options = CopyOptions {
        symlinks: Symlinks::Follow,
        ..CopyOptions::default()
    };
    let result = TransferOperation::new(
        network.clone(),
        base,
        vec![name.to_owned()],
        Place::Local(dest_dir.to_owned()),
        Some(dest_name.to_owned()),
        false,
        options,
    )
    .run(&mut ctx);
    match result {
        Ok(_) => Ok(()),
        Err(_) if control.is_cancelled() => Err(crate::runtime::cancelled()),
        Err(err) => Err(io::Error::other(
            failure
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .unwrap_or_else(|| err.to_string()),
        )),
    }
}

/// Deletes entries on a server; there is no trash.
pub struct DeleteRemoteOperation {
    network: Network,
    dir: Place,
    names: Vec<OsString>,
}

impl DeleteRemoteOperation {
    /// Deletes `names` of `dir`, folders with their contents. Links are
    /// deleted, not what they point to.
    pub fn new(network: Network, server: Server, dir: PathBuf, names: Vec<OsString>) -> Self {
        Self {
            network,
            dir: Place::Remote(server, dir),
            names,
        }
    }
}

impl Operation for DeleteRemoteOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.set_area(Area::Remote);
        let control = ctx.control().clone();
        let options = CopyOptions::default();
        let mut t = Transfer {
            from: End::new(&self.network, &self.dir, &control),
            to: End::new(&self.network, &self.dir, &control),
            ctx,
            symlinks: Symlinks::DontFollow,
            conflicts: FileConflicts {
                file_exists: options.file_exists,
                duplicate_rename: options.duplicate_rename,
                append: false,
            },
            dir_exists: options.dir_exists,
            options,
            skip_errors: false,
            skip_links: false,
            skip_same: false,
            complete: true,
            progress: Progress::default(),
        };
        let items = t.collect(&self.names)?;
        t.progress.total_files = items.len() as u64;
        let mut kept: HashSet<&Path> = HashSet::new();
        for item in items.iter().rev() {
            let path = self.dir.join(&item.rel).path().to_owned();
            let show = self.dir.show(&path);
            t.progress.current_from = show.clone();
            t.ctx.progress(&t.progress);
            let is_dir = item.entry.kind == EntryKind::Dir;
            let deleted = if is_dir && kept.contains(item.rel.as_path()) {
                // Something in it was skipped.
                None
            } else {
                t.attempt(&show, "delete", |t| {
                    if is_dir {
                        t.from.rmdir(&path)
                    } else {
                        t.from.remove(&path)
                    }
                })?
            };
            if deleted.is_none() {
                keep(&mut kept, &item.rel);
            } else {
                let action = match is_dir {
                    true => Action::RemoveDir,
                    false => Action::Delete,
                };
                t.ctx.done(action, &show, None);
            }
            t.progress.done_files += 1;
        }
        t.ctx.progress_now(&t.progress);
        Ok(OpOutcome {
            complete: t.complete,
        })
    }
}

/// Creates a folder on a server, with the missing ones above it.
pub struct MakeRemoteDirOperation {
    network: Network,
    place: Place,
}

impl MakeRemoteDirOperation {
    /// Creates `path`.
    pub fn new(network: Network, server: Server, path: &Path) -> Self {
        Self {
            network,
            place: Place::Remote(server, normalize(path)),
        }
    }
}

impl Operation for MakeRemoteDirOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.set_area(Area::Remote);
        let mut end = End::new(&self.network, &self.place, ctx.control());
        let path = self.place.path();
        let failed = |dir: &Path, source: io::Error| {
            if crate::runtime::is_cancelled(&source) {
                OpError::Aborted
            } else {
                OpError::Io {
                    path: self.place.show(dir),
                    source,
                }
            }
        };
        let mut missing = vec![path];
        for dir in path.ancestors().skip(1) {
            ctx.check()?;
            if dir.file_name().is_none()
                || end
                    .lease()
                    .and_then(|lease| lease.is_dir(dir))
                    .map_err(|err| failed(dir, err))?
            {
                break;
            }
            missing.push(dir);
        }
        while let Some(dir) = missing.pop() {
            ctx.check()?;
            let made = end.mkdir(dir);
            // A folder above may exist but be closed to us; what matters is
            // whether the last one can be made.
            if let Err(err) = made
                && (missing.is_empty() || is_connection_error(&err))
            {
                return Err(failed(dir, err));
            }
        }
        ctx.done(Action::MakeDir, &self.place.show(path), None);
        Ok(OpOutcome { complete: true })
    }
}
