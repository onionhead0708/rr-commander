// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Copy and move on the local file system (upstream
//! `TFileSystemOperationHelper`, `doublecmd/src/filesources/filesystem/ufilesystemutil.pas`,
//! with the tree builders of `ufilesourcetreebuilder.pas` and
//! `ufilesystemcopyoperation.pas` / `ufilesystemmoveoperation.pas`).
//!
//! Like upstream, the sources are first read into a tree (so the totals are
//! known and a copy into a subdirectory of itself does not recurse), then the
//! tree is processed. A move on one volume renames whole items and reads no
//! subtree; across volumes it copies and deletes.
//!
//! Not ported yet: append/resume, rename masks with wildcards, search
//! templates, copy-on-write clones.

use dc_core::journal::Action;
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, BufRead as _, Read as _, Seek as _, SeekFrom, Write as _},
    path::{Path, PathBuf},
};

use dc_core::{
    ask::{Choice, Question},
    entry::{EntryKind, FileEntry},
    names::next_copy_name,
    operation::{OpContext, OpError, OpOutcome, Operation, Progress},
    options::{CopyAttributes, DirExists, DuplicateRename, FileExists, PropertyErrors, Symlinks},
};

use crate::{
    conflict::{FileConflicts, Resolution, ask_error, exists},
    props, stat_entry,
};

/// Copy or move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Copy; sources stay.
    Copy,
    /// Move; sources go.
    Move,
}

/// Where the sources go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    /// Into this existing directory, under their own names.
    Into(PathBuf),
    /// One source, to exactly this path (copy under a new name, rename).
    As(PathBuf),
}

/// Options of a copy or move (upstream defaults, `uglobs.pas:2133`).
#[derive(Clone, Debug)]
pub struct CopyOptions {
    /// When a target file exists.
    pub file_exists: FileExists,
    /// When a target directory exists.
    pub dir_exists: DirExists,
    /// Comments in `descript.ion` follow the selected items (upstream
    /// `ProcessComments`).
    pub process_comments: bool,
    /// Copy symlinks or what they point to (a move never follows them).
    pub symlinks: Symlinks,
    /// Properties to carry over.
    pub attributes: CopyAttributes,
    /// "Copy" name scheme for the auto-rename choices.
    pub duplicate_rename: DuplicateRename,
    /// Copying a file onto itself makes a "copy" name instead of asking
    /// (upstream sets this for `cm_CopySamePanel`, `umaincommands.pas:4538`).
    pub auto_rename_itself: bool,
    /// Read/write block size.
    pub buffer_size: usize,
    /// Read every copy back and compare it with the original (upstream
    /// `Verify`).
    pub verify: bool,
    /// Ask before copying a file the target's disk has no room for
    /// (upstream `CheckFreeSpace`).
    pub check_free_space: bool,
    /// Reserve a file's space before writing it (upstream `ReserveSpace`):
    /// less fragmentation, and a full disk shows at once.
    pub reserve_space: bool,
    /// Rewrite relative links that point out of what is copied (upstream
    /// `CorrectSymLinks`).
    pub correct_links: bool,
    /// When a property cannot be set.
    pub property_errors: PropertyErrors,
}

impl Default for CopyOptions {
    fn default() -> Self {
        Self {
            file_exists: FileExists::Ask,
            dir_exists: DirExists::Ask,
            symlinks: Symlinks::Ask,
            attributes: CopyAttributes::default(),
            duplicate_rename: DuplicateRename::LegacyWithCopy,
            auto_rename_itself: false,
            buffer_size: 1 << 20,
            process_comments: false,
            verify: false,
            check_free_space: true,
            reserve_space: true,
            correct_links: false,
            property_errors: PropertyErrors::Ask,
        }
    }
}

/// A copy or move of local files.
#[derive(Clone, Debug)]
pub struct CopyOperation {
    mode: Mode,
    sources: Vec<PathBuf>,
    destination: Destination,
    options: CopyOptions,
}

impl CopyOperation {
    /// Copies or moves `sources` (absolute paths) to `destination`.
    pub fn new(
        mode: Mode,
        sources: Vec<PathBuf>,
        destination: Destination,
        options: CopyOptions,
    ) -> Self {
        Self {
            mode,
            sources,
            destination,
            options,
        }
    }
}

// --- tree -----------------------------------------------------------------------

#[derive(Debug)]
struct Node {
    path: PathBuf,
    entry: FileEntry,
    children: Vec<Node>,
    /// For a followed symlink: what it points to (copied under the link's name).
    followed: Option<Box<Node>>,
    /// Whether `children` has been read (directories only).
    expanded: bool,
}

impl Node {
    fn is_dir(&self) -> bool {
        self.entry.kind == EntryKind::Dir
    }

    /// (files, bytes) in this subtree, as upstream counts them: every
    /// non-directory is a file; a link that is not followed has no bytes.
    fn stats(&self) -> (u64, u64) {
        if let Some(followed) = &self.followed {
            return followed.stats();
        }
        match self.entry.kind {
            EntryKind::Dir => self.children.iter().fold((0, 0), |(f, b), child| {
                let (cf, cb) = child.stats();
                (f + cf, b + cb)
            }),
            EntryKind::Symlink { .. } => (1, 0),
            EntryKind::File | EntryKind::Special => (1, self.entry.size),
        }
    }
}

struct TreeBuilder<'a> {
    ctx: &'a mut OpContext,
    symlinks: Symlinks,
    recursive: bool,
    skip_all_errors: &'a mut bool,
    complete: bool,
}

impl TreeBuilder<'_> {
    fn add_item(&mut self, path: &Path) -> Result<Option<Node>, OpError> {
        self.ctx.check()?;
        let entry = loop {
            match stat_entry(path) {
                Ok(entry) => break entry,
                Err(err) => {
                    if !ask_error(self.ctx, self.skip_all_errors, path, "read", &err)? {
                        self.complete = false;
                        return Ok(None);
                    }
                }
            }
        };
        let mut node = Node {
            path: path.to_owned(),
            entry,
            children: Vec::new(),
            followed: None,
            expanded: false,
        };
        match node.entry.kind {
            EntryKind::Symlink { .. } => self.decide_on_link(&mut node)?,
            EntryKind::Dir if self.recursive => self.expand(&mut node)?,
            _ => {}
        }
        Ok(Some(node))
    }

    /// `TFileSourceTreeBuilder.DecideOnLink`.
    fn decide_on_link(&mut self, node: &mut Node) -> Result<(), OpError> {
        let follow = match self.symlinks {
            Symlinks::Follow => true,
            Symlinks::DontFollow => false,
            Symlinks::Ask => {
                let answer = self.ctx.ask(Question::follow_symlink(node.path.clone()));
                self.ctx.check()?;
                match answer.choice {
                    Choice::Yes => true,
                    Choice::All => {
                        self.symlinks = Symlinks::Follow;
                        true
                    }
                    Choice::SkipAll => {
                        self.symlinks = Symlinks::DontFollow;
                        false
                    }
                    _ => false,
                }
            }
        };
        if follow {
            self.add_link_target(node)?;
        }
        Ok(())
    }

    /// `TFileSystemTreeBuilder.AddLinkTarget`: follow the whole chain; a
    /// dangling link, or a link to a directory that contains it, is copied
    /// as a link.
    fn add_link_target(&mut self, node: &mut Node) -> Result<(), OpError> {
        let Ok(resolved) = dunce::canonicalize(&node.path) else {
            return Ok(());
        };
        if node.entry.is_dir_like()
            && (node.path.starts_with(&resolved) || real_place(&node.path).starts_with(&resolved))
        {
            return Ok(());
        }
        if let Some(target) = self.add_item(&resolved)? {
            node.followed = Some(Box::new(target));
        }
        Ok(())
    }

    fn expand(&mut self, node: &mut Node) -> Result<(), OpError> {
        node.expanded = true;
        let mut names = loop {
            let listing = fs::read_dir(&node.path).and_then(|read_dir| {
                read_dir
                    .map(|item| item.map(|item| item.file_name()))
                    .collect::<io::Result<Vec<OsString>>>()
            });
            match listing {
                Ok(names) => break names,
                Err(err) => {
                    if !ask_error(self.ctx, self.skip_all_errors, &node.path, "read", &err)? {
                        self.complete = false;
                        return Ok(());
                    }
                }
            }
        };
        names.sort();
        for name in names {
            if let Some(child) = self.add_item(&node.path.join(name))? {
                node.children.push(child);
            }
        }
        Ok(())
    }
}

// --- processing ---------------------------------------------------------------

/// `TFileSystemOperationTargetExistsResult`.
enum Target {
    Skip,
    NotExists,
    Deleted,
    MergeInto,
    /// Write to the end of the file that is there.
    Add {
        resume: bool,
    },
}

/// Writing to the end of an existing file.
#[derive(Clone, Copy)]
struct Add {
    /// Only what the target lacks.
    resume: bool,
    /// The target's length.
    at: u64,
}

impl Add {
    /// What of the source is there already.
    fn skip(self) -> u64 {
        if self.resume { self.at } else { 0 }
    }
}

struct Copier<'a> {
    ctx: &'a mut OpContext,
    mode: Mode,
    options: CopyOptions,
    progress: Progress,
    conflicts: FileConflicts,
    dir_exists: DirExists,
    skip_all_same: bool,
    skip_all_special: bool,
    skip_all_big: bool,
    skip_all_errors: bool,
    /// What is copied: links that stay within these need no correction.
    trees: Vec<PathBuf>,
    /// The user wants to try the current file though the disk is too full.
    try_anyway: bool,
    buffer: Vec<u8>,
    /// How deep below the selected items `process_nodes` is.
    depth: usize,
    /// Where the selected item being processed went, after renames.
    top_target: PathBuf,
}

#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    if a == b {
        return true;
    }
    match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

#[cfg(windows)]
use crate::windows::{same_file, same_volume};

#[cfg(unix)]
fn same_volume(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => false,
    }
}

/// `path` with its folder's links resolved, but not a link it is itself.
fn real_place(path: &Path) -> PathBuf {
    match (path.parent().map(dunce::canonicalize), path.file_name()) {
        (Some(Ok(dir)), Some(name)) => dir.join(name),
        _ => path.to_owned(),
    }
}

/// What the link `source` with the text `text` has to say at `target`
/// (upstream `ProcessLink`): a relative one that points out of the copied
/// `trees` is rewritten to the same file. One that stays within them stays as
/// it is and finds the copy; upstream points it back to the original, which a
/// move then deletes.
fn corrected_link(text: &Path, source: &Path, target: &Path, trees: &[PathBuf]) -> PathBuf {
    if text.is_absolute() {
        return text.to_owned();
    }
    let (from, to) = (real_place(source), real_place(target));
    let (Some(from), Some(to)) = (from.parent(), to.parent()) else {
        return text.to_owned();
    };
    let points_to = crate::link::absolute(from, text);
    if from == to || trees.iter().any(|tree| points_to.starts_with(tree)) {
        return text.to_owned();
    }
    crate::link::relative_path(&points_to, to)
}

/// Makes a read-only file writable, as upstream does before overwriting.
fn clear_read_only(path: &Path, metadata: &fs::Metadata) {
    let mut permissions = metadata.permissions();
    if permissions.readonly() && !metadata.file_type().is_symlink() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            permissions.set_mode(permissions.mode() | 0o200);
        }
        #[cfg(not(unix))]
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        if let Err(err) = fs::set_permissions(path, permissions) {
            tracing::debug!(path = %path.display(), "cannot clear read-only: {err}");
        }
    }
}

impl Copier<'_> {
    fn report(&mut self) {
        self.ctx.progress(&self.progress);
    }

    fn ask_error(
        &mut self,
        path: &Path,
        action: &'static str,
        error: &io::Error,
    ) -> Result<bool, OpError> {
        ask_error(self.ctx, &mut self.skip_all_errors, path, action, error)
    }

    /// Runs `f` until it works (`Some`), the user skips (`None`) or aborts.
    fn with_retry<T>(
        &mut self,
        path: &Path,
        action: &'static str,
        mut f: impl FnMut() -> io::Result<T>,
    ) -> Result<Option<T>, OpError> {
        loop {
            match f() {
                Ok(value) => return Ok(Some(value)),
                Err(err) => {
                    if !self.ask_error(path, action, &err)? {
                        return Ok(None);
                    }
                }
            }
        }
    }

    fn copied_or_moved(&self) -> Action {
        match self.mode {
            Mode::Copy => Action::Copy,
            Mode::Move => Action::Move,
        }
    }

    fn skip_stats(&mut self, node: &Node) {
        let (files, bytes) = node.stats();
        self.progress.done_files += files;
        self.progress.total_bytes = self.progress.total_bytes.saturating_sub(bytes);
        self.report();
    }

    fn count_stats(&mut self, node: &Node) {
        let (files, bytes) = node.stats();
        self.progress.done_files += files;
        self.progress.done_bytes += bytes;
        self.report();
    }

    /// Reads the subtree of a directory a move could not rename (upstream
    /// builds it with `fsooslDontFollow`).
    fn expand(&mut self, node: &mut Node) -> Result<(), OpError> {
        let mut builder = TreeBuilder {
            ctx: &mut *self.ctx,
            symlinks: Symlinks::DontFollow,
            recursive: true,
            skip_all_errors: &mut self.skip_all_errors,
            complete: true,
        };
        builder.expand(node)?;
        if !builder.complete {
            tracing::debug!(path = %node.path.display(), "subtree read incompletely");
        }
        let (files, bytes) = node.stats();
        self.progress.total_files += files;
        self.progress.total_bytes += bytes;
        Ok(())
    }

    /// `ProcessNode`.
    fn process_nodes(
        &mut self,
        nodes: &mut [Node],
        target_dir: &Path,
        root_name: Option<&OsStr>,
    ) -> Result<bool, OpError> {
        let mut ok = true;
        for node in nodes {
            self.ctx.check()?;
            let mut target = target_dir.join(root_name.unwrap_or(&node.entry.name));
            if self.depth == 0 {
                self.top_target = target.clone();
            }
            self.progress.current_from = node.path.clone();
            self.progress.current_to = target.clone();
            self.progress.current_total_bytes = node.entry.size;
            self.progress.current_done_bytes = 0;
            self.report();

            if same_file(&target, &node.path) {
                if self.mode == Mode::Copy && self.options.auto_rename_itself {
                    target = next_copy_name(
                        &target,
                        node.entry.is_dir_like(),
                        self.options.duplicate_rename,
                        exists,
                    );
                    if self.depth == 0 {
                        self.top_target = target.clone();
                    }
                } else {
                    let skip = if self.skip_all_same {
                        true
                    } else {
                        let answer = self.ctx.ask(Question::same_file(target.clone()));
                        self.ctx.check()?;
                        match answer.choice {
                            Choice::Abort => return Err(OpError::Aborted),
                            Choice::SkipAll => self.skip_all_same = true,
                            _ => {}
                        }
                        true
                    };
                    if skip {
                        ok = false;
                        self.skip_stats(node);
                        continue;
                    }
                }
            }

            let processed = if node.entry.is_symlink() {
                self.process_link(node, target)?
            } else if node.is_dir() {
                self.process_dir(node, target)?
            } else {
                self.process_file(node, target)?
            };
            ok &= processed;
        }
        Ok(ok)
    }

    fn process_children(&mut self, nodes: &mut [Node], target: &Path) -> Result<bool, OpError> {
        self.depth += 1;
        let ok = self.process_nodes(nodes, target, None);
        self.depth -= 1;
        ok
    }

    /// `ProcessDirectory`.
    fn process_dir(&mut self, node: &mut Node, mut target: PathBuf) -> Result<bool, OpError> {
        let ok = match self.target_exists(node, &mut target)? {
            Target::Skip | Target::Add { .. } => {
                self.skip_stats(node);
                return Ok(false);
            }
            Target::NotExists | Target::Deleted => {
                if self.mode == Mode::Move {
                    // Try to move the whole tree at once.
                    loop {
                        match fs::rename(&node.path, &target) {
                            Ok(()) => {
                                self.ctx.done(Action::Move, &node.path, Some(&target));
                                self.count_stats(node);
                                return Ok(true);
                            }
                            Err(err) if err.kind() == io::ErrorKind::CrossesDevices => break,
                            Err(err) => {
                                if !self.ask_error(&node.path, "move", &err)? {
                                    self.skip_stats(node);
                                    return Ok(false);
                                }
                            }
                        }
                    }
                    if !node.expanded {
                        self.expand(node)?;
                    }
                }
                let created = {
                    let target = target.clone();
                    self.with_retry(&target.clone(), "create directory", move || {
                        fs::create_dir(&target)
                    })?
                };
                if created.is_none() {
                    self.count_stats(node);
                    return Ok(false);
                }
                self.ctx.done(Action::MakeDir, &target, None);
                let ok = self.process_children(&mut node.children, &target)?;
                // After the contents, which change the directory's times.
                self.copy_properties(&node.path, &node.entry, &target)?;
                ok
            }
            Target::MergeInto => {
                if self.mode == Mode::Move && !node.expanded {
                    self.expand(node)?;
                }
                self.process_children(&mut node.children, &target)?
            }
        };
        if self.mode == Mode::Move
            && ok
            && let Err(err) = crate::remove_dir(&node.path)
        {
            tracing::debug!(path = %node.path.display(), "cannot remove moved directory: {err}");
        }
        Ok(ok)
    }

    /// `ProcessLink`.
    fn process_link(&mut self, node: &mut Node, mut target: PathBuf) -> Result<bool, OpError> {
        if let Some(followed) = node.followed.as_mut() {
            return if followed.is_dir() {
                self.trees.push(followed.path.clone());
                let ok = self.process_dir(followed, target);
                self.trees.pop();
                ok
            } else {
                self.process_file(followed, target)
            };
        }
        let ok = match self.target_exists(node, &mut target)? {
            Target::Skip => false,
            Target::MergeInto | Target::Add { .. } => {
                return Err(OpError::Invalid("cannot add to a link".into()));
            }
            Target::NotExists | Target::Deleted => {
                if self.mode == Mode::Move && fs::rename(&node.path, &target).is_ok() {
                    true
                } else {
                    let (link_text, to_dir) = match &node.entry.kind {
                        EntryKind::Symlink {
                            target,
                            target_is_dir,
                        } => (target.clone(), target_is_dir.unwrap_or(false)),
                        _ => unreachable!("process_link on a non-link"),
                    };
                    let link_text = if self.options.correct_links {
                        corrected_link(&link_text, &node.path, &target, &self.trees)
                    } else {
                        link_text
                    };
                    let created = {
                        let target = target.clone();
                        self.with_retry(&target.clone(), "create link", move || {
                            crate::make_symlink(&link_text, &target, Some(to_dir))
                        })?
                    };
                    match created {
                        Some(()) => {
                            self.copy_properties(&node.path, &node.entry, &target)?;
                            if self.mode == Mode::Move {
                                let source = node.path.clone();
                                self.with_retry(&source.clone(), "delete", move || {
                                    crate::remove_file(&source)
                                })?
                                .is_some()
                            } else {
                                true
                            }
                        }
                        None => false,
                    }
                }
            }
        };
        if ok {
            let action = match self.mode {
                Mode::Copy => Action::Link,
                Mode::Move => Action::Move,
            };
            self.ctx.done(action, &node.path, Some(&target));
        }
        self.progress.done_files += 1;
        self.report();
        Ok(ok)
    }

    /// `ProcessFile`.
    fn process_file(&mut self, node: &mut Node, mut target: PathBuf) -> Result<bool, OpError> {
        let old_done = self.progress.done_bytes;
        let size = node.entry.size;
        let ok = 'file: {
            if node.entry.kind == EntryKind::Special {
                if !self.skip_all_special {
                    let answer = self.ctx.ask(Question::special_file(node.path.clone()));
                    self.ctx.check()?;
                    match answer.choice {
                        Choice::SkipAll => self.skip_all_special = true,
                        Choice::Skip => {}
                        _ => return Err(OpError::Aborted),
                    }
                }
                break 'file false;
            }
            match self.target_exists(node, &mut target)? {
                Target::Skip => {
                    self.progress.done_files += 1;
                    self.progress.total_bytes = self.progress.total_bytes.saturating_sub(size);
                    self.report();
                    return Ok(false);
                }
                Target::MergeInto => {
                    return Err(OpError::Invalid("cannot merge into a file".into()));
                }
                Target::Add { resume } => {
                    self.copy_file(node, &target, Some(resume))?
                        && (self.mode == Mode::Copy || self.delete_moved(node)?)
                }
                Target::NotExists | Target::Deleted => match self.mode {
                    Mode::Copy => self.copy_file(node, &target, None)?,
                    Mode::Move => self.move_file(node, &target)?,
                },
            }
        };
        self.progress.done_files += 1;
        if ok {
            self.ctx
                .done(self.copied_or_moved(), &node.path, Some(&target));
        }
        if !ok {
            self.progress.done_bytes = old_done + size;
        }
        self.report();
        Ok(ok)
    }

    /// `MoveFile`: rename, or copy and delete across volumes.
    fn move_file(&mut self, node: &Node, target: &Path) -> Result<bool, OpError> {
        loop {
            match fs::rename(&node.path, target) {
                Ok(()) => {
                    self.progress.done_bytes += node.entry.size;
                    return Ok(true);
                }
                Err(err) if err.kind() == io::ErrorKind::CrossesDevices => break,
                Err(err) => {
                    if !self.ask_error(&node.path, "move", &err)? {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(self.copy_file(node, target, None)? && self.delete_moved(node)?)
    }

    /// Deletes a source that was copied to be moved.
    fn delete_moved(&mut self, node: &Node) -> Result<bool, OpError> {
        let source = node.path.clone();
        Ok(self
            .with_retry(&node.path, "delete", move || crate::remove_file(&source))?
            .is_some())
    }

    /// `CopyFile`: block copy with progress; a partial target is removed on
    /// error, skip or cancel (upstream asks in some error cases).
    ///
    /// With `add` it goes to the end of the target, with `Some(true)` only
    /// what the target lacks. A failure then leaves the target as it was, or
    /// with more of the file.
    fn copy_file(
        &mut self,
        node: &Node,
        target: &Path,
        add: Option<bool>,
    ) -> Result<bool, OpError> {
        let add = match add {
            Some(resume) => {
                let length = self.with_retry(target, "read", || {
                    fs::metadata(target).map(|metadata| metadata.len())
                })?;
                let Some(at) = length else {
                    return Ok(false);
                };
                Some(Add { resume, at })
            }
            None => None,
        };
        let there = add.map_or(0, |add| add.skip());
        if !self.has_room(node.entry.size.saturating_sub(there), target)? {
            return Ok(false);
        }
        let undo = |created: bool| match add {
            Some(Add { resume: true, .. }) => {}
            Some(Add { resume: false, at }) => {
                let file = OpenOptions::new().write(true).open(target);
                if let Err(err) = file.and_then(|file| file.set_len(at)) {
                    tracing::warn!(path = %target.display(), "partly appended: {err}");
                }
            }
            None if created => {
                let _ = crate::remove_file(target);
            }
            None => {}
        };
        let start = self.progress.done_bytes;
        loop {
            self.progress.done_bytes = start;
            self.progress.current_done_bytes = 0;
            let mut copied = self.copy_data(&node.path, target, add);
            if copied.is_ok() && self.options.verify {
                copied = self.verify(&node.path, target, add);
            }
            match copied {
                Ok(()) => break,
                Err(CopyError::Aborted) => {
                    undo(true);
                    return Err(OpError::Aborted);
                }
                Err(CopyError::Io {
                    path,
                    error,
                    created,
                }) => {
                    undo(created);
                    if !self.ask_error(&path, "copy", &error)? {
                        return Ok(false);
                    }
                }
            }
        }
        self.copy_properties(&node.path, &node.entry, target)?;
        Ok(true)
    }

    /// Whether `target`'s disk has room for the file, or the user wants to
    /// try it anyway.
    fn has_room(&mut self, needed: u64, target: &Path) -> Result<bool, OpError> {
        self.try_anyway = false;
        if !self.options.check_free_space || needed == 0 {
            return Ok(true);
        }
        let free = match target.parent().and_then(props::free_space) {
            Some(free) if free < needed => free,
            // Enough, or the system does not say.
            _ => return Ok(true),
        };
        if self.skip_all_big {
            return Ok(false);
        }
        let question = Question::no_free_space(target.to_owned(), needed, free);
        let answer = self.ctx.ask(question);
        self.ctx.check()?;
        match answer.choice {
            Choice::Yes => {
                self.try_anyway = true;
                Ok(true)
            }
            Choice::All => {
                self.options.check_free_space = false;
                self.options.reserve_space = false;
                Ok(true)
            }
            Choice::SkipAll => {
                self.skip_all_big = true;
                Ok(false)
            }
            Choice::Skip => Ok(false),
            _ => Err(OpError::Aborted),
        }
    }

    /// Reads the copy back from the disk and compares it (upstream
    /// `CompareFiles`).
    fn verify(&mut self, source: &Path, target: &Path, add: Option<Add>) -> Result<(), CopyError> {
        let failed = |path: &Path, error: io::Error| CopyError::Io {
            path: path.to_owned(),
            error,
            created: true,
        };
        // Windows only writes a file to disk that is open for writing.
        let mut copy = File::options()
            .read(true)
            .write(cfg!(windows))
            .open(target)
            .map_err(|err| failed(target, err))?;
        copy.sync_all().map_err(|err| failed(target, err))?;
        props::forget_cached(&copy);
        if let Some(Add { resume: false, at }) = add {
            // Before that is what the file was added to.
            copy.seek(SeekFrom::Start(at))
                .map_err(|err| failed(target, err))?;
        }
        let original = File::open(source).map_err(|err| failed(source, err))?;
        let size = self.buffer.len();
        let mut copy = io::BufReader::with_capacity(size, copy);
        let mut original = io::BufReader::with_capacity(size, original);
        loop {
            self.ctx.check().map_err(|_| CopyError::Aborted)?;
            let a = original.fill_buf().map_err(|err| failed(source, err))?;
            let b = copy.fill_buf().map_err(|err| failed(target, err))?;
            let n = a.len().min(b.len());
            if a[..n] != b[..n] || (n == 0 && a.len() != b.len()) {
                let message = "the copy is not the same as the original";
                return Err(failed(target, io::Error::other(message)));
            }
            if n == 0 {
                return Ok(());
            }
            original.consume(n);
            copy.consume(n);
        }
    }

    fn copy_data(
        &mut self,
        source: &Path,
        target: &Path,
        add: Option<Add>,
    ) -> Result<(), CopyError> {
        let io_err = |path: &Path, created: bool| {
            let path = path.to_owned();
            move |error| CopyError::Io {
                path,
                error,
                created,
            }
        };
        let mut input = File::open(source).map_err(io_err(source, false))?;
        let mut output = OpenOptions::new()
            .write(true)
            .create(add.is_none())
            .truncate(add.is_none())
            .open(target)
            .map_err(io_err(target, false))?;
        if let Some(add) = add {
            // What an earlier try wrote goes.
            output
                .set_len(add.at)
                .and_then(|()| output.seek(SeekFrom::End(0)))
                .map_err(io_err(target, true))?;
            input
                .seek(SeekFrom::Start(add.skip()))
                .map_err(io_err(source, true))?;
            self.progress.current_done_bytes = add.skip();
            self.progress.done_bytes += add.skip();
        }
        if self.buffer.len() != self.options.buffer_size {
            self.buffer = vec![0; self.options.buffer_size.max(4096)];
        }
        // A file written in one go gains nothing.
        let size = input.metadata().map_or(0, |metadata| metadata.len());
        let reserve = self.options.reserve_space
            && add.is_none()
            && !self.try_anyway
            && size > self.buffer.len() as u64;
        if reserve {
            props::reserve_space(&output, size).map_err(io_err(target, true))?;
        }
        let mut written = 0;
        loop {
            self.ctx.check().map_err(|_| CopyError::Aborted)?;
            let n = input.read(&mut self.buffer).map_err(io_err(source, true))?;
            if n == 0 {
                break;
            }
            output
                .write_all(&self.buffer[..n])
                .map_err(io_err(target, true))?;
            written += n as u64;
            self.progress.current_done_bytes += n as u64;
            self.progress.done_bytes += n as u64;
            self.report();
        }
        output.flush().map_err(io_err(target, true))?;
        // The original became shorter: give back what is too much.
        if reserve && written < size {
            output.set_len(written).map_err(io_err(target, true))?;
        }
        Ok(())
    }

    /// `CopyProperties`: mode and times; errors are asked once, SkipAll
    /// ignores the rest.
    /// `TFileSystemOperationHelper.CopyProperties`: sets what it can and
    /// asks once about what failed.
    fn copy_properties(
        &mut self,
        source: &Path,
        entry: &FileEntry,
        target: &Path,
    ) -> Result<(), OpError> {
        let failed = props::copy_properties(source, entry, target, self.options.attributes);
        if failed.is_empty() {
            return Ok(());
        }
        match self.options.property_errors {
            PropertyErrors::Ask => {}
            PropertyErrors::Ignore => return Ok(()),
            PropertyErrors::DontSet => {
                for (property, _) in failed {
                    self.options.attributes.set(property, false);
                }
                return Ok(());
            }
        }
        let failed: Vec<_> = failed
            .into_iter()
            .map(|(property, err)| (property, err.to_string()))
            .collect();
        let answer = self.ctx.ask(Question::set_properties_failed(
            target.to_owned(),
            failed.clone(),
        ));
        self.ctx.check()?;
        match answer.choice {
            // Stop copying what failed, for the rest of the operation.
            Choice::SkipAll => failed
                .iter()
                .for_each(|(property, _)| self.options.attributes.set(*property, false)),
            Choice::IgnoreAll => self.options.property_errors = PropertyErrors::Ignore,
            Choice::Abort => return Err(OpError::Aborted),
            _ => {}
        }
        Ok(())
    }

    /// `TargetExists`.
    fn target_exists(&mut self, node: &Node, target: &mut PathBuf) -> Result<Target, OpError> {
        loop {
            let Ok(metadata) = fs::symlink_metadata(&*target) else {
                return Ok(Target::NotExists);
            };
            let can_merge = node.is_dir();
            let result = if metadata.file_type().is_symlink() {
                match fs::metadata(&*target) {
                    Ok(resolved) if resolved.is_dir() && !node.entry.is_symlink() => {
                        self.dir_exists(node, target, can_merge)?
                    }
                    _ => self.link_exists(node, target, &metadata)?,
                }
            } else if metadata.is_dir() {
                self.dir_exists(node, target, can_merge)?
            } else {
                self.file_exists_target(node, target, &metadata)?
            };
            if let Some(result) = result {
                if self.depth == 0 {
                    self.top_target = target.clone();
                }
                return Ok(result);
            }
        }
    }

    /// `DoDirectoryExists` / `DirExists`. `None`: check again.
    fn dir_exists(
        &mut self,
        node: &Node,
        target: &Path,
        can_merge: bool,
    ) -> Result<Option<Target>, OpError> {
        let option = match self.dir_exists {
            DirExists::CopyInto if !can_merge => DirExists::Ask,
            option => option,
        };
        let merge = match option {
            DirExists::Skip => false,
            DirExists::CopyInto => true,
            DirExists::Ask => {
                let answer = self.ctx.ask(Question::dir_exists(
                    target.to_owned(),
                    node.path.clone(),
                    can_merge,
                ));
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
        Ok(Some(if merge {
            Target::MergeInto
        } else {
            Target::Skip
        }))
    }

    /// `DoFileExists`: the target is a file (or special file).
    fn file_exists_target(
        &mut self,
        node: &Node,
        target: &mut PathBuf,
        metadata: &fs::Metadata,
    ) -> Result<Option<Target>, OpError> {
        self.conflicts.append = node.entry.kind == EntryKind::File && metadata.is_file();
        let resolution =
            self.conflicts
                .resolve(self.ctx, &node.path, &node.entry, target, metadata);
        self.conflicts.append = false;
        match resolution? {
            Resolution::Add { resume } => Ok(Some(Target::Add { resume })),
            Resolution::Skip => Ok(Some(Target::Skip)),
            Resolution::Renamed => Ok(None),
            Resolution::Overwrite => {
                clear_read_only(target, metadata);
                // A move renames onto the target, and a directory cannot be
                // created over a file: delete it first. A copy overwrites
                // the file in place.
                if self.mode == Mode::Move || node.is_dir() {
                    let path = target.clone();
                    match self.with_retry(target, "delete", move || crate::remove_file(&path))? {
                        Some(()) => Ok(Some(Target::Deleted)),
                        None => Ok(Some(Target::Skip)),
                    }
                } else {
                    Ok(Some(Target::NotExists))
                }
            }
        }
    }

    /// `DoLinkExists`: the target is a link (or a link is copied onto a
    /// non-directory).
    fn link_exists(
        &mut self,
        node: &Node,
        target: &mut PathBuf,
        metadata: &fs::Metadata,
    ) -> Result<Option<Target>, OpError> {
        match self
            .conflicts
            .resolve(self.ctx, &node.path, &node.entry, target, metadata)?
        {
            Resolution::Skip | Resolution::Add { .. } => Ok(Some(Target::Skip)),
            Resolution::Renamed => Ok(None),
            Resolution::Overwrite => {
                let path = target.clone();
                let is_dir = metadata.is_dir();
                let removed = self.with_retry(target, "delete", move || {
                    if is_dir {
                        crate::remove_dir(&path)
                    } else {
                        crate::remove_file(&path)
                    }
                })?;
                Ok(Some(match removed {
                    Some(()) => Target::Deleted,
                    None => Target::Skip,
                }))
            }
        }
    }
}

enum CopyError {
    Aborted,
    Io {
        path: PathBuf,
        error: io::Error,
        /// The target was created (and is incomplete).
        created: bool,
    },
}

impl Operation for CopyOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        if self.sources.is_empty() {
            return Err(OpError::Invalid("nothing to copy".into()));
        }
        let (target_dir, root_name) = match &self.destination {
            Destination::Into(dir) => (dir.clone(), None),
            Destination::As(path) => {
                if self.sources.len() != 1 {
                    return Err(OpError::Invalid(
                        "a new name needs exactly one source".into(),
                    ));
                }
                match (path.parent(), path.file_name()) {
                    (Some(dir), Some(name)) => (dir.to_owned(), Some(name.to_owned())),
                    _ => return Err(OpError::Invalid("target has no name".into())),
                }
            }
        };
        if let Err(source) = fs::metadata(&target_dir).and_then(|m| {
            if m.is_dir() {
                Ok(())
            } else {
                Err(io::Error::from(io::ErrorKind::NotADirectory))
            }
        }) {
            return Err(OpError::Io {
                path: target_dir,
                source,
            });
        }

        // A move on one volume renames whole items (upstream
        // `TFileSystemMoveOperation.Recursive`).
        let recursive = match self.mode {
            Mode::Copy => true,
            Mode::Move => !self
                .sources
                .iter()
                .all(|s| s.parent().is_some_and(|p| same_volume(p, &target_dir))),
        };
        let mut skip_all_errors = false;
        let mut builder = TreeBuilder {
            ctx: &mut *ctx,
            symlinks: match self.mode {
                Mode::Copy => self.options.symlinks,
                Mode::Move => Symlinks::DontFollow,
            },
            recursive,
            skip_all_errors: &mut skip_all_errors,
            complete: true,
        };
        let mut roots = Vec::new();
        for source in &self.sources {
            if let Some(node) = builder.add_item(source)? {
                roots.push(node);
            }
        }
        let built_completely = builder.complete;

        let mut progress = Progress::default();
        for root in &roots {
            let (files, bytes) = root.stats();
            progress.total_files += files;
            progress.total_bytes += bytes;
        }
        let mut copier = Copier {
            ctx: &mut *ctx,
            mode: self.mode,
            conflicts: FileConflicts {
                file_exists: self.options.file_exists,
                duplicate_rename: self.options.duplicate_rename,
                append: false,
            },
            dir_exists: self.options.dir_exists,
            options: self.options.clone(),
            progress,
            skip_all_same: false,
            skip_all_special: false,
            skip_all_big: false,
            skip_all_errors,
            trees: if self.options.correct_links {
                self.sources.iter().map(|path| real_place(path)).collect()
            } else {
                Vec::new()
            },
            try_anyway: false,
            buffer: Vec::new(),
            depth: 0,
            top_target: PathBuf::new(),
        };
        let mut comments = self
            .options
            .process_comments
            .then(crate::descript::Comments::new);
        let several = roots.len() > 1;
        let mut processed = true;
        for root in &mut roots {
            // Upstream skips a selected `descript.ion` among other items:
            // their comments are carried one by one. One in a legacy code
            // page cannot be read for that and goes as any other file.
            if several
                && root.entry.name == crate::descript::DESCRIPT_ION
                && let Some(comments) = &mut comments
                && root.path.parent().is_some_and(|dir| comments.readable(dir))
            {
                continue;
            }
            let ok = copier.process_nodes(
                std::slice::from_mut(root),
                &target_dir,
                root_name.as_deref(),
            );
            let ok = match ok {
                Ok(ok) => ok,
                Err(err) => {
                    if let Some(comments) = comments.take() {
                        comments.save();
                    }
                    return Err(err);
                }
            };
            if ok && let Some(comments) = &mut comments {
                match self.mode {
                    Mode::Copy => comments.copy(&root.path, &copier.top_target),
                    Mode::Move => comments.moved(&root.path, &copier.top_target),
                }
            }
            processed &= ok;
        }
        if let Some(comments) = comments {
            comments.save();
        }
        let progress = copier.progress.clone();
        ctx.progress_now(&progress);
        Ok(OpOutcome {
            complete: processed && built_completely,
        })
    }
}

#[cfg(test)]
mod tests;
