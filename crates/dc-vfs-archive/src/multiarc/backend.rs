// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Changing archives with an external archiver (upstream
//! `TMultiArchiveCopyInOperation`, `TMultiArchiveDeleteOperation` and
//! `TMultiArchiveTestArchiveOperation`,
//! `doublecmd/src/filesources/multiarchive/`).
//!
//! Packing builds the tree to pack in a temporary directory, of hard links
//! to the files where it can (upstream `createWorkingTree`, which it does
//! for programs without `%R`), so the archiver sees exactly what goes in,
//! at the paths it gets in the archive. The archiver works on a copy of the
//! archive, which replaces it only when its listing shows that nothing else
//! went missing; upstream changes the archive itself, and deletes it when
//! packing fails.

use dc_core::journal::{Action, Area};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use dc_core::{
    entry::EntryKind,
    operation::{OpContext, OpError, OpOutcome, Operation, Progress},
};

use super::{
    MultiArcAddon, MultiArcError, PasswordPrompt,
    command::{ListName, os_bytes, per_file, wants_list},
    extract::{MultiArcExtractOperation, WorkDir, disk_path, work_dir},
    tool::{Listed, Target, Tool, archive_dir, asker},
};
use crate::{
    backend::{ArchiveBackend, Change, Extracted, Extraction, Packed, Packing, Removal},
    pack::{NewItem, PackPlan, Source},
    replace::{Stamp, ensure_unchanged, replace, resolve_link},
};

/// An addon as what reads or changes an archive, for the operations of this
/// crate ([`crate::PackOperation::with_backend`],
/// [`crate::DeleteInArchiveOperation::with_backend`], an
/// [`crate::ArchiveAccess`]).
#[derive(Clone)]
pub struct MultiArcBackend {
    addon: MultiArcAddon,
    password: Option<String>,
    prompt: Option<Arc<dyn PasswordPrompt>>,
}

impl std::fmt::Debug for MultiArcBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MultiArcBackend")
            .field("addon", &self.addon.name)
            .field("password", &self.password.as_ref().map(|_| "…"))
            .finish_non_exhaustive()
    }
}

impl MultiArcBackend {
    /// Works with `addon`.
    pub fn new(addon: MultiArcAddon) -> Self {
        Self {
            addon,
            password: None,
            prompt: None,
        }
    }

    /// The password for `%W`, also to encrypt what is packed. Default: none,
    /// or what the prompt knows (ADR-000109).
    pub fn with_password(mut self, password: Option<String>) -> Self {
        self.password = password;
        self
    }

    /// Asks `prompt` when the archiver wants a password.
    pub fn with_password_prompt(mut self, prompt: Option<Arc<dyn PasswordPrompt>>) -> Self {
        self.prompt = prompt;
        self
    }

    /// The addon.
    pub fn addon(&self) -> &MultiArcAddon {
        &self.addon
    }

    /// A tool for `archive` (the one the user named, not a copy).
    fn tool(&self, archive: &Path, ctx: &OpContext) -> Result<Tool<'_>, MultiArcError> {
        Ok(
            Tool::new(&self.addon, self.password.as_deref())?.with_asker(asker(
                &self.prompt,
                ctx.control(),
                archive,
            )),
        )
    }

    fn wrong(&self, reason: String) -> MultiArcError {
        MultiArcError::Wrong {
            addon: self.addon.name.clone(),
            reason,
        }
    }
}

/// An archive being changed: the file it is, and the copy the archiver
/// works on.
struct Copy {
    target: PathBuf,
    stamp: Option<Stamp>,
    /// Holds the copy; removed with it.
    work: WorkDir,
    copy: PathBuf,
}

impl Copy {
    /// A copy of `archive` (none yet if there is no archive) in a temporary
    /// directory next to it, with its name: archivers go by the extension.
    fn new(archive: &Path) -> io::Result<Self> {
        let target = resolve_link(archive)?;
        let stamp = Stamp::of(&target)?;
        if stamp.is_some() && !target.is_file() {
            return Err(io::Error::other("not a file"));
        }
        let work = work_dir(&archive_dir(&target))?;
        let name = target.file_name().unwrap_or_default();
        let copy = work.path().join(name);
        if stamp.is_some() {
            fs::copy(&target, &copy)?;
        }
        Ok(Self {
            target,
            stamp,
            work,
            copy,
        })
    }

    /// Puts the copy in the place of the archive.
    fn commit(self) -> io::Result<()> {
        replace(&self.copy, &self.target, &self.stamp)?;
        drop(self.work);
        Ok(())
    }
}

/// The tree to pack: the new entries at their archive paths, as hard links
/// to the local files, or copies where links cannot be made.
fn stage(plan: &PackPlan, dest: &Path, archive_dir: &Path) -> io::Result<(WorkDir, Vec<ListName>)> {
    // Next to the sources first, where hard links can be made (upstream);
    // else next to the archive.
    let base = plan.add.first().map(|item| item.base.as_path());
    let root = base
        .and_then(|base| work_dir(base).ok())
        .map_or_else(|| work_dir(archive_dir), Ok)?;
    let mut names = Vec::new();
    for item in &plan.add {
        let rel = staged_path(item, dest);
        let path = root.path().join(&rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        match &item.source {
            Source::Dir => fs::create_dir_all(&path)?,
            Source::File(local) => {
                if fs::hard_link(local, &path).is_err() {
                    fs::copy(local, &path)?;
                }
            }
            // An archiver that follows it packs the folder it points to, for
            // ever if that is one the link is in.
            Source::Symlink(_) if item.local.is_dir() => {
                tracing::warn!(path = %item.local.display(), "a link to a folder is not packed");
                continue;
            }
            Source::Symlink(text) => {
                // Archivers follow links (7-Zip without `-snl`): one to
                // where the original points, so the same is packed.
                let to = fs::canonicalize(&item.local).unwrap_or_else(|_| text.clone());
                #[cfg(unix)]
                std::os::unix::fs::symlink(&to, &path)?;
                #[cfg(not(unix))]
                fs::copy(&to, &path)?;
            }
        }
        names.push(ListName {
            name: os_bytes(rel.as_os_str()),
            is_dir: item.is_dir(),
        });
    }
    Ok((root, names))
}

/// Where an entry is put in the tree: the archive directory, then the path
/// below the directory its source was selected in (raw, for names that are
/// not UTF-8).
fn staged_path(item: &NewItem, dest: &Path) -> PathBuf {
    dest.join(&item.below)
}

fn op_io(path: &Path) -> impl Fn(io::Error) -> OpError + '_ {
    |source| OpError::Io {
        path: path.to_owned(),
        source,
    }
}

/// Runs `template` once with the list of `names`, or once per name for
/// `%F`.
fn run_on(
    tool: &Tool<'_>,
    template: &str,
    archive: &Path,
    cwd: &Path,
    names: &[ListName],
    ctx: &OpContext,
) -> Result<(), MultiArcError> {
    let control = ctx.control().clone();
    let cancelled = || control.is_cancelled();
    if per_file(template) {
        for name in names {
            if cancelled() {
                return Err(MultiArcError::Cancelled);
            }
            let target = Target {
                file_name: Some(&name.name),
                ..Target::default()
            };
            tool.run(template, archive, cwd, target, &cancelled, &mut |_, _| {})?;
        }
        Ok(())
    } else {
        let target = Target {
            files: Some(names),
            ..Target::default()
        };
        tool.run(template, archive, cwd, target, &cancelled, &mut |_, _| {})
    }
}

impl MultiArcBackend {
    fn list(
        &self,
        tool: &Tool<'_>,
        archive: &Path,
        ctx: &OpContext,
    ) -> Result<Listed, MultiArcError> {
        let control = ctx.control().clone();
        tool.list(archive, &|| control.is_cancelled())
    }

    fn pack_inner(&self, ctx: &mut OpContext, what: Packing<'_>) -> Result<Packed, OpError> {
        let error = |err: MultiArcError| err.into_op_error(what.archive);
        let io_error = op_io(what.archive);
        let tool = self.tool(what.archive, ctx).map_err(error)?;
        tool.require(&self.addon.add, "pack").map_err(error)?;
        let copy = Copy::new(what.archive).map_err(&io_error)?;
        let old = match copy.stamp {
            Some(_) => self.list(&tool, &copy.target, ctx).map_err(error)?,
            None => Listed::default(),
        };
        ctx.check()?;
        let plan = PackPlan::new(
            ctx,
            what.archive,
            &old.index,
            what.dest,
            what.sources,
            what.options.clone(),
        )?;
        if plan.add.is_empty() {
            return Ok(Packed {
                complete: plan.complete,
                files: Vec::new(),
                unsure: false,
                dirs: plan.dirs,
            });
        }
        let mut progress = plan.progress(what.archive);
        ctx.progress_now(&progress);
        // The directory in the archive, as the archiver spells it.
        let dest = match old.names.get(what.dest) {
            Some(name) => disk_path(name),
            None => PathBuf::from(what.dest),
        };
        let (tree, names) = stage(&plan, &dest, copy.work.path()).map_err(&io_error)?;
        if names.is_empty() {
            return Ok(Packed {
                complete: false,
                files: Vec::new(),
                unsure: true,
                dirs: Vec::new(),
            });
        }
        run_on(&tool, &self.addon.add, &copy.copy, tree.path(), &names, ctx).map_err(error)?;
        drop(tree);
        ctx.check()?;
        if !copy.copy.is_file() {
            return Err(error(self.wrong("the archiver left no archive".into())));
        }
        let new = self.list(&tool, &copy.copy, ctx).map_err(error)?;
        for path in old.names.keys() {
            if !plan.replaced.contains(path) && new.index.get(path).is_none() {
                return Err(error(
                    self.wrong(format!("{path} went missing from the archive")),
                ));
            }
        }
        let mut packed = Packed {
            complete: plan.complete,
            files: Vec::new(),
            unsure: false,
            dirs: plan.dirs.clone(),
        };
        let mut missing_dirs = HashSet::new();
        for item in &plan.add {
            // Some archivers list no sizes; of a link it is another one's.
            let is_file = matches!(item.source, Source::File(_));
            let stored = new.index.get(&item.path).is_some_and(|i| {
                (i.entry.kind == EntryKind::Dir) == item.is_dir()
                    && (!is_file || i.entry.size == 0 || i.entry.size == item.entry.size)
            });
            match (stored, item.is_dir()) {
                (true, false) if item.is_unchanged() => packed.files.push(item.local.clone()),
                (true, false) => packed.unsure = true,
                (true, true) => {}
                (false, is_dir) => {
                    tracing::warn!(
                        addon = self.addon.name,
                        path = item.path,
                        "not stored by the archiver"
                    );
                    packed.complete = false;
                    if is_dir {
                        missing_dirs.insert(item.local.clone());
                    } else {
                        packed.unsure = true;
                    }
                }
            }
        }
        packed.dirs.retain(|dir| !missing_dirs.contains(dir));
        ctx.check()?;
        copy.commit().map_err(&io_error)?;
        progress.done_files = progress.total_files;
        progress.done_bytes = progress.total_bytes;
        ctx.progress_now(&progress);
        Ok(packed)
    }

    fn delete_inner(
        &self,
        ctx: &mut OpContext,
        archive: &Path,
        removal: Removal<'_>,
    ) -> Result<bool, OpError> {
        let error = |err: MultiArcError| err.into_op_error(archive);
        let io_error = op_io(archive);
        let tool = self.tool(archive, ctx).map_err(error)?;
        tool.require(&self.addon.delete, "delete from archives")
            .map_err(error)?;
        let copy = Copy::new(archive).map_err(&io_error)?;
        if copy.stamp.is_none() {
            return Err(io_error(io::ErrorKind::NotFound.into()));
        }
        let old = self.list(&tool, &copy.target, ctx).map_err(error)?;
        let (gone, complete) = removal.resolve(&old.index);
        let names = old.list_names(&gone);
        if names.is_empty() {
            return Ok(complete);
        }
        let mut progress = Progress {
            total_files: names.len() as u64,
            current_from: archive.to_owned(),
            ..Progress::default()
        };
        ctx.progress_now(&progress);
        run_on(
            &tool,
            &self.addon.delete,
            &copy.copy,
            copy.work.path(),
            &names,
            ctx,
        )
        .map_err(error)?;
        ctx.check()?;
        let listed_gone: HashSet<&String> =
            old.names.keys().filter(|p| gone.contains(*p)).collect();
        if !copy.copy.exists() {
            if listed_gone.len() < old.names.len() {
                return Err(error(
                    self.wrong("the archiver removed the whole archive".into()),
                ));
            }
            ensure_unchanged(&copy.target, &copy.stamp).map_err(&io_error)?;
            fs::remove_file(&copy.target).map_err(&io_error)?;
            return Ok(complete);
        }
        let new = self.list(&tool, &copy.copy, ctx).map_err(error)?;
        for path in old.names.keys() {
            let there = new.names.contains_key(path);
            if listed_gone.contains(path) && there {
                return Err(error(self.wrong(format!("{path} was not deleted"))));
            }
            if !listed_gone.contains(path) && !there && !gone.contains(path) {
                return Err(error(self.wrong(format!("{path} was deleted too"))));
            }
        }
        ctx.check()?;
        copy.commit().map_err(&io_error)?;
        progress.done_files = progress.total_files;
        ctx.progress_now(&progress);
        Ok(complete)
    }
}

impl ArchiveBackend for MultiArcBackend {
    fn check(&self, ctx: &mut OpContext, archive: &Path, change: Change) -> Result<(), OpError> {
        ctx.check()?;
        let error = |err: MultiArcError| err.into_op_error(archive);
        let tool = self.tool(archive, ctx).map_err(error)?;
        match change {
            Change::Pack => tool.require(&self.addon.add, "pack"),
            Change::Delete => tool.require(&self.addon.delete, "delete from archives"),
        }
        .map_err(error)?;
        let target = resolve_link(archive).map_err(op_io(archive))?;
        match fs::metadata(&target) {
            Ok(metadata) if !metadata.is_file() => {
                Err(op_io(archive)(io::Error::other("not a file")))
            }
            Err(err) if change == Change::Delete || err.kind() != io::ErrorKind::NotFound => {
                Err(op_io(archive)(err))
            }
            _ => Ok(()),
        }
    }

    fn extract(&self, ctx: &mut OpContext, what: Extraction<'_>) -> Result<Extracted, OpError> {
        let mut operation = MultiArcExtractOperation::new(
            self.addon.clone(),
            what.archive.to_owned(),
            what.base,
            what.items.to_vec(),
            what.dest.to_owned(),
            what.options.clone(),
        )
        .with_password(self.password.clone())
        .with_password_prompt(self.prompt.clone());
        let complete = operation.run(ctx)?.complete;
        Ok(Extracted {
            complete,
            selected: operation.selected_files().clone(),
            written: operation.extracted().clone(),
        })
    }

    fn pack(&self, ctx: &mut OpContext, packing: Packing<'_>) -> Result<Packed, OpError> {
        self.pack_inner(ctx, packing)
    }

    fn delete(
        &self,
        ctx: &mut OpContext,
        archive: &Path,
        removal: Removal<'_>,
    ) -> Result<bool, OpError> {
        self.delete_inner(ctx, archive, removal)
    }
}

/// Tests archives with an addon's `Test` command, one after the other; the
/// first that fails ends the operation with an error naming it.
pub struct MultiArcTestOperation {
    addon: MultiArcAddon,
    archives: Vec<PathBuf>,
    password: Option<String>,
    prompt: Option<Arc<dyn PasswordPrompt>>,
}

impl MultiArcTestOperation {
    /// Tests `archives` (local paths), all with `addon`.
    pub fn new(addon: MultiArcAddon, archives: Vec<PathBuf>) -> Self {
        Self {
            addon,
            archives,
            password: None,
            prompt: None,
        }
    }

    /// The password for `%W`. Default: none.
    pub fn with_password(mut self, password: Option<String>) -> Self {
        self.password = password;
        self
    }

    /// Asks `prompt` when the archiver wants a password.
    pub fn with_password_prompt(mut self, prompt: Option<Arc<dyn PasswordPrompt>>) -> Self {
        self.prompt = prompt;
        self
    }
}

impl Operation for MultiArcTestOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.set_area(Area::Archives);
        ctx.check()?;
        let mut progress = Progress {
            total_files: self.archives.len() as u64,
            ..Progress::default()
        };
        let template = &self.addon.test;
        for archive in &self.archives {
            let error = |err: MultiArcError| err.into_op_error(archive);
            // One per archive: each has its own password.
            let tool = Tool::new(&self.addon, self.password.as_deref())
                .map_err(error)?
                .with_asker(asker(&self.prompt, ctx.control(), archive));
            tool.require(template, "test archives").map_err(error)?;
            progress.current_from = archive.clone();
            ctx.progress_now(&progress);
            let control = ctx.control().clone();
            let cancelled = || control.is_cancelled();
            // Upstream gives every entry, also for `%F`.
            let names = if wants_list(template) {
                let listed = tool.list(archive, &cancelled).map_err(error)?;
                let all: HashSet<String> = listed.names.keys().cloned().collect();
                listed.list_names(&all)
            } else {
                Vec::new()
            };
            let cwd = archive_dir(archive);
            run_on(&tool, template, archive, &cwd, &names, ctx).map_err(error)?;
            ctx.check()?;
            ctx.done(Action::Test, archive, None);
            progress.done_files += 1;
            ctx.progress_now(&progress);
        }
        Ok(OpOutcome { complete: true })
    }
}
