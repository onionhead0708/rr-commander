// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Copying entries out of an archive (upstream `TWcxArchiveCopyOutOperation`,
//! `doublecmd/src/filesources/wcxarchive/uwcxarchivecopyoutoperation.pas`).

use dc_core::journal::{Action, Area};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

use dc_core::{
    entry::EntryKind,
    operation::{OpContext, OpError, OpOutcome, Operation, Progress},
    options::{DuplicateRename, FileExists},
};

use crate::{
    format::Format,
    index::{Item, relative},
    place::{Destination, entry_target, set_dir_times, set_properties},
    read::{for_each, read_index},
};

/// Options of [`ExtractOperation`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractOptions {
    /// What to do when a file is in the way (default: ask).
    pub file_exists: FileExists,
    /// How auto-rename names are made.
    pub duplicate_rename: DuplicateRename,
    /// The name a single extracted item gets in the destination instead of
    /// its own.
    pub rename: Option<Rename>,
}

/// A new name for an extracted item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rename {
    /// The item's path, relative to the directory it was selected in.
    pub from: String,
    /// The new name; the item lands directly in the destination.
    pub to: String,
}

impl Rename {
    /// Where the entry `rel` goes, relative to the destination.
    pub(crate) fn apply(&self, rel: &str) -> Option<String> {
        let below = rel.strip_prefix(&self.from)?;
        (below.is_empty() || below.starts_with('/')).then(|| format!("{}{below}", self.to))
    }
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            file_exists: FileExists::Ask,
            duplicate_rename: DuplicateRename::LegacyWithCopy,
            rename: None,
        }
    }
}

/// Extracts entries to a local directory.
pub struct ExtractOperation {
    archive: PathBuf,
    format: Format,
    base: String,
    items: Vec<String>,
    dest: PathBuf,
    options: ExtractOptions,
    /// After a run: the selected entries that are not directories.
    selected_files: HashSet<String>,
    /// After a run: what was written, by archive path.
    extracted: HashMap<String, PathBuf>,
}

impl ExtractOperation {
    /// Extracts `items` (paths inside the archive, directories with their
    /// contents) into `dest`. They are taken relative to `base`, the archive
    /// directory they were selected in: `base = "a"`, item `"a/b/c"` lands in
    /// `dest/b/c`. An empty `items` extracts everything below `base`.
    pub fn new(
        archive: PathBuf,
        format: Format,
        base: &str,
        items: Vec<String>,
        dest: PathBuf,
        options: ExtractOptions,
    ) -> Self {
        Self {
            archive,
            format,
            base: base.to_owned(),
            items,
            dest,
            options,
            selected_files: HashSet::new(),
            extracted: HashMap::new(),
        }
    }

    /// After a run: the selected entries that are not directories (files,
    /// links, special files), by archive path.
    pub fn selected_files(&self) -> &HashSet<String> {
        &self.selected_files
    }

    /// After a run: the entries written to disk (skipped and failed ones
    /// are missing), by archive path, with where they went.
    pub fn extracted(&self) -> &HashMap<String, PathBuf> {
        &self.extracted
    }
}

/// Copying one stream; `Read` errors are the archive's, `Write` the target's.
enum StreamError {
    Read(io::Error),
    Write(io::Error),
    Op(OpError),
}

struct Extractor<'a> {
    ctx: &'a mut OpContext,
    archive: &'a Path,
    dest: Destination,
    progress: Progress,
    /// Extracted files by archive path, for tar hard links.
    extracted: HashMap<String, PathBuf>,
    /// Paths of entries that were not written. An archive can have several
    /// entries of one path; a move must not delete them if one was skipped.
    missing: HashSet<String>,
    buffer: Vec<u8>,
}

impl Operation for ExtractOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.set_area(Area::Archives);
        let archive_err = |source| OpError::Io {
            path: self.archive.clone(),
            source,
        };
        let index = read_index(&self.archive, self.format).map_err(archive_err)?;
        let items = if self.items.is_empty() {
            vec![self.base.clone()]
        } else {
            self.items.clone()
        };
        let mut selected = index.expand(&items);
        selected.remove(""); // the root itself is not an entry
        let mut progress = Progress::default();
        self.selected_files.clear();
        self.extracted.clear();
        for item in index.items().iter().filter(|i| selected.contains(&i.path)) {
            if item.entry.kind != EntryKind::Dir {
                self.selected_files.insert(item.path.clone());
                progress.total_files += 1;
                progress.total_bytes += item.entry.size;
            }
        }
        let mut x = Extractor {
            ctx,
            archive: &self.archive,
            dest: Destination::new(&self.dest, self.options.clone()),
            progress,
            extracted: HashMap::new(),
            missing: HashSet::new(),
            buffer: vec![0; 256 * 1024],
        };
        // Directories first, also those that only exist as parents, so
        // empty ones are extracted too; their times are set at the end.
        let mut dirs: Vec<(PathBuf, Option<SystemTime>)> = Vec::new();
        for item in index.items() {
            if item.entry.kind == EntryKind::Dir && selected.contains(&item.path) {
                let rel = relative(&self.base, &item.path);
                if let Some(target) = x.dest.make_dir(x.ctx, rel)? {
                    dirs.push((target, item.entry.modified));
                }
            }
        }
        let wanted: HashSet<&str> = selected.iter().map(String::as_str).collect();
        let mut stop: Option<OpError> = None;
        for_each(&self.archive, self.format, false, &mut |item, data| {
            if item.entry.kind == EntryKind::Dir || !wanted.contains(item.path.as_str()) {
                return Ok(true);
            }
            let rel = relative(&self.base, &item.path).to_owned();
            match x.extract(item, &rel, data) {
                Ok(()) => Ok(true),
                Err(err) => {
                    stop = Some(err);
                    Ok(false)
                }
            }
        })
        .map_err(archive_err)?;
        if let Some(err) = stop {
            return Err(err);
        }
        set_dir_times(dirs);
        x.ctx.progress_now(&x.progress);
        let complete = x.dest.complete;
        self.extracted = x.extracted;
        self.extracted.retain(|path, _| !x.missing.contains(path));
        Ok(OpOutcome { complete })
    }
}

impl Extractor<'_> {
    fn ask(&mut self, path: &Path, action: &'static str, err: &io::Error) -> Result<(), OpError> {
        self.dest.ask(self.ctx, path, action, err)
    }

    fn extract(
        &mut self,
        item: &Item,
        rel: &str,
        data: Option<&mut dyn Read>,
    ) -> Result<(), OpError> {
        self.ctx.check()?;
        self.progress.current_from = self.archive.join(&item.path);
        self.progress.current_total_bytes = item.entry.size;
        self.progress.current_done_bytes = 0;
        let done = self.extract_inner(item, rel, data).map(|written| {
            if !written {
                self.missing.insert(item.path.clone());
            }
        });
        self.progress.done_files += 1;
        self.progress.done_bytes += item
            .entry
            .size
            .saturating_sub(self.progress.current_done_bytes);
        self.ctx.progress(&self.progress);
        done
    }

    /// Whether the entry was written.
    fn extract_inner(
        &mut self,
        item: &Item,
        rel: &str,
        data: Option<&mut dyn Read>,
    ) -> Result<bool, OpError> {
        if item.entry.kind == EntryKind::Special {
            tracing::debug!(path = item.path, "special file not extracted");
            self.dest.complete = false;
            return Ok(false);
        }
        let source = self.archive.join(&item.path);
        let Some(target) = self.dest.make_room(self.ctx, &source, &item.entry, rel)? else {
            return Ok(false);
        };
        self.progress.current_to = target.clone();
        match (&item.entry.kind, &item.hard_link) {
            (EntryKind::Symlink { target: link, .. }, _) => {
                let mut text = link.to_string_lossy().into_owned();
                if text.is_empty()
                    && let Some(data) = data
                {
                    let _ = data.take(64 * 1024).read_to_string(&mut text);
                }
                if let Err(err) = make_symlink(Path::new(&text), &target) {
                    return self.ask(&target, "create link", &err).map(|()| false);
                }
            }
            (_, Some(other)) => match self.extracted.get(other).cloned() {
                Some(existing) => {
                    if let Err(err) = fs::hard_link(&existing, &target) {
                        return self.ask(&target, "create link", &err).map(|()| false);
                    }
                }
                None => {
                    tracing::debug!(path = item.path, other, "hard link target not extracted");
                    self.dest.complete = false;
                    return Ok(false);
                }
            },
            _ => {
                let mut empty = io::empty();
                let data: &mut dyn Read = match data {
                    Some(data) => data,
                    None => &mut empty,
                };
                match self.write_file(data, &target) {
                    Ok(()) => {}
                    Err(StreamError::Op(err)) => return Err(err),
                    Err(StreamError::Read(err)) => {
                        return self
                            .ask(&self.archive.join(&item.path), "read", &err)
                            .map(|()| false);
                    }
                    Err(StreamError::Write(err)) => {
                        return self.ask(&target, "write", &err).map(|()| false);
                    }
                }
                set_properties(&item.entry, &target);
            }
        }
        self.ctx.done(Action::Extract, &source, Some(&target));
        self.extracted.insert(item.path.clone(), target);
        Ok(true)
    }

    /// Streams `data` into a new `target`; a partial file is removed.
    fn write_file(&mut self, data: &mut dyn Read, target: &Path) -> Result<(), StreamError> {
        let mut out = File::create(target).map_err(StreamError::Write)?;
        let result = (|| loop {
            self.ctx.check().map_err(StreamError::Op)?;
            let n = match data.read(&mut self.buffer) {
                Ok(0) => return out.flush().map_err(StreamError::Write),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(StreamError::Read(e)),
            };
            out.write_all(&self.buffer[..n])
                .map_err(StreamError::Write)?;
            self.progress.current_done_bytes += n as u64;
            self.progress.done_bytes += n as u64;
            self.ctx.progress(&self.progress);
        })();
        if result.is_err() {
            drop(out);
            let _ = fs::remove_file(target);
        }
        result
    }
}

fn make_symlink(text: &Path, link: &Path) -> io::Result<()> {
    dc_vfs_local::make_symlink(text, link, None)
}

/// Writes the entry `path` of `archive` (a file, link or directory with its
/// contents) at exactly `dest`, which must not exist yet. For file promises
/// of drags (PLAN.md §5): no questions, the first error ends it.
/// `cancelled` is polled between chunks; a cancelled or failed run leaves
/// the partial result for the caller to remove.
pub fn extract_entry(
    archive: &Path,
    format: Format,
    path: &str,
    dest: &Path,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<()> {
    let prefix = format!("{path}/");
    let mut found = false;
    let mut buffer = vec![0u8; 256 * 1024];
    for_each(archive, format, false, &mut |item, data| {
        if item.path != path && !item.path.starts_with(&prefix) {
            return Ok(true);
        }
        if cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        found = true;
        let target = entry_target(dest, path, &item.path)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        match &item.entry.kind {
            EntryKind::Dir => fs::create_dir_all(&target)?,
            EntryKind::Special => {}
            EntryKind::Symlink { target: link, .. } => {
                let mut text = link.to_string_lossy().into_owned();
                if text.is_empty()
                    && let Some(data) = data
                {
                    data.take(64 * 1024).read_to_string(&mut text)?;
                }
                make_symlink(Path::new(&text), &target)?;
            }
            EntryKind::File if item.hard_link.is_some() => {
                tracing::debug!(path = item.path, "hard link not written");
            }
            EntryKind::File => {
                let mut out = File::create_new(&target)?;
                if let Some(data) = data {
                    loop {
                        if cancelled() {
                            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                        }
                        let n = match data.read(&mut buffer) {
                            Ok(0) => break,
                            Ok(n) => n,
                            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                            Err(e) => return Err(e),
                        };
                        out.write_all(&buffer[..n])?;
                    }
                }
                drop(out);
                set_properties(&item.entry, &target);
            }
        }
        Ok(true)
    })?;
    if !found {
        // A directory that exists only as the parent of other entries is
        // still listed by the walk above; nothing matched at all.
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{path}: not in the archive"),
        ));
    }
    Ok(())
}
