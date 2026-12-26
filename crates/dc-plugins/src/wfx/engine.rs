// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What the operations with a file system plugin share: its calls with
//! questions about errors, the folders listed so far, and what to do when
//! something is in the way.

use dc_core::journal::Area;
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

use dc_core::{
    ask::{Choice, Question},
    entry::{EntryKind, FileEntry},
    operation::{OpContext, OpError, OpOutcome},
    options::{DirExists, FileExists, Symlinks},
};
use dc_vfs_archive::replace::Stamp;
use dc_vfs_local::{
    CopyOptions,
    conflict::{self, FileConflicts, Resolution, TargetTree, ask_error},
};

use crate::{
    meter::{Meter, OpCaller, Volumes},
    plugin::PluginError,
    wfx::{
        abi::*,
        entry::{Remote, wire_path},
        session::{Listed, Scope, WfxSession},
        wire::{Info, WfxCall, WfxInfo, WfxReply},
    },
};

/// What is known of folders, by their path.
type Folders = HashMap<PathBuf, HashMap<OsString, Remote>>;

pub type Reply = (WfxReply, Option<String>);

/// Runs one operation; its methods are in several files.
pub struct Engine<'a> {
    pub caller: OpCaller<'a>,
    pub session: &'a WfxSession,
    scope: Scope,
    pub info: WfxInfo,
    pub options: CopyOptions,
    pub symlinks: Symlinks,
    conflicts: FileConflicts,
    dir_exists: DirExists,
    skip_errors: bool,
    skip_same: bool,
    /// Nothing was left out so far.
    pub complete: bool,
    /// Folders of the plugin listed for [`Self::look`].
    listed: Folders,
    /// What this operation put somewhere. Another of its files must not
    /// replace one of these unasked.
    pub written: HashSet<PathBuf>,
    /// Sources that stay, with the folders they are in.
    pub kept: HashSet<PathBuf>,
    /// The local target as it was when its fate was decided.
    pub seen: Option<Stamp>,
    /// The new name for the existing local target, given when the new file
    /// is there.
    pub away: Option<PathBuf>,
}

/// What is at the place something shall go to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// Nothing (any more).
    Free,
    /// A file that may be replaced.
    Replace,
    /// A folder, to be merged into.
    Merge,
    /// Leave the source where it is.
    Skip,
}

/// The names in the folder of a target; a rename is only noted.
struct Names<'a> {
    taken: &'a dyn Fn(&Path) -> bool,
    show: &'a dyn Fn(&Path) -> PathBuf,
    away: Cell<Option<PathBuf>>,
}

impl TargetTree for Names<'_> {
    fn exists(&self, path: &Path) -> bool {
        (self.taken)(path)
    }

    fn rename(&mut self, _: &Path, to: &Path) -> io::Result<()> {
        self.away.set(Some(to.to_owned()));
        Ok(())
    }

    fn show(&self, path: &Path) -> PathBuf {
        (self.show)(path)
    }
}

fn is_listed(folders: &Folders, path: &Path) -> bool {
    path.parent()
        .and_then(|parent| folders.get(parent))
        .zip(path.file_name())
        .is_some_and(|(folder, name)| folder.contains_key(name))
}

/// Tells whether the local file at `path` itself was changed, link or not.
pub fn local_stamp(path: &Path) -> io::Result<Option<Stamp>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(Stamp::from_metadata(&metadata))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn look_local(path: &Path) -> io::Result<Option<FileEntry>> {
    match dc_vfs_local::stat_entry(path) {
        Ok(entry) => Ok(Some(entry)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Runs `work` as an operation (`FS_STATUS_OP_*`) in the folder `dir` of the
/// plugin, which is told when it starts and ends.
pub fn run(
    session: &WfxSession,
    ctx: &mut OpContext,
    dir: &Path,
    operation: i32,
    options: &CopyOptions,
    work: impl FnOnce(&mut Engine) -> Result<(), OpError>,
) -> Result<OpOutcome, OpError> {
    ctx.set_area(Area::Remote);
    let scope = session.scope(dir, operation);
    let mut caller = OpCaller {
        ctx,
        prompts: session.prompts(),
        plugin: session.plugin().name(),
        meter: Meter::default(),
        volumes: Volumes::Refuse,
    };
    let info = session
        .info_for(&mut caller, Some(&scope))
        .map_err(|err| crate::meter::op_error(&session.plugin().show(dir), err))?;
    let mut engine = Engine {
        caller,
        session,
        scope,
        info,
        options: options.clone(),
        symlinks: options.symlinks,
        conflicts: FileConflicts {
            file_exists: options.file_exists,
            duplicate_rename: options.duplicate_rename,
            append: false,
        },
        dir_exists: options.dir_exists,
        skip_errors: false,
        skip_same: false,
        complete: true,
        listed: HashMap::new(),
        written: HashSet::new(),
        kept: HashSet::new(),
        seen: None,
        away: None,
    };
    let result = work(&mut engine);
    let Engine {
        scope,
        mut caller,
        complete,
        ..
    } = engine;
    session.end(scope, &mut caller);
    result?;
    caller.ctx.progress_now(&caller.meter.progress);
    Ok(OpOutcome { complete })
}

impl Engine<'_> {
    /// `path` of the plugin for questions and progress.
    pub fn show(&self, path: &Path) -> PathBuf {
        self.session.plugin().show(path)
    }

    /// Asks about `err` at `show`: whether to try again. `Err` when the user
    /// cancelled, which also ends calls with an error.
    fn failed(
        &mut self,
        show: &Path,
        action: &'static str,
        err: PluginError,
    ) -> Result<bool, OpError> {
        self.caller.ctx.check()?;
        if err.is_cancelled() {
            return Err(OpError::Aborted);
        }
        let retry = ask_error(
            self.caller.ctx,
            &mut self.skip_errors,
            show,
            action,
            &err.into(),
        )?;
        self.complete &= retry;
        Ok(retry)
    }

    /// Runs `step` until it works; `None` when skipped.
    pub fn attempt<T>(
        &mut self,
        show: &Path,
        action: &'static str,
        mut step: impl FnMut(&mut Self) -> Result<T, PluginError>,
    ) -> Result<Option<T>, OpError> {
        loop {
            self.caller.ctx.check()?;
            match step(self) {
                Ok(value) => return Ok(Some(value)),
                Err(err) => {
                    if !self.failed(show, action, err)? {
                        return Ok(None);
                    }
                }
            }
        }
    }

    /// A problem where trying again does not help. What it is about is left
    /// out, or the operation ends.
    pub fn ask_skip(
        &mut self,
        show: &Path,
        action: &'static str,
        message: &str,
    ) -> Result<(), OpError> {
        self.complete = false;
        self.caller.ctx.failed(action, show, &message);
        if self.skip_errors {
            return Ok(());
        }
        let err = io::Error::other(message);
        let answer = self.caller.ctx.ask(Question {
            choices: vec![Choice::Skip, Choice::SkipAll, Choice::Abort],
            default: Choice::Skip,
            on_close: Choice::Abort,
            ..Question::error(show.to_owned(), action, &err)
        });
        self.caller.ctx.check()?;
        match answer.choice {
            Choice::Skip => Ok(()),
            Choice::SkipAll => {
                self.skip_errors = true;
                Ok(())
            }
            _ => Err(OpError::Aborted),
        }
    }

    /// Source and target are the same; it is left out.
    pub fn same_file(&mut self, show: &Path) -> Result<(), OpError> {
        self.complete = false;
        if self.skip_same {
            return Ok(());
        }
        let answer = self.caller.ctx.ask(Question::same_file(show.to_owned()));
        self.caller.ctx.check()?;
        match answer.choice {
            Choice::Abort => Err(OpError::Aborted),
            Choice::SkipAll => {
                self.skip_same = true;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// The source `rel` stays, and so do the folders it is in.
    pub fn keep(&mut self, rel: &Path) {
        for path in rel.ancestors() {
            if !self.kept.insert(path.to_owned()) && path != rel {
                break;
            }
        }
    }

    pub fn call(&mut self, call: WfxCall) -> Result<Reply, PluginError> {
        self.session
            .call(call, &mut self.caller, Some(&mut self.scope))
    }

    /// A call that only says whether it worked.
    pub fn call_done(&mut self, call: WfxCall, what: &str) -> Result<(), PluginError> {
        let reply = self.call(call)?;
        self.session.done(reply, what)
    }

    /// What `FS_FILE_*` means when it is not a success.
    pub fn code_error(&self, code: i32, error: Option<String>) -> PluginError {
        use io::ErrorKind::*;
        let (message, kind) = match code {
            FS_FILE_USERABORT => return PluginError::Cancelled,
            FS_FILE_EXISTS | FS_FILE_EXISTSRESUMEALLOWED => {
                ("the file exists already", AlreadyExists)
            }
            FS_FILE_NOTFOUND => ("the file was not found or cannot be opened", NotFound),
            FS_FILE_READERROR => ("read error", Other),
            FS_FILE_WRITEERROR => ("write error", Other),
            FS_FILE_NOTSUPPORTED => ("the plugin does not support this", Unsupported),
            _ => ("the plugin reports an unknown error", Other),
        };
        self.session.failure(error, message, kind)
    }

    /// The entries of the folder `path`, as they are now.
    pub fn list(&mut self, path: &Path) -> Result<Listed, PluginError> {
        self.session
            .list(path, false, &mut self.caller, Some(&mut self.scope))
    }

    /// What is at `path`, by a listing of its folder that is made once.
    pub fn look(&mut self, path: &Path) -> Result<Option<Remote>, PluginError> {
        let parent = path.parent().unwrap_or(Path::new("/"));
        if !self.listed.contains_key(parent) {
            let entries = self.list(parent)?.entries;
            let entries = entries
                .into_iter()
                .map(|remote| (remote.entry.name.clone(), remote))
                .collect();
            self.listed.insert(parent.to_owned(), entries);
        }
        Ok(self.listed[parent]
            .get(path.file_name().unwrap_or_default())
            .cloned())
    }

    /// Whether there is something at `path`, by what is known of its folder.
    pub fn is_listed(&self, path: &Path) -> bool {
        is_listed(&self.listed, path)
    }

    /// [`Self::look`] with a new listing.
    pub fn look_again(&mut self, path: &Path) -> Result<Option<Remote>, PluginError> {
        self.forget(path);
        self.look(path)
    }

    /// The folder of `path` may have changed in ways we do not know.
    pub fn forget(&mut self, path: &Path) {
        if let Some(parent) = path.parent() {
            self.listed.remove(parent);
        }
    }

    /// Remembers what an own step changed.
    pub fn put(&mut self, path: &Path, remote: Option<Remote>) {
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
            && let Some(listed) = self.listed.get_mut(parent)
        {
            match remote {
                Some(remote) => listed.insert(name.to_owned(), remote),
                None => listed.remove(name),
            };
        }
    }

    pub fn make_dir(&mut self, path: &Path) -> Result<(), PluginError> {
        let call = WfxCall::MakeDir {
            path: wire_path(path),
            parent: super::entry::wire_dir(path.parent().unwrap_or(path)),
        };
        self.call_done(call, "create the folder")?;
        self.listed.insert(path.to_owned(), HashMap::new());
        let name = path.file_name().unwrap_or_default();
        self.put(path, Some(Remote::made(name, EntryKind::Dir, None)));
        Ok(())
    }

    pub fn delete_file(&mut self, path: &Path) -> Result<(), PluginError> {
        let call = WfxCall::Delete {
            path: wire_path(path),
        };
        self.call_done(call, "delete the file")?;
        self.put(path, None);
        Ok(())
    }

    pub fn remove_dir(&mut self, path: &Path) -> Result<(), PluginError> {
        let call = WfxCall::RemoveDir {
            path: wire_path(path),
        };
        self.call_done(call, "delete the folder")?;
        self.listed.remove(path);
        self.put(path, None);
        Ok(())
    }

    /// Renames what exists to a free name.
    fn rename(&mut self, from: &Path, to: &Path, info: Info) -> Result<(), PluginError> {
        let (reply, error) = self.call(WfxCall::RenMov {
            from: wire_path(from),
            to: wire_path(to),
            move_: true,
            overwrite: false,
            info,
        })?;
        match reply {
            WfxReply::Code(FS_FILE_OK) => {
                self.forget(from);
                Ok(())
            }
            WfxReply::Code(code) => Err(self.code_error(code, error)),
            WfxReply::Missing => Err(self.session.missing("rename files")),
            _ => Err(self.session.unexpected()),
        }
    }

    /// Looks what is at `target`, here (`local`) or in the plugin, and
    /// applies the rules or asks. `source` is shown as `show`. Nothing is
    /// done yet to an existing local file.
    pub fn clear_the_way(
        &mut self,
        show: &Path,
        source: &FileEntry,
        target: &mut PathBuf,
        local: bool,
        can_merge: bool,
    ) -> Result<Way, OpError> {
        let is_dir = source.kind == EntryKind::Dir;
        loop {
            self.away = None;
            self.seen = None;
            let path = target.clone();
            let shown = if local {
                path.clone()
            } else {
                self.show(&path)
            };
            let existing = self.attempt(&shown, "read", |e| {
                if local {
                    // Before the look: a change after it is noticed.
                    e.seen = local_stamp(&path)?;
                    Ok(look_local(&path)?.map(Remote::from))
                } else {
                    e.look(&path)
                }
            })?;
            let Some(existing) = existing else {
                return Ok(Way::Skip);
            };
            let Some(existing) = existing else {
                return Ok(Way::Free);
            };
            if existing.entry.is_dir_like() && (is_dir || existing.is_dir()) {
                return self.dir_exists(show, &shown, is_dir && can_merge);
            }
            if is_dir {
                self.ask_skip(
                    &shown,
                    "create directory",
                    "a file with this name is in the way",
                )?;
                return Ok(Way::Skip);
            }
            match self.resolve(show, source, target, &existing.entry, local)? {
                Resolution::Skip | Resolution::Add { .. } => {
                    self.complete = false;
                    return Ok(Way::Skip);
                }
                Resolution::Overwrite => {
                    // Never write through a link.
                    if !local && existing.entry.is_symlink() {
                        let deleted = self.attempt(&shown, "delete", |e| e.delete_file(&path))?;
                        if deleted.is_none() {
                            return Ok(Way::Skip);
                        }
                        return Ok(Way::Free);
                    }
                    return Ok(Way::Replace);
                }
                Resolution::Renamed => {}
            }
            if let Some(away) = self.away.take() {
                if local {
                    self.away = Some(away);
                    return Ok(Way::Replace);
                }
                let renamed =
                    self.attempt(&shown, "rename", |e| e.rename(&path, &away, existing.info))?;
                if renamed.is_none() {
                    return Ok(Way::Skip);
                }
            }
        }
    }

    /// The rule for existing files. A new name for the existing one is left
    /// in [`Self::away`].
    fn resolve(
        &mut self,
        show: &Path,
        source: &FileEntry,
        target: &mut PathBuf,
        existing: &FileEntry,
        local: bool,
    ) -> Result<Resolution, OpError> {
        let rule = self.conflicts.file_exists;
        // "Overwrite all" is about what was there before.
        let own = self.written.contains(target)
            && matches!(
                rule,
                FileExists::Overwrite
                    | FileExists::OverwriteOlder
                    | FileExists::OverwriteSmaller
                    | FileExists::OverwriteLarger
            );
        if own {
            self.conflicts.file_exists = FileExists::Ask;
        }
        let listed = &self.listed;
        let plugin = self.session.plugin();
        let mut names = Names {
            taken: &|path| {
                if local {
                    conflict::exists(path)
                } else {
                    is_listed(listed, path)
                }
            },
            show: &|path| {
                if local {
                    path.to_owned()
                } else {
                    plugin.show(path)
                }
            },
            away: Cell::new(None),
        };
        let resolution = self.conflicts.resolve_in(
            &mut names,
            self.caller.ctx,
            show,
            source,
            target,
            (existing.size, existing.modified),
        );
        self.away = names.away.take();
        if own && self.conflicts.file_exists == FileExists::Ask {
            self.conflicts.file_exists = rule;
        }
        resolution
    }

    fn dir_exists(&mut self, show: &Path, shown: &Path, can_merge: bool) -> Result<Way, OpError> {
        let merge = match self.dir_exists {
            DirExists::Skip => false,
            DirExists::CopyInto if can_merge => true,
            _ => {
                let question = Question::dir_exists(shown.to_owned(), show.to_owned(), can_merge);
                let answer = self.caller.ctx.ask(question);
                self.caller.ctx.check()?;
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

    /// Whether `remote` of the plugin is the local file `local` itself, as
    /// far as the plugin tells. When in doubt it is.
    pub fn is_same_file(&mut self, remote: &Path, local: &Path) -> Result<bool, OpError> {
        if !self.info.local_names {
            return Ok(false);
        }
        let call = WfxCall::LocalName {
            path: wire_path(remote),
        };
        let name = match self.call(call) {
            Ok((WfxReply::LocalName(Some(name)), _)) => name.into_path(),
            Ok((WfxReply::LocalName(None), _)) => return Ok(false),
            Err(err) if err.is_cancelled() => return Err(OpError::Aborted),
            _ => return Ok(true),
        };
        Ok(match (fs::canonicalize(name), fs::canonicalize(local)) {
            (Ok(a), Ok(b)) => a == b,
            (Err(err), _) if err.kind() == io::ErrorKind::NotFound => false,
            _ => true,
        })
    }
}
