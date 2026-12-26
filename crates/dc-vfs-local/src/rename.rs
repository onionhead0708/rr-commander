// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Renaming many files at once (upstream `TfrmMultiRename.cm_Rename` with
//! `TFileSystemSetFilePropertyOperation.RenameFile`).
//!
//! As upstream: a new name that is another item's current name goes
//! through a temporary name first, so names can be swapped or shifted
//! (`a → b`, `b → c`); a target that exists otherwise gets the usual
//! "file exists" question. A temporary name whose final rename is skipped
//! goes back to its old name.
//!
//! With a [`RenameLog`] each item gets a line in a text file, as
//! upstream's `SetFilePropertyResult`: `OK      old -> new`, `FAILED  …`
//! or `SKIPPED …`; appending starts with a `;date - Multi-Rename Tool`
//! line.

use dc_core::journal::Action;
use std::{
    collections::HashSet,
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use dc_core::{
    entry::FileEntry,
    operation::{OpContext, OpError, OpOutcome, Operation, Progress},
    options::{DuplicateRename, FileExists},
};

use crate::{
    conflict::{FileConflicts, LocalTree, Resolution, TargetTree, ask_error},
    stat_entry,
};

/// Where and how to log a batch rename (upstream's "Log result" fields).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameLog {
    /// The log file; missing folders are made.
    pub path: PathBuf,
    /// Add to the end instead of replacing the file.
    pub append: bool,
    /// Old names with their full path (upstream
    /// `gMulRenFilenameWithFullPathInLog`).
    pub full_path: bool,
}

/// How one item ended (upstream `TSetFilePropertyResult`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LogResult {
    Ok,
    Failed,
    Skipped,
}

/// Renames files in place: each `(path, new name)` within its directory.
#[derive(Clone, Debug)]
pub struct BatchRenameOperation {
    items: Vec<(PathBuf, String)>,
    conflicts: FileConflicts,
    log: Option<RenameLog>,
    /// (result, old path, new name) per item, for the log.
    logged: Vec<(LogResult, PathBuf, String)>,
    /// Comments follow the renamed files (`gProcessComments`).
    process_comments: bool,
    /// (old path, new path) of the items renamed.
    renamed: Vec<(PathBuf, PathBuf)>,
}

impl BatchRenameOperation {
    /// `items` are full paths and their new names; unchanged ones are left
    /// alone.
    pub fn new(
        items: Vec<(PathBuf, String)>,
        file_exists: FileExists,
        duplicate_rename: DuplicateRename,
    ) -> Self {
        Self {
            items,
            conflicts: FileConflicts {
                file_exists,
                duplicate_rename,
                append: false,
            },
            log: None,
            logged: Vec::new(),
            process_comments: false,
            renamed: Vec::new(),
        }
    }

    /// Lets comments in `descript.ion` follow the renamed files (upstream
    /// `gProcessComments`, `TDescription.Rename`).
    pub fn with_comments(mut self, process_comments: bool) -> Self {
        self.process_comments = process_comments;
        self
    }

    /// Writes a log of the results to `log`.
    pub fn with_log(mut self, log: Option<RenameLog>) -> Self {
        self.log = log;
        self
    }

    fn note(&mut self, result: LogResult, old: &Path, target: &Path) {
        if self.log.is_some() {
            let name = target
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.logged.push((result, old.to_owned(), name));
        }
    }

    /// The log's text (upstream `FLog`).
    fn log_text(&self, log: &RenameLog) -> String {
        let mut text = String::new();
        if log.append {
            let now = jiff::Zoned::now().strftime("%Y-%m-%d %H:%M:%S");
            text.push_str(&format!(";{now} - Multi-Rename Tool\n"));
        }
        for (result, old, new) in &self.logged {
            let tag = match result {
                LogResult::Ok => "OK      ",
                LogResult::Failed => "FAILED  ",
                LogResult::Skipped => "SKIPPED ",
            };
            let old = if log.full_path {
                old.to_string_lossy()
            } else {
                old.file_name().unwrap_or_default().to_string_lossy()
            };
            text.push_str(&format!("{tag}{old} -> {new}\n"));
        }
        text
    }

    /// Writes the log, asking on errors (upstream shows the error).
    fn write_log(&self, ctx: &mut OpContext) -> Result<(), OpError> {
        let Some(log) = &self.log else {
            return Ok(());
        };
        let text = self.log_text(log);
        let mut skip = false;
        loop {
            let written = (|| {
                if let Some(dir) = log.path.parent()
                    && !dir.as_os_str().is_empty()
                {
                    fs::create_dir_all(dir)?;
                }
                let mut file = fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .append(log.append)
                    .truncate(!log.append)
                    .open(&log.path)?;
                file.write_all(text.as_bytes())
            })();
            match written {
                Ok(()) => return Ok(()),
                Err(err) => {
                    if !ask_error(ctx, &mut skip, &log.path, "write the rename log", &err)? {
                        return Ok(());
                    }
                }
            }
        }
    }
}

/// Where files are renamed: the local disk or a server.
pub trait RenameTree: TargetTree {
    /// What is at `path`, if anything.
    fn look(&mut self, path: &Path) -> io::Result<Option<FileEntry>>;

    /// Whether `a` and `b`, which exist, are one file (a case-only rename on
    /// a case-insensitive file system).
    fn same_file(&self, a: &Path, b: &Path) -> bool;

    /// Makes `path` free for a rename that shall replace it.
    fn clear(&mut self, path: &Path) -> io::Result<()>;
}

impl RenameTree for LocalTree {
    fn look(&mut self, path: &Path) -> io::Result<Option<FileEntry>> {
        match stat_entry(path) {
            Ok(entry) => Ok(Some(entry)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn same_file(&self, a: &Path, b: &Path) -> bool {
        same_file(a, b)
    }

    fn clear(&mut self, _: &Path) -> io::Result<()> {
        // The rename replaces it in one step.
        Ok(())
    }
}

/// A free temporary name in `dir` for item `index` (upstream
/// `GetTempName(Path, IntToStr(I))`).
fn temp_name(tree: &dyn RenameTree, dir: &Path, index: usize) -> PathBuf {
    let pid = std::process::id();
    (0..)
        .map(|n| dir.join(format!(".dcrename-{pid}-{index}-{n}")))
        .find(|path| !tree.exists(path))
        .expect("an unused temporary name")
}

impl BatchRenameOperation {
    /// Renames `from` to `target`, asking when `target` exists. Returns
    /// the name it got, or how it failed.
    fn rename_one(
        &mut self,
        tree: &mut dyn RenameTree,
        ctx: &mut OpContext,
        from: &Path,
        mut target: PathBuf,
        skip_errors: &mut bool,
    ) -> Result<Result<PathBuf, LogResult>, OpError> {
        loop {
            ctx.check()?;
            let shown = tree.show(from);
            let existing = match tree.look(&target) {
                Ok(existing) => existing.filter(|_| !tree.same_file(from, &target)),
                Err(err) => {
                    if ask_error(ctx, skip_errors, &tree.show(&target), "read", &err)? {
                        continue;
                    }
                    return Ok(Err(LogResult::Failed));
                }
            };
            let mut replace = false;
            if let Some(existing) = existing {
                let entry = tree
                    .look(from)
                    .and_then(|entry| entry.ok_or_else(|| io::ErrorKind::NotFound.into()));
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(err) => {
                        if ask_error(ctx, skip_errors, &shown, "rename", &err)? {
                            continue;
                        }
                        return Ok(Err(LogResult::Failed));
                    }
                };
                let facts = (existing.size, existing.modified);
                match self.conflicts.resolve_in(
                    &mut *tree,
                    ctx,
                    &shown,
                    &entry,
                    &mut target,
                    facts,
                )? {
                    Resolution::Skip | Resolution::Add { .. } => {
                        return Ok(Err(LogResult::Skipped));
                    }
                    Resolution::Renamed => continue,
                    Resolution::Overwrite => replace = true,
                }
            }
            let cleared = if replace { tree.clear(&target) } else { Ok(()) };
            match cleared.and_then(|()| tree.rename(from, &target)) {
                Ok(()) => return Ok(Ok(target)),
                Err(err) => {
                    if !ask_error(ctx, skip_errors, &shown, "rename", &err)? {
                        return Ok(Err(LogResult::Failed));
                    }
                }
            }
        }
    }
}

/// Whether `a` and `b` are the same file (a case-only rename on a
/// case-insensitive file system).
fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(windows)]
    {
        crate::windows::same_file(a, b)
    }
}

impl Operation for BatchRenameOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        self.run_in(&mut LocalTree, ctx)
    }
}

impl BatchRenameOperation {
    /// Renames in `tree`. The log is always a local file.
    pub fn run_in(
        &mut self,
        tree: &mut dyn RenameTree,
        ctx: &mut OpContext,
    ) -> Result<OpOutcome, OpError> {
        self.logged.clear();
        self.renamed.clear();
        let result = self.rename_all(tree, ctx);
        if self.process_comments {
            let mut comments = crate::descript::Comments::new();
            comments.moved_all(&self.renamed);
            comments.save();
        }
        // Upstream writes the log in a `finally`: also after an abort.
        self.write_log(ctx)?;
        result
    }
}

impl BatchRenameOperation {
    fn rename_all(
        &mut self,
        tree: &mut dyn RenameTree,
        ctx: &mut OpContext,
    ) -> Result<OpOutcome, OpError> {
        let items: Vec<(PathBuf, PathBuf)> = self
            .items
            .iter()
            .map(|(path, name)| (path.clone(), path.with_file_name(name)))
            .filter(|(path, target)| path != target)
            .collect();
        let olds: HashSet<&PathBuf> = items.iter().map(|(path, _)| path).collect();
        let mut progress = Progress {
            total_files: items.len() as u64,
            ..Progress::default()
        };
        let mut skip_errors = false;
        let mut complete = true;
        // (temporary path, old path, target)
        let mut pending = Vec::new();
        for (index, (path, target)) in items.iter().enumerate() {
            progress.current_from = tree.show(path);
            progress.current_to = tree.show(target);
            ctx.progress(&progress);
            if olds.contains(target) {
                let dir = path.parent().unwrap_or(Path::new("."));
                let temp = temp_name(tree, dir, index);
                match self.rename_one(tree, ctx, path, temp.clone(), &mut skip_errors)? {
                    Ok(_) => pending.push((temp, path.clone(), target.clone())),
                    Err(result) => {
                        self.note(result, path, target);
                        complete = false;
                        progress.done_files += 1;
                    }
                }
                continue;
            }
            match self.rename_one(tree, ctx, path, target.clone(), &mut skip_errors)? {
                Ok(done) => {
                    self.note(LogResult::Ok, path, &done);
                    ctx.done(Action::Move, &tree.show(path), Some(&tree.show(&done)));
                    self.renamed.push((path.clone(), done));
                }
                Err(result) => {
                    self.note(result, path, target);
                    complete = false;
                }
            }
            progress.done_files += 1;
        }
        for (temp, old, target) in pending {
            progress.current_from = tree.show(&old);
            progress.current_to = tree.show(&target);
            ctx.progress(&progress);
            match self.rename_one(tree, ctx, &temp, target.clone(), &mut skip_errors)? {
                Ok(done) => {
                    self.note(LogResult::Ok, &old, &done);
                    ctx.done(Action::Move, &tree.show(&old), Some(&tree.show(&done)));
                    self.renamed.push((old.clone(), done));
                }
                Err(result) => {
                    self.note(result, &old, &target);
                    complete = false;
                    // Back to the old name if it is free, else leave the
                    // temporary one (nothing is lost).
                    if !tree.exists(&old) {
                        let _ = tree.rename(&temp, &old);
                    }
                }
            }
            progress.done_files += 1;
        }
        ctx.progress_now(&progress);
        Ok(OpOutcome { complete })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use dc_core::{
        ask::{Answer, Choice, Question, QuestionKind},
        control::Control,
    };

    use super::*;

    fn run(items: Vec<(PathBuf, &str)>, answers: &[Choice]) -> (OpOutcome, usize) {
        run_logged(items, answers, None)
    }

    fn run_logged(
        items: Vec<(PathBuf, &str)>,
        answers: &[Choice],
        log: Option<RenameLog>,
    ) -> (OpOutcome, usize) {
        let asked = Arc::new(Mutex::new(0));
        let answers = Arc::new(Mutex::new(answers.to_vec()));
        let counter = asked.clone();
        let asker = Box::new(move |q: &Question| {
            assert!(
                matches!(q.kind, QuestionKind::FileExists { .. }),
                "{:?}",
                q.kind
            );
            *counter.lock().unwrap() += 1;
            Answer::from(answers.lock().unwrap().remove(0))
        });
        let mut ctx = OpContext::new(Control::new(), asker, None);
        let items = items.into_iter().map(|(p, n)| (p, n.to_owned())).collect();
        let mut op = BatchRenameOperation::new(items, FileExists::Ask, DuplicateRename::default())
            .with_log(log);
        let outcome = op.run(&mut ctx).unwrap();
        let asked = *asked.lock().unwrap();
        (outcome, asked)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn swaps_and_shifts_go_through_temporary_names() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        for (name, text) in [("a", "A"), ("b", "B"), ("c", "C")] {
            fs::write(d.join(name), text).unwrap();
        }
        // a → b, b → c, c → a
        let (outcome, asked) = run(
            vec![(d.join("a"), "b"), (d.join("b"), "c"), (d.join("c"), "a")],
            &[],
        );
        assert!(outcome.complete);
        assert_eq!(asked, 0);
        assert_eq!(names(d), ["a", "b", "c"]);
        assert_eq!(fs::read_to_string(d.join("b")).unwrap(), "A");
        assert_eq!(fs::read_to_string(d.join("c")).unwrap(), "B");
        assert_eq!(fs::read_to_string(d.join("a")).unwrap(), "C");
    }

    #[test]
    fn existing_targets_ask_and_skipped_temporaries_go_back() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        for name in ["one", "two", "other"] {
            fs::write(d.join(name), name).unwrap();
        }
        // one → other (exists, not in the list): skip; two stays.
        let (outcome, asked) = run(
            vec![(d.join("one"), "other"), (d.join("two"), "two")],
            &[Choice::Skip],
        );
        assert!(!outcome.complete);
        assert_eq!(asked, 1);
        assert_eq!(names(d), ["one", "other", "two"]);
        // one → other with Overwrite.
        let (outcome, _) = run(vec![(d.join("one"), "other")], &[Choice::Overwrite]);
        assert!(outcome.complete);
        assert_eq!(names(d), ["other", "two"]);
        assert_eq!(fs::read_to_string(d.join("other")).unwrap(), "one");
    }

    #[test]
    fn case_only_rename_and_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        fs::write(d.join("photo.JPG"), "x").unwrap();
        fs::create_dir(d.join("folder")).unwrap();
        fs::write(d.join("folder/inside"), "y").unwrap();
        let (outcome, asked) = run(
            vec![
                (d.join("photo.JPG"), "photo.jpg"),
                (d.join("folder"), "Folder"),
            ],
            &[],
        );
        assert!(outcome.complete && asked == 0);
        assert_eq!(names(d), ["Folder", "photo.jpg"]);
        assert!(d.join("Folder/inside").exists());
    }

    #[test]
    fn log_lists_every_result_and_appends() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        for name in ["a", "b", "taken", "x"] {
            fs::write(d.join(name), name).unwrap();
        }
        let path = d.join("logs/rename.log");
        let log = |append, full_path| {
            Some(RenameLog {
                path: path.clone(),
                append,
                full_path,
            })
        };
        // a ↔ b through temporaries, x → taken skipped.
        let (_, asked) = run_logged(
            vec![
                (d.join("a"), "b"),
                (d.join("b"), "a"),
                (d.join("x"), "taken"),
            ],
            &[Choice::Skip],
            log(false, false),
        );
        assert_eq!(asked, 1);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "SKIPPED x -> taken\nOK      a -> b\nOK      b -> a\n"
        );
        run_logged(vec![(d.join("x"), "y")], &[], log(true, true));
        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 5, "{text}");
        assert!(lines[3].starts_with(';') && lines[3].ends_with(" - Multi-Rename Tool"));
        assert_eq!(lines[4], format!("OK      {} -> y", d.join("x").display()));
        // Not appending replaces the file.
        run_logged(vec![(d.join("y"), "z")], &[], log(false, false));
        assert_eq!(fs::read_to_string(&path).unwrap(), "OK      y -> z\n");
    }
}
