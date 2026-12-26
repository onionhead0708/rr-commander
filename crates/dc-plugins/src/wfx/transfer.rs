// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Copying and moving a selection: what is in it, where each entry goes, and
//! what is deleted after a move. One loop for all directions.

use dc_core::journal::Action;
use std::{
    collections::HashMap,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

use dc_core::{
    ask::{Choice, Question},
    entry::EntryKind,
    names::next_copy_name,
    operation::OpError,
    options::Symlinks,
};
use dc_vfs_archive::place::set_dir_times;

use crate::{
    plugin::PluginError,
    wfx::{
        engine::{Engine, Way},
        entry::{Remote, is_plain},
        upload::Uploads,
    },
};

/// Folders inside folders, at most: ends link loops.
const MAX_DEPTH: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Download,
    Upload,
    /// Within the plugin.
    Within,
}

/// What goes where.
#[derive(Clone, Debug)]
pub struct Job {
    pub direction: Direction,
    pub from: PathBuf,
    /// Relative to `from`; what they name lands directly in `to`.
    pub names: Vec<OsString>,
    pub to: PathBuf,
    /// For a single one.
    pub new_name: Option<OsString>,
    pub move_: bool,
}

impl Job {
    /// An error if a name leads somewhere else.
    pub fn check(&self) -> Result<(), OpError> {
        check_names(&self.names)?;
        if let Some(name) = &self.new_name {
            let path = Path::new(name);
            let plain = is_plain(path) && path.components().count() == 1;
            let separator = name
                .as_encoded_bytes()
                .iter()
                .any(|&b| std::path::is_separator(b.into()));
            if !plain || separator || self.names.len() != 1 {
                return Err(OpError::Invalid(format!(
                    "{}: not a file name",
                    name.display()
                )));
            }
        }
        if self.direction == Direction::Within {
            for name in &self.names {
                if self.to.starts_with(self.from.join(name)) {
                    return Err(OpError::Invalid(format!(
                        "{}: cannot copy a folder into itself",
                        name.display()
                    )));
                }
            }
        }
        Ok(())
    }

    /// The path of the selected entry `top` below `to`.
    pub fn target(&self, top: usize) -> PathBuf {
        let name = &self.names[top];
        self.to.join(match &self.new_name {
            Some(new_name) => new_name,
            None => Path::new(name).file_name().unwrap_or(name),
        })
    }

    pub fn is_upload(&self) -> bool {
        self.direction == Direction::Upload
    }
}

pub fn check_names(names: &[OsString]) -> Result<(), OpError> {
    for name in names {
        if name.is_empty() || !is_plain(Path::new(name)) {
            return Err(OpError::Invalid(format!(
                "{}: not a file name",
                name.display()
            )));
        }
    }
    Ok(())
}

/// Something to transfer or delete.
pub struct Item {
    /// Below the source directory.
    pub rel: PathBuf,
    pub remote: Remote,
    /// The selected entry it belongs to, by index.
    pub top: usize,
}

/// What to do with links.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Links {
    /// Follow them or leave them out, as the options say.
    Option,
    /// Leave them out: a move never follows them, and a plugin can neither
    /// make them nor tell where they point.
    Leave,
    /// They are entries like files.
    Keep,
}

/// What became of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    Skipped,
    /// It arrived, but the source must stay.
    Copied,
    /// It arrived, and nothing needs the source any more.
    Safe,
}

impl Engine<'_> {
    fn show_source(&self, upload: bool, path: &Path) -> PathBuf {
        if upload {
            path.to_owned()
        } else {
            self.show(path)
        }
    }

    /// Everything selected, folders before their contents.
    pub fn collect(
        &mut self,
        from: &Path,
        names: &[OsString],
        local: bool,
        links: Links,
    ) -> Result<Vec<Item>, OpError> {
        let mut items = Vec::new();
        for (top, name) in names.iter().enumerate() {
            let rel = PathBuf::from(name);
            let path = from.join(&rel);
            let show = self.show_source(local, &path);
            let remote = self.attempt(&show, "read", |e| {
                if local {
                    return Ok(dc_vfs_local::stat_entry(&path)?.into());
                }
                e.look(&path)?
                    .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound).into())
            })?;
            match remote {
                Some(remote) => {
                    let item = Item { rel, remote, top };
                    self.collect_item(from, item, local, links, 0, &mut items)?;
                }
                None => self.keep(&rel),
            }
        }
        Ok(items)
    }

    fn collect_item(
        &mut self,
        from: &Path,
        mut item: Item,
        local: bool,
        links: Links,
        depth: usize,
        items: &mut Vec<Item>,
    ) -> Result<(), OpError> {
        let path = from.join(&item.rel);
        let show = self.show_source(local, &path);
        if let EntryKind::Symlink { target_is_dir, .. } = item.remote.entry.kind
            && links != Links::Keep
        {
            if !self.follow(&show, links)? {
                self.complete = false;
                self.keep(&item.rel);
                return Ok(());
            }
            let kind = if target_is_dir == Some(true) {
                EntryKind::Dir
            } else {
                EntryKind::File
            };
            // A plugin only knows the size of the link.
            let mut size = None;
            if local {
                let length = self.attempt(&show, "read", |_| Ok(fs::metadata(&path)?.len()))?;
                if length.is_none() {
                    self.keep(&item.rel);
                    return Ok(());
                }
                size = length;
            }
            let modified = item.remote.entry.modified;
            item.remote = Remote::made(&item.remote.entry.name, kind, size);
            item.remote.entry.modified = modified.filter(|_| !local);
        }
        if !item.remote.is_dir() {
            items.push(item);
            return Ok(());
        }
        if depth >= MAX_DEPTH {
            self.keep(&item.rel);
            return self.ask_skip(
                &show,
                "read",
                "too many folders inside each other (a link loop?)",
            );
        }
        let entries = self.attempt(&show, "read", |e| {
            if !local {
                let listed = e.list(&path)?;
                return Ok((listed.entries, listed.dropped));
            }
            let mut entries = Vec::new();
            for entry in fs::read_dir(&path)? {
                entries.push(dc_vfs_local::stat_entry(&entry?.path())?.into());
            }
            Ok((entries, 0))
        })?;
        let Some((entries, dropped)) = entries else {
            self.keep(&item.rel);
            return Ok(());
        };
        if dropped > 0 {
            // There is something in it that cannot be reached.
            self.complete = false;
            self.keep(&item.rel);
        }
        let (rel, top) = (item.rel.clone(), item.top);
        items.push(item);
        let mut seen = std::collections::HashSet::new();
        for remote in entries {
            if !seen.insert(remote.entry.name.clone()) {
                continue;
            }
            let rel = rel.join(&remote.entry.name);
            let item = Item { rel, remote, top };
            self.collect_item(from, item, local, links, depth + 1, items)?;
        }
        Ok(())
    }

    /// Whether to follow the link at `show`.
    fn follow(&mut self, show: &Path, links: Links) -> Result<bool, OpError> {
        if links == Links::Leave {
            self.ask_skip(
                show,
                "move",
                "links cannot be moved between a plugin and here",
            )?;
            return Ok(false);
        }
        match self.symlinks {
            Symlinks::Follow => return Ok(true),
            Symlinks::DontFollow => return Ok(false),
            Symlinks::Ask => {}
        }
        let answer = self
            .caller
            .ctx
            .ask(Question::follow_symlink(show.to_owned()));
        self.caller.ctx.check()?;
        match answer.choice {
            Choice::All => self.symlinks = Symlinks::Follow,
            Choice::SkipAll => self.symlinks = Symlinks::DontFollow,
            _ => {}
        }
        Ok(matches!(answer.choice, Choice::Yes | Choice::All))
    }

    /// Copies, and for a move deletes what arrived.
    pub fn transfer(&mut self, job: &Job) -> Result<(), OpError> {
        let links = match job.direction {
            Direction::Within => Links::Keep,
            _ if job.move_ => Links::Leave,
            _ => Links::Option,
        };
        let items = self.collect(&job.from, &job.names, job.is_upload(), links)?;
        for item in items.iter().filter(|item| !item.remote.is_dir()) {
            self.caller.meter.add(item.remote.entry.size);
        }
        // Where each folder went; a folder missing here was skipped, and
        // everything in it is too.
        let mut dirs: HashMap<&Path, PathBuf> = HashMap::new();
        let mut made = Vec::new();
        let mut uploads = Uploads::default();
        for item in &items {
            self.caller.ctx.check()?;
            let target = if item.rel == Path::new(&job.names[item.top]) {
                Some(job.target(item.top))
            } else {
                item.rel
                    .parent()
                    .and_then(|parent| dirs.get(parent))
                    .map(|parent| parent.join(item.rel.file_name().unwrap_or_default()))
            };
            let source = job.from.join(&item.rel);
            if item.remote.is_dir() {
                let new = match target {
                    Some(target) => self.target_dir(job, item, &source, target)?,
                    None => None,
                };
                match new {
                    Some((target, new)) => {
                        if new && self.options.attributes.times {
                            made.push((target.clone(), item.remote.entry.modified));
                        }
                        dirs.insert(&item.rel, target);
                    }
                    None => self.keep(&item.rel),
                }
                continue;
            }
            let sent = self.file(job, item, &source, target, &mut uploads)?;
            let gone = match (sent, job.direction) {
                _ if !job.move_ => true,
                (Sent::Safe, Direction::Download) => {
                    let show = self.show(&source);
                    let deleted = self
                        .attempt(&show, "delete", |e| e.delete_file(&source))?
                        .is_some();
                    if deleted {
                        self.caller.ctx.done(Action::Delete, &show, None);
                    }
                    deleted
                }
                (sent, _) => sent == Sent::Safe,
            };
            if sent == Sent::Skipped || !gone {
                self.complete = false;
                self.keep(&item.rel);
            }
        }
        if job.move_ {
            self.finish_uploads(uploads)?;
        }
        if job.direction == Direction::Download {
            set_dir_times(made);
        }
        if job.move_ {
            self.remove_dirs(job, &items)?;
        }
        Ok(())
    }

    /// One file, or link within the plugin. Without a `target` its folder
    /// was skipped.
    fn file(
        &mut self,
        job: &Job,
        item: &Item,
        source: &Path,
        target: Option<PathBuf>,
        uploads: &mut Uploads,
    ) -> Result<Sent, OpError> {
        self.caller.meter.begin(item.remote.entry.size);
        let sent = match target {
            None => Ok(Sent::Skipped),
            Some(_)
                if job.direction != Direction::Within
                    && item.remote.entry.kind == EntryKind::Special =>
            {
                tracing::debug!(path = %source.display(), "special file not copied");
                Ok(Sent::Skipped)
            }
            Some(target) => {
                let progress = &mut self.caller.meter.progress;
                progress.current_from = if job.is_upload() {
                    source.to_owned()
                } else {
                    self.session.plugin().show(source)
                };
                progress.current_to = if job.direction == Direction::Download {
                    target.clone()
                } else {
                    self.session.plugin().show(&target)
                };
                self.caller.report();
                match job.direction {
                    Direction::Download => self.download(job, item, source, target),
                    Direction::Upload => self.upload(job, item, source, target, uploads),
                    Direction::Within => self.copy_move(job, item, source, target),
                }
            }
        };
        if matches!(sent, Ok(Sent::Copied | Sent::Safe)) {
            let action = match job.move_ && job.direction == Direction::Within {
                true => Action::Move,
                false => Action::Copy,
            };
            let progress = &self.caller.meter.progress;
            self.caller
                .ctx
                .done(action, &progress.current_from, Some(&progress.current_to));
        }
        self.caller.meter.end();
        self.caller.report();
        sent
    }

    /// The folder for `item`, and whether it is new.
    fn target_dir(
        &mut self,
        job: &Job,
        item: &Item,
        source: &Path,
        mut target: PathBuf,
    ) -> Result<Option<(PathBuf, bool)>, OpError> {
        let show = self.show_source(job.is_upload(), source);
        if job.direction == Direction::Within
            && source == target
            && !self.beside(job, &show, true, &mut target)?
        {
            return Ok(None);
        }
        let local = job.direction == Direction::Download;
        match self.clear_the_way(&show, &item.remote.entry, &mut target, local, true)? {
            Way::Skip | Way::Replace => Ok(None),
            Way::Merge => Ok(Some((target, false))),
            Way::Free => {
                let shown = self.show_source(local, &target);
                let made = self.attempt(&shown, "create directory", |e| {
                    if local {
                        Ok(fs::create_dir(&target)?)
                    } else {
                        e.make_dir(&target)
                    }
                })?;
                Ok(made.map(|()| (target, true)))
            }
        }
    }

    /// Something is copied onto itself: gives it a name beside it if the
    /// options say so (`cm_CopySamePanel`), otherwise it is left out.
    pub fn beside(
        &mut self,
        job: &Job,
        show: &Path,
        is_dir: bool,
        target: &mut PathBuf,
    ) -> Result<bool, OpError> {
        if job.move_ || !self.options.auto_rename_itself {
            self.same_file(show)?;
            return Ok(false);
        }
        let path = target.clone();
        let names = self.attempt(show, "read", |e| e.look(&path))?;
        if names.is_none() {
            return Ok(false);
        }
        let style = self.options.duplicate_rename;
        *target = next_copy_name(&path, is_dir, style, |path| self.is_listed(path));
        Ok(true)
    }

    /// Removes the source folders, deepest first, if nothing is in them.
    fn remove_dirs(&mut self, job: &Job, items: &[Item]) -> Result<(), OpError> {
        for item in items.iter().rev().filter(|item| item.remote.is_dir()) {
            if self.info.links_to_local_files {
                self.complete = false;
                break;
            }
            if self.kept.contains(&item.rel) {
                continue;
            }
            let source = job.from.join(&item.rel);
            let show = self.show_source(job.is_upload(), &source);
            let removed = self.attempt(&show, "delete", |e| {
                if !job.is_upload() {
                    return e.remove_empty_dir(&source);
                }
                match fs::remove_dir(&source) {
                    Ok(()) => Ok(true),
                    Err(err) if err.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(false),
                    Err(err) => Err(err.into()),
                }
            })?;
            if removed != Some(true) {
                self.complete = false;
                self.keep(&item.rel);
            }
        }
        Ok(())
    }

    /// Removes a folder of the plugin after a look into it: some plugins
    /// delete it with everything in it. `false` if it is not empty.
    fn remove_empty_dir(&mut self, path: &Path) -> Result<bool, PluginError> {
        let listed = self.list(path)?;
        if !listed.entries.is_empty() || listed.dropped > 0 {
            return Ok(false);
        }
        match self.remove_dir(path) {
            // It went with its last file.
            Err(PluginError::Failed { .. }) if self.look_again(path)?.is_none() => Ok(true),
            result => result.map(|()| true),
        }
    }
}
