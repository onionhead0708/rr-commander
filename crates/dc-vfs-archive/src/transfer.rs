// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Moving into and out of archives, and copying or moving between two
//! archives, built from what an [`crate::ArchiveBackend`] does: extract, pack, delete.
//! Each archive may have one for reading and another for writing.
//!
//! Upstream answers a move between two file sources with "not implemented"
//! (`TDefaultFileSourceProcessor.consultMoveOperation`,
//! `doublecmd/src/filesources/ufilesourcemanager.pas`) and copies between
//! archives through a temporary directory (`operationTemp`: copy out, then
//! copy in). Here a move is a copy followed by deleting exactly what was
//! copied: an entry skipped, refused or failed on the way stays where it
//! was, and so does every directory that still holds one. Nothing is
//! deleted when the copy fails or is cancelled.

use dc_core::journal::{Action, Area};
use std::{
    collections::HashSet,
    fs, io,
    path::{Component, Path, PathBuf},
};

use dc_core::{
    ask::{Choice, Question},
    operation::{OpContext, OpError, OpOutcome, Operation},
};

use crate::{
    ArchiveAccess, ExtractOptions, Format, PackOptions, Rename,
    backend::{Change, Extracted, Extraction, Packed, Packing, Removal},
    index::{join, name, normalize, parent, relative},
    pack::same_file,
    replace::{Stamp, ensure_unchanged},
};

/// A temporary directory that only this user can look into. `tempfile` gives
/// it the permissions of any directory otherwise.
pub fn temp_dir() -> std::io::Result<tempfile::TempDir> {
    let mut dir = tempfile::Builder::new();
    dir.prefix("dblcmdr-");
    #[cfg(unix)]
    dir.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    dir.tempdir()
}

/// The archive paths to delete after a move: the `done` files, and the
/// directories among `items` (and below) that hold no file left behind.
/// `items` are the selected paths, `files` every non-directory entry below
/// them.
fn removable(
    items: &[String],
    files: &HashSet<String>,
    done: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    // Every directory that still holds a file that stays.
    let mut kept_dirs: HashSet<&str> = HashSet::new();
    let mut out = Vec::new();
    for file in files {
        if done(file) {
            out.push(file.clone());
            continue;
        }
        let mut path = file.as_str();
        while let Some(slash) = path.rfind('/') {
            path = &path[..slash];
            if !kept_dirs.insert(path) {
                break;
            }
        }
    }
    let selected: HashSet<&str> = items.iter().map(String::as_str).collect();
    for item in items {
        if !files.contains(item) && !kept_dirs.contains(item.as_str()) {
            out.push(item.clone());
        }
    }
    // Inside a selected directory that stays, the directories emptied by
    // the move go too. Never climb above the selection: a selected file's
    // parents are the panel's directory.
    for file in files.iter().filter(|f| done(f)) {
        let mut candidates = Vec::new();
        let mut path = file.as_str();
        while let Some(slash) = path.rfind('/') {
            path = &path[..slash];
            if selected.contains(path) {
                out.extend(candidates.drain(..).map(str::to_owned));
                break;
            }
            if kept_dirs.contains(path) {
                candidates.clear();
            } else {
                candidates.push(path);
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Errors about the archive file itself.
fn at(archive: &Path) -> impl Fn(io::Error) -> OpError + '_ {
    |source| OpError::Io {
        path: archive.to_owned(),
        source,
    }
}

/// Deletes the entries `done` of `items` from `from`, which must still be as
/// it was at `before`. Whether they are gone.
fn delete_extracted(
    ctx: &mut OpContext,
    from: &ArchiveAccess,
    before: &Option<Stamp>,
    items: &[String],
    extracted: &Extracted,
    done: &dyn Fn(&str) -> bool,
) -> Result<bool, OpError> {
    let gone = removable(items, &extracted.selected, done);
    if gone.is_empty() {
        return Ok(true);
    }
    ctx.check()?;
    ensure_unchanged(&from.archive, before).map_err(at(&from.archive))?;
    from.writer
        .delete(ctx, &from.archive, Removal::Copied(&gone))
}

/// Moves entries out of an archive into a local directory: extracts them,
/// then deletes from the archive what was extracted.
pub struct MoveOutOperation {
    from: ArchiveAccess,
    base: String,
    items: Vec<String>,
    dest: PathBuf,
    options: ExtractOptions,
}

impl MoveOutOperation {
    /// As [`crate::ExtractOperation::new`]; `items` must not be empty.
    pub fn new(
        archive: PathBuf,
        format: Format,
        base: &str,
        items: Vec<String>,
        dest: PathBuf,
        options: ExtractOptions,
    ) -> Self {
        Self::with_access((archive, format), base, items, dest, options)
    }

    /// [`Self::new`] with any backends, such as plugins.
    pub fn with_access(
        from: impl Into<ArchiveAccess>,
        base: &str,
        items: Vec<String>,
        dest: PathBuf,
        options: ExtractOptions,
    ) -> Self {
        Self {
            from: from.into(),
            base: base.to_owned(),
            items,
            dest,
            options,
        }
    }
}

impl Operation for MoveOutOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.set_area(Area::Archives);
        let archive = &self.from.archive;
        self.from.writer.check(ctx, archive, Change::Delete)?;
        if self.items.is_empty() {
            return Err(OpError::Invalid("nothing to move".into()));
        }
        let before = Stamp::of(archive).map_err(at(archive))?;
        let extracted = self.from.reader.extract(
            ctx,
            Extraction {
                archive,
                base: &self.base,
                items: &self.items,
                dest: &self.dest,
                options: self.options.clone(),
            },
        )?;
        let done = |f: &str| extracted.written.contains_key(f);
        let deleted = delete_extracted(ctx, &self.from, &before, &self.items, &extracted, &done)?;
        if deleted {
            for item in &self.items {
                ctx.done(Action::Delete, &archive.join(item), None);
            }
        }
        Ok(OpOutcome {
            complete: extracted.complete && deleted && extracted.selected.iter().all(|f| done(f)),
        })
    }
}

/// Asks about a local item that could not be deleted: `Ok(true)` skips all
/// further errors, `Err` aborts.
fn ask_delete(ctx: &mut OpContext, path: &Path, err: &io::Error) -> Result<bool, OpError> {
    let question = Question {
        choices: vec![Choice::Skip, Choice::SkipAll, Choice::Abort],
        default: Choice::Skip,
        on_close: Choice::Abort,
        ..Question::error(path.to_owned(), "delete", err)
    };
    let answer = ctx.ask(question);
    ctx.check()?;
    match answer.choice {
        Choice::Skip => Ok(false),
        Choice::SkipAll => Ok(true),
        _ => Err(OpError::Aborted),
    }
}

/// Deletes what a finished pack put into the archive: the files and links,
/// then the directories that are empty now, deepest first. Returns whether
/// everything went.
fn delete_packed(ctx: &mut OpContext, packed: &Packed) -> Result<bool, OpError> {
    let mut complete = true;
    let mut skip_errors = false;
    for path in &packed.files {
        ctx.check()?;
        if let Err(err) = fs::remove_file(path) {
            ctx.failed("delete", path, &err);
            complete = false;
            if !skip_errors {
                skip_errors = ask_delete(ctx, path, &err)?;
            }
        } else {
            ctx.done(Action::Delete, path, None);
        }
    }
    let mut dirs = packed.dirs.clone();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for dir in dirs {
        ctx.check()?;
        // Not empty: something in it was not packed (skipped, special);
        // it stays, with its directory.
        if let Err(err) = fs::remove_dir(&dir) {
            complete = false;
            tracing::debug!(path = %dir.display(), "directory kept: {err}");
        }
    }
    Ok(complete)
}

/// Moves local files into an archive (upstream `PK_PACK_MOVE_FILES`): packs
/// them, then deletes the local items that went in.
pub struct MoveInOperation {
    to: ArchiveAccess,
    dest: String,
    sources: Vec<PathBuf>,
    options: PackOptions,
}

impl MoveInOperation {
    /// As [`crate::PackOperation::new`].
    pub fn new(
        archive: PathBuf,
        format: Format,
        dest: &str,
        sources: Vec<PathBuf>,
        options: PackOptions,
    ) -> Self {
        Self::with_access((archive, format), dest, sources, options)
    }

    /// [`Self::new`] with any backend, such as a plugin.
    pub fn with_access(
        to: impl Into<ArchiveAccess>,
        dest: &str,
        sources: Vec<PathBuf>,
        options: PackOptions,
    ) -> Self {
        Self {
            to: to.into(),
            dest: normalize(dest).unwrap_or_default(),
            sources,
            options,
        }
    }
}

impl Operation for MoveInOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.set_area(Area::Archives);
        let packed = self.to.writer.pack(
            ctx,
            Packing {
                archive: &self.to.archive,
                dest: &self.dest,
                sources: &self.sources,
                options: self.options.clone(),
            },
        )?;
        packed.log(ctx, &self.to.archive);
        let deleted = delete_packed(ctx, &packed)?;
        Ok(OpOutcome {
            complete: packed.complete && !packed.unsure && deleted,
        })
    }
}

/// Creates a directory in an archive, with the parents it needs: packs empty
/// ones, as upstream (`TWcxArchiveFileSource.CreateDirectory`). Nothing
/// changes if it is there already.
pub struct MakeArchiveDirOperation {
    to: ArchiveAccess,
    dest: String,
    path: PathBuf,
}

impl MakeArchiveDirOperation {
    /// `path` (relative, without `..`) below the directory `dest`.
    pub fn new(to: impl Into<ArchiveAccess>, dest: &str, path: PathBuf) -> Self {
        Self {
            to: to.into(),
            dest: normalize(dest).unwrap_or_default(),
            path,
        }
    }
}

impl Operation for MakeArchiveDirOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.set_area(Area::Archives);
        let normal = |c: &Component<'_>| matches!(c, Component::Normal(_));
        let first = match self.path.components().next() {
            Some(first) if self.path.components().all(|c| normal(&c)) => first,
            _ => return Err(OpError::Invalid("not a directory name".into())),
        };
        let temp = temp_dir().map_err(at(&std::env::temp_dir()))?;
        let staged = temp.path().join(&self.path);
        fs::create_dir_all(&staged).map_err(at(&staged))?;
        let packed = self.to.writer.pack(
            ctx,
            Packing {
                archive: &self.to.archive,
                dest: &self.dest,
                sources: &[temp.path().join(first)],
                options: PackOptions::default(),
            },
        )?;
        let path = join(&self.dest, &self.path.to_string_lossy());
        let path = self.to.archive.join(path);
        if !packed.complete {
            return Err(OpError::Io {
                path,
                source: io::Error::other("the directory could not be created"),
            });
        }
        ctx.done(Action::MakeDir, &path, None);
        Ok(OpOutcome { complete: true })
    }
}

/// Copies or moves entries from one archive into a directory of another
/// (or of the same) archive through a temporary directory, as upstream.
pub struct ArchiveToArchiveOperation {
    from: ArchiveAccess,
    base: String,
    items: Vec<String>,
    to: ArchiveAccess,
    dest: String,
    options: PackOptions,
    delete_source: bool,
}

impl ArchiveToArchiveOperation {
    /// `items` (selected in directory `base` of archive `from`) into
    /// directory `dest` of archive `to`; with `delete_source` a move. Our
    /// own formats can be given as `(archive, format)`.
    pub fn new(
        from: impl Into<ArchiveAccess>,
        base: &str,
        items: Vec<String>,
        to: impl Into<ArchiveAccess>,
        dest: &str,
        options: PackOptions,
        delete_source: bool,
    ) -> Self {
        Self {
            from: from.into(),
            base: base.to_owned(),
            items,
            to: to.into(),
            dest: normalize(dest).unwrap_or_default(),
            options,
            delete_source,
        }
    }

    /// Whether an item would be moved to where it is, or into itself.
    fn moves_into_itself(&self) -> bool {
        self.items
            .iter()
            .filter_map(|item| normalize(item))
            .any(|item| {
                let renamed = |to: &String| to != name(&item);
                (self.dest == parent(&item) && !self.options.rename.as_ref().is_some_and(renamed))
                    || self.dest == item
                    || self.dest.starts_with(&format!("{item}/"))
            })
    }
}

impl Operation for ArchiveToArchiveOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.set_area(Area::Archives);
        let (from, to) = (&self.from, &self.to);
        to.writer.check(ctx, &to.archive, Change::Pack)?;
        if self.delete_source {
            from.writer.check(ctx, &from.archive, Change::Delete)?;
        }
        if self.items.is_empty() {
            return Err(OpError::Invalid("nothing to copy".into()));
        }
        let rename = self.options.rename.as_ref();
        if rename.is_some() && self.items.len() != 1 {
            return Err(OpError::Invalid("a new name needs exactly one item".into()));
        }
        let new_name = |item: &str| rename.map_or(name(item), String::as_str).to_owned();
        let within = same_file(&from.archive, &to.archive);
        if within && self.delete_source && self.moves_into_itself() {
            return Err(OpError::Invalid(
                "cannot move entries of an archive to where they are or into themselves".into(),
            ));
        }
        let temp = temp_dir().map_err(|source| OpError::Io {
            path: std::env::temp_dir(),
            source,
        })?;
        let mut before = Stamp::of(&from.archive).map_err(at(&from.archive))?;
        // What goes through the temporary directory is nobody's business.
        let quiet = ctx.set_quiet(true);
        let extracted = from.reader.extract(
            ctx,
            Extraction {
                archive: &from.archive,
                base: &self.base,
                items: &self.items,
                dest: temp.path(),
                options: ExtractOptions {
                    rename: rename.map(|to| Rename {
                        from: relative(&self.base, &self.items[0]).to_owned(),
                        to: to.clone(),
                    }),
                    ..ExtractOptions::default()
                },
            },
        )?;
        // The top-level items as they landed in the temporary directory.
        let mut sources: Vec<PathBuf> = self
            .items
            .iter()
            .map(|item| temp.path().join(new_name(item)))
            .filter(|path| fs::symlink_metadata(path).is_ok())
            .collect();
        sources.sort();
        sources.dedup();
        if within {
            ensure_unchanged(&from.archive, &before).map_err(at(&from.archive))?;
        }
        let packed = to.writer.pack(
            ctx,
            Packing {
                archive: &to.archive,
                dest: &self.dest,
                sources: &sources,
                options: PackOptions {
                    rename: None,
                    ..self.options.clone()
                },
            },
        )?;
        let mut complete = extracted.complete && packed.complete;
        if self.delete_source {
            let files: HashSet<&Path> = packed.files.iter().map(PathBuf::as_path).collect();
            let copied = |f: &str| {
                let written = extracted.written.get(f);
                written.is_some_and(|p| files.contains(p.as_path()))
            };
            // Entries that were just written are not the ones copied out.
            let mut new: HashSet<String> = HashSet::new();
            if within {
                before = Stamp::of(&from.archive).map_err(at(&from.archive))?;
                new.extend(files.iter().filter_map(|path| {
                    let rel = path.strip_prefix(temp.path()).ok()?;
                    normalize(&join(&self.dest, &rel.to_string_lossy()))
                }));
            }
            let done = |f: &str| copied(f) && !new.contains(f);
            complete &= delete_extracted(ctx, from, &before, &self.items, &extracted, &done)?
                && extracted.selected.iter().all(|f| copied(f));
        }
        ctx.set_quiet(quiet);
        if complete {
            let action = match self.delete_source {
                true => Action::Move,
                false => Action::Copy,
            };
            for item in &self.items {
                let target = to.archive.join(join(&self.dest, &new_name(item)));
                ctx.done(action, &from.archive.join(item), Some(&target));
            }
        }
        Ok(OpOutcome { complete })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(files: &[&str]) -> HashSet<String> {
        files.iter().map(|f| (*f).to_owned()).collect()
    }

    #[cfg(unix)]
    #[test]
    fn temporary_directories_are_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = temp_dir().unwrap();
        let mode = dir.path().metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn whole_selection_done_removes_the_items() {
        let items = vec!["d".to_owned(), "f".to_owned()];
        let files = set(&["d/a", "d/sub/b", "f"]);
        let gone = removable(&items, &files, &|_| true);
        assert_eq!(gone, vec!["d", "d/a", "d/sub", "d/sub/b", "f"]);
    }

    #[test]
    fn a_file_left_behind_keeps_its_directories() {
        let items = vec!["d".to_owned(), "e".to_owned()];
        let files = set(&["d/a", "d/sub/b", "e/c"]);
        let gone = removable(&items, &files, &|f| f != "d/sub/b");
        assert_eq!(gone, vec!["d/a", "e", "e/c"]);
    }

    #[test]
    fn emptied_inner_directories_go_but_never_the_panel_directory() {
        let items = vec!["base/d".to_owned(), "base/f".to_owned()];
        let files = set(&["base/d/x/a", "base/d/y/b", "base/f"]);
        let gone = removable(&items, &files, &|f| f != "base/d/y/b");
        assert_eq!(gone, vec!["base/d/x", "base/d/x/a", "base/f"]);
    }

    #[test]
    fn an_empty_selected_directory_goes() {
        let items = vec!["empty".to_owned()];
        let gone = removable(&items, &HashSet::new(), &|_| false);
        assert_eq!(gone, vec!["empty"]);
    }
}
