// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Copying entries out with an external archiver (upstream
//! `TMultiArchiveCopyOutOperation`,
//! `doublecmd/src/filesources/multiarchive/umultiarchivecopyoutoperation.pas`).
//!
//! As upstream, the file-exists questions come first, for all files; then
//! the archiver extracts what is left into a temporary directory next to
//! the targets (on their file system), from which the files are moved to
//! where they go. A target is only replaced once its new file is there.

use dc_core::journal::{Action, Area};
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use dc_core::{
    entry::{EntryKind, FileEntry},
    operation::{OpContext, OpError, OpOutcome, Operation, Progress},
};
use dc_vfs_local::conflict::{FileConflicts, Resolution};

use super::{
    MultiArcAddon, MultiArcError, PasswordPrompt,
    command::{ListName, bytes_os, per_file},
    tool::{Listed, Target, Tool, asker},
};
use crate::{
    extract::ExtractOptions,
    index::relative,
    place::{Destination, entry_target, link_on_the_way, set_dir_times},
};

/// Extracts entries to a local directory with an addon's `Extract` command.
pub struct MultiArcExtractOperation {
    addon: MultiArcAddon,
    archive: PathBuf,
    base: String,
    items: Vec<String>,
    dest: PathBuf,
    options: ExtractOptions,
    password: Option<String>,
    prompt: Option<Arc<dyn PasswordPrompt>>,
    selected_files: HashSet<String>,
    extracted: HashMap<String, PathBuf>,
}

/// The path inside a directory the archiver writes `name` to.
pub(crate) fn disk_path(name: &[u8]) -> PathBuf {
    name.split(|b| *b == b'/')
        .filter(|part| !part.is_empty() && *part != b".")
        .map(|part| bytes_os(part.to_vec()))
        .collect()
}

/// Whether a directory on the way from `root` to `root/rel` is a link.
fn through_link(root: &Path, rel: &Path) -> bool {
    let mut path = root.to_owned();
    let parts: Vec<_> = rel.components().collect();
    for part in parts.iter().take(parts.len().saturating_sub(1)) {
        path.push(part);
        if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
            return true;
        }
    }
    false
}

/// Moves what the archiver wrote at `from` to `to`, replacing a file
/// there; copies across file systems.
pub(crate) fn move_file(from: &Path, to: &Path) -> io::Result<()> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::CrossesDevices => {
            let metadata = fs::symlink_metadata(from)?;
            if metadata.file_type().is_symlink() {
                let text = fs::read_link(from)?;
                let _ = fs::remove_file(to);
                symlink(&text, to)?;
            } else {
                let partial = to.with_extension("dc-partial");
                fs::copy(from, &partial)?;
                if let Ok(modified) = metadata.modified() {
                    let _ = dc_vfs_local::set_modified(&partial, modified);
                }
                fs::rename(&partial, to)?;
            }
            fs::remove_file(from)
        }
        Err(err) => Err(err),
    }
}

fn symlink(text: &Path, link: &Path) -> io::Result<()> {
    dc_vfs_local::make_symlink(text, link, None)
}

/// A temporary directory that an archiver works in; removed when dropped.
pub struct WorkDir(PathBuf);

impl WorkDir {
    /// Where it is.
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        crate::place::remove_work_dir(&self.0);
    }
}

/// A temporary directory in `dir` for the archiver to extract into.
pub fn work_dir(dir: &Path) -> io::Result<WorkDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".dc-multiarc-");
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    Ok(WorkDir(builder.tempdir_in(dir)?.keep()))
}

/// A file to extract: its archive path, the archiver's name, where it goes.
struct Planned {
    path: String,
    name: Vec<u8>,
    size: u64,
    target: PathBuf,
}

impl MultiArcExtractOperation {
    /// Extracts `items` of `archive` into `dest`, relative to `base`, as
    /// [`crate::ExtractOperation::new`].
    pub fn new(
        addon: MultiArcAddon,
        archive: PathBuf,
        base: &str,
        items: Vec<String>,
        dest: PathBuf,
        options: ExtractOptions,
    ) -> Self {
        Self {
            addon,
            archive,
            base: base.to_owned(),
            items,
            dest,
            options,
            password: None,
            prompt: None,
            selected_files: HashSet::new(),
            extracted: HashMap::new(),
        }
    }

    /// The password for `%W`. Default: none (ADR-000109).
    pub fn with_password(mut self, password: Option<String>) -> Self {
        self.password = password;
        self
    }

    /// Asks `prompt` when the archiver wants a password, and fills `%W`
    /// with the one it knows.
    pub fn with_password_prompt(mut self, prompt: Option<Arc<dyn PasswordPrompt>>) -> Self {
        self.prompt = prompt;
        self
    }

    /// After a run: the selected entries that are not directories, by
    /// archive path.
    pub fn selected_files(&self) -> &HashSet<String> {
        &self.selected_files
    }

    /// After a run, also a failed one: the entries written to disk, by
    /// archive path, with where they went.
    pub fn extracted(&self) -> &HashMap<String, PathBuf> {
        &self.extracted
    }

    /// Where `entry` (at `rel`) goes, after the file-exists rules; `None`
    /// skips it. Unlike [`Destination::make_room`] nothing in the way is
    /// removed: the new file replaces it when it is there.
    fn plan_target(
        &self,
        ctx: &mut OpContext,
        dest: &mut Destination,
        conflicts: &mut FileConflicts,
        path: &str,
        entry: &FileEntry,
        rel: &str,
    ) -> Result<Option<PathBuf>, OpError> {
        if let Some(link) = link_on_the_way(&self.dest, rel) {
            let err = io::Error::other("the path goes through a symbolic link");
            dest.ask(ctx, &link, "extract", &err)?;
            return Ok(None);
        }
        let mut target = self.dest.join(rel);
        if let Some(parent) = target.parent()
            && let Err(err) = fs::create_dir_all(parent)
        {
            dest.ask(ctx, parent, "create directory", &err)?;
            return Ok(None);
        }
        let source = self.archive.join(path);
        while let Ok(metadata) = fs::symlink_metadata(&target) {
            if metadata.is_dir() {
                let err = io::Error::other("a directory with this name is in the way");
                dest.ask(ctx, &target, "extract", &err)?;
                return Ok(None);
            }
            match conflicts.resolve(ctx, &source, entry, &mut target, &metadata)? {
                Resolution::Skip | Resolution::Add { .. } => {
                    dest.complete = false;
                    return Ok(None);
                }
                Resolution::Renamed => continue,
                Resolution::Overwrite => break,
            }
        }
        Ok(Some(target))
    }

    fn plan(
        &self,
        ctx: &mut OpContext,
        listed: &Listed,
        dest: &mut Destination,
        progress: &mut Progress,
        dirs: &mut Vec<(PathBuf, Option<SystemTime>)>,
    ) -> Result<(HashSet<String>, Vec<Planned>), OpError> {
        let index = &listed.index;
        let items = if self.items.is_empty() {
            vec![self.base.clone()]
        } else {
            self.items.clone()
        };
        let mut selected = index.expand(&items);
        selected.remove("");
        let mut files = HashSet::new();
        for item in index.items().iter().filter(|i| selected.contains(&i.path)) {
            if item.entry.kind != EntryKind::Dir {
                files.insert(item.path.clone());
                progress.total_files += 1;
                progress.total_bytes += item.entry.size;
            }
        }
        for item in index.items() {
            if item.entry.kind == EntryKind::Dir && selected.contains(&item.path) {
                let rel = relative(&self.base, &item.path);
                if let Some(target) = dest.make_dir(ctx, rel)? {
                    dirs.push((target, item.entry.modified));
                }
            }
        }
        let mut conflicts = FileConflicts {
            file_exists: self.options.file_exists,
            duplicate_rename: self.options.duplicate_rename,
            append: false,
        };
        let mut planned = Vec::new();
        for item in index.items().iter().filter(|i| files.contains(&i.path)) {
            ctx.check()?;
            if item.entry.kind == EntryKind::Special {
                tracing::debug!(path = item.path, "special file not extracted");
                dest.complete = false;
                continue;
            }
            let Some(name) = listed.names.get(&item.path) else {
                continue;
            };
            let rel = relative(&self.base, &item.path);
            if let Some(target) =
                self.plan_target(ctx, dest, &mut conflicts, &item.path, &item.entry, rel)?
            {
                planned.push(Planned {
                    path: item.path.clone(),
                    name: name.clone(),
                    size: item.entry.size,
                    target,
                });
            }
        }
        Ok((files, planned))
    }
}

impl Operation for MultiArcExtractOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.set_area(Area::Archives);
        self.selected_files.clear();
        self.extracted.clear();
        ctx.check()?;
        let archive = self.archive.clone();
        let error = |err: MultiArcError| err.into_op_error(&archive);
        let control = ctx.control().clone();
        let tool = Tool::new(&self.addon, self.password.as_deref())
            .map_err(error)?
            .with_asker(asker(&self.prompt, &control, &self.archive));
        tool.require(&self.addon.extract, "extract")
            .map_err(error)?;
        let cancelled = || control.is_cancelled();
        let listed = tool.list(&self.archive, &cancelled).map_err(error)?;
        ctx.check()?;
        let mut progress = Progress {
            current_from: self.archive.clone(),
            current_to: self.dest.clone(),
            ..Progress::default()
        };
        let mut dest = Destination::new(&self.dest, self.options.clone());
        let mut dirs = Vec::new();
        let (files, planned) = self.plan(ctx, &listed, &mut dest, &mut progress, &mut dirs)?;
        self.selected_files = files;
        ctx.progress_now(&progress);
        if !planned.is_empty() {
            let work = work_dir(&self.dest).map_err(|source| OpError::Io {
                path: self.dest.clone(),
                source,
            })?;
            let template = &self.addon.extract;
            let run = |target: Target<'_>| {
                tool.run(
                    template,
                    &self.archive,
                    work.path(),
                    target,
                    &cancelled,
                    &mut |_, _| {},
                )
            };
            // Files of a run that failed: what is there may be damaged.
            let mut doubtful = HashSet::new();
            let mut results = Vec::new();
            if per_file(template) {
                for file in &planned {
                    ctx.check()?;
                    progress.current_from = self.archive.join(&file.path);
                    ctx.progress(&progress);
                    results.push((
                        self.archive.join(&file.path),
                        run(Target {
                            file_name: Some(&file.name),
                            ..Target::default()
                        }),
                    ));
                }
            } else {
                let names: Vec<ListName> = planned
                    .iter()
                    .map(|p| ListName {
                        name: p.name.clone(),
                        is_dir: false,
                    })
                    .collect();
                results.push((
                    self.archive.clone(),
                    run(Target {
                        files: Some(&names),
                        ..Target::default()
                    }),
                ));
            }
            for (path, result) in results {
                match result {
                    Ok(()) => {}
                    Err(MultiArcError::Cancelled) => return Err(OpError::Aborted),
                    Err(err @ (MultiArcError::Failed { .. } | MultiArcError::Wrong { .. })) => {
                        let failed = planned.iter().filter(|file| {
                            !per_file(template) || self.archive.join(&file.path) == path
                        });
                        doubtful.extend(failed.map(|file| file.path.clone()));
                        dest.ask(ctx, &path, "extract", &err.into())?;
                    }
                    Err(err) => return Err(error(err)),
                }
            }
            ctx.check()?;
            for file in &planned {
                // Upstream goes on after `CheckForErrors` with whatever is
                // there. Something is better than nothing, but not than
                // the file it would replace, and it does not count as
                // extracted: moving out of the archive must not delete
                // the entry.
                let doubtful = doubtful.contains(&file.path);
                if doubtful {
                    dest.complete = false;
                    let rel = disk_path(&file.name);
                    if fs::symlink_metadata(work.path().join(&rel)).is_err()
                        || fs::symlink_metadata(&file.target).is_ok()
                    {
                        tracing::warn!(path = file.path, "not extracted: the archiver failed");
                        progress.done_files += 1;
                        progress.done_bytes += file.size;
                        continue;
                    }
                }
                let rel = disk_path(&file.name);
                let from = work.path().join(&rel);
                progress.current_from = self.archive.join(&file.path);
                progress.current_to = file.target.clone();
                let moved = if through_link(work.path(), &rel) {
                    Err(io::Error::other("the path goes through a symbolic link"))
                } else if fs::symlink_metadata(&from).is_err() {
                    Err(io::Error::other("the archiver did not extract it"))
                } else {
                    move_file(&from, &file.target)
                };
                match moved {
                    Ok(()) if doubtful => {}
                    Ok(()) => {
                        ctx.done(Action::Extract, &progress.current_from, Some(&file.target));
                        self.extracted
                            .insert(file.path.clone(), file.target.clone());
                    }
                    Err(err) => dest.ask(ctx, &progress.current_from.clone(), "extract", &err)?,
                }
                progress.done_files += 1;
                progress.done_bytes += file.size;
                ctx.progress(&progress);
            }
        }
        set_dir_times(dirs);
        progress.done_files = progress.total_files;
        progress.done_bytes = progress.total_bytes;
        ctx.progress_now(&progress);
        let complete = dest.complete && self.extracted.len() == self.selected_files.len();
        Ok(OpOutcome { complete })
    }
}

/// Writes the entry `path` of `archive` (a file, link or directory with its
/// contents) at exactly `dest`, which must not exist yet: the counterpart of
/// [`crate::extract_entry`] for file promises. No questions; the first error
/// ends it. A cancelled run ends with an `Interrupted` error; a cancelled or
/// failed run leaves the partial result for the caller to remove.
/// `password` goes into `%W` (no one is asked here).
pub fn extract_entry(
    addon: &MultiArcAddon,
    archive: &Path,
    path: &str,
    dest: &Path,
    password: Option<&str>,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<()> {
    let tool = Tool::new(addon, password)?;
    tool.require(&addon.extract, "extract")?;
    let listed = tool.list(archive, cancelled)?;
    let index = &listed.index;
    let Some(root) = index.get(path) else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{path}: not in the archive"),
        ));
    };
    if fs::symlink_metadata(dest).is_ok() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let wanted = index.expand(&[path.to_owned()]);
    let mut dirs = Vec::new();
    if root.entry.kind == EntryKind::Dir {
        fs::create_dir_all(dest)?;
        for item in index.items() {
            if item.entry.kind == EntryKind::Dir && wanted.contains(&item.path) {
                let target = entry_target(dest, path, &item.path)?;
                fs::create_dir_all(&target)?;
                dirs.push((target, item.entry.modified));
            }
        }
    }
    let files: Vec<(&str, &Vec<u8>)> = index
        .items()
        .iter()
        .filter(|i| {
            wanted.contains(&i.path) && !matches!(i.entry.kind, EntryKind::Dir | EntryKind::Special)
        })
        .filter_map(|i| listed.names.get(&i.path).map(|n| (i.path.as_str(), n)))
        .collect();
    if !files.is_empty() {
        let parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let work = work_dir(parent)?;
        let template = &addon.extract;
        if per_file(template) {
            for (_, name) in &files {
                let target = Target {
                    file_name: Some(name),
                    ..Target::default()
                };
                tool.run(
                    template,
                    archive,
                    work.path(),
                    target,
                    cancelled,
                    &mut |_, _| {},
                )?;
            }
        } else {
            let names: Vec<ListName> = files
                .iter()
                .map(|(_, name)| ListName {
                    name: (*name).clone(),
                    is_dir: false,
                })
                .collect();
            let target = Target {
                files: Some(&names),
                ..Target::default()
            };
            tool.run(
                template,
                archive,
                work.path(),
                target,
                cancelled,
                &mut |_, _| {},
            )?;
        }
        for (item_path, name) in files {
            if cancelled() {
                return Err(MultiArcError::Cancelled.into());
            }
            let rel = disk_path(name);
            if through_link(work.path(), &rel) {
                return Err(io::Error::other(format!(
                    "{item_path}: the path goes through a symbolic link"
                )));
            }
            let target = entry_target(dest, path, item_path)?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            if fs::symlink_metadata(&target).is_ok() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            move_file(&work.path().join(rel), &target)
                .map_err(|err| io::Error::new(err.kind(), format!("{item_path}: {err}")))?;
        }
    }
    set_dir_times(dirs);
    Ok(())
}
