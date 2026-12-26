// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Delete on the local file system (upstream `TFileSystemDeleteOperation`,
//! `doublecmd/src/filesources/filesystem/ufilesystemdeleteoperation.pas`).
//!
//! Like upstream: the full list is read first (links are not followed), then
//! deleted in reverse, so contents go before their directory. Deleting to the
//! trash belongs to `dc-vfs-trash`.
//!
//! With [`DeleteOptions::wipe_passes`] it wipes instead (upstream
//! `TFileSystemWipeOperation`, `ufilesystemwipeoperation.pas`): each file
//! gets a random name, is overwritten with zeros, ones and random bytes
//! per pass (flushed after each), truncated and deleted; directories and
//! links are renamed, then removed. Hard links to a wiped file see the
//! overwrite; copies elsewhere, journals and SSD remapping are beyond any
//! wipe.

use dc_core::journal::Action;
use std::{
    fs,
    io::{self, Seek as _, Write as _},
    path::{Path, PathBuf},
};

use dc_core::{
    ask::{Choice, Question},
    entry::{EntryKind, FILE_ATTRIBUTE_READONLY, FileEntry},
    operation::{OpContext, OpError, OpOutcome, Operation, Progress},
};

use crate::stat_entry;

/// Options of a delete (upstream defaults, `uglobs.pas:2099` and `:2118`).
#[derive(Clone, Copy, Debug)]
pub struct DeleteOptions {
    /// Ask before deleting read-only or hidden items
    /// (`focDeleteReadOnly`, `focDeleteHiddenSystem`; default on).
    pub confirm_read_only_hidden: bool,
    /// Skip failed items without asking (`gSkipFileOpError`; default off).
    pub skip_errors: bool,
    /// Wipe instead of delete, with this many passes (`gWipePassNumber`,
    /// default 1 for wiping); 0 deletes normally.
    pub wipe_passes: u32,
    /// Remove the comments of deleted items from `descript.ion`
    /// (`gProcessComments`).
    pub process_comments: bool,
}

impl Default for DeleteOptions {
    fn default() -> Self {
        Self {
            confirm_read_only_hidden: true,
            skip_errors: false,
            wipe_passes: 0,
            process_comments: false,
        }
    }
}

/// Deletes files and directory trees.
#[derive(Clone, Debug)]
pub struct DeleteOperation {
    paths: Vec<PathBuf>,
    options: DeleteOptions,
}

impl DeleteOperation {
    /// Deletes `paths` (absolute) and everything below them.
    pub fn new(paths: Vec<PathBuf>, options: DeleteOptions) -> Self {
        Self { paths, options }
    }
}

struct Item {
    path: PathBuf,
    entry: FileEntry,
}

/// `isFileDirReadOnly` (Unix: owner may read but not write) or
/// `isFileDirHiddenOrSystem` (Unix: a dot name): such entries are confirmed
/// before deleting or trashing them.
pub fn is_read_only_or_hidden(entry: &FileEntry) -> bool {
    let hidden = entry.is_hidden() && entry.name != "." && entry.name != "..";
    let read_only = match entry.mode {
        Some(mode) if !entry.is_symlink() => mode & 0o400 != 0 && mode & 0o200 == 0,
        _ => entry
            .attributes
            .is_some_and(|attributes| attributes & FILE_ATTRIBUTE_READONLY != 0),
    };
    hidden || read_only
}

/// `FillAndCount`: the item, then (for real directories) everything below,
/// in preorder. Errors reading a directory leave its contents out; deleting
/// the directory then reports the error.
fn fill(path: &Path, items: &mut Vec<Item>, ctx: &OpContext) -> Result<(), OpError> {
    ctx.check()?;
    let entry = match stat_entry(path) {
        Ok(entry) => entry,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(OpError::Io {
                path: path.to_owned(),
                source,
            });
        }
    };
    let is_dir = entry.kind == EntryKind::Dir;
    items.push(Item {
        path: path.to_owned(),
        entry,
    });
    if is_dir {
        match fs::read_dir(path) {
            Ok(read_dir) => {
                let mut names: Vec<_> = read_dir
                    .filter_map(|item| item.ok().map(|item| item.file_name()))
                    .collect();
                names.sort();
                for name in names {
                    fill(&path.join(name), items, ctx)?;
                }
            }
            Err(err) => tracing::debug!(path = %path.display(), "cannot list: {err}"),
        }
    }
    Ok(())
}

impl Operation for DeleteOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        let mut items = Vec::new();
        for path in &self.paths {
            fill(path, &mut items, ctx)?;
        }
        let mut progress = Progress {
            // Upstream counts directories as files here (`CountDirs`).
            total_files: items.len() as u64,
            total_bytes: items
                .iter()
                .filter(|item| item.entry.kind == EntryKind::File)
                .map(|item| item.entry.size)
                .sum(),
            ..Progress::default()
        };
        let mut confirm = if self.options.confirm_read_only_hidden {
            None
        } else {
            Some(true)
        };
        let mut skip_errors = self.options.skip_errors;
        let mut complete = true;
        let mut comments = self
            .options
            .process_comments
            .then(crate::descript::Comments::new);

        for item in items.iter().rev() {
            progress.current_from = item.path.clone();
            ctx.progress(&progress);
            let deleted = delete_item(
                ctx,
                item,
                self.options.wipe_passes,
                &mut confirm,
                &mut skip_errors,
            );
            let deleted = match deleted {
                Ok(deleted) => deleted,
                Err(err) => {
                    if let Some(comments) = comments {
                        comments.save();
                    }
                    return Err(err);
                }
            };
            complete &= deleted;
            if deleted {
                let action = match item.entry.kind {
                    EntryKind::Dir => Action::RemoveDir,
                    _ if self.options.wipe_passes > 0 => Action::Wipe,
                    _ => Action::Delete,
                };
                ctx.done(action, &item.path, None);
            }
            // Nested comments go with their folders.
            if deleted
                && let Some(comments) = &mut comments
                && self.paths.contains(&item.path)
            {
                match item.path.parent() {
                    Some(dir) if item.entry.name == crate::descript::DESCRIPT_ION => {
                        comments.forget(dir)
                    }
                    _ => comments.remove(&item.path),
                }
            }
            progress.done_files += 1;
            if item.entry.kind == EntryKind::File {
                progress.done_bytes += item.entry.size;
            }
            ctx.progress(&progress);
            if let Err(err) = ctx.check() {
                if let Some(comments) = comments {
                    comments.save();
                }
                return Err(err);
            }
        }
        if let Some(comments) = comments {
            comments.save();
        }
        ctx.progress_now(&progress);
        Ok(OpOutcome { complete })
    }
}

/// `ProcessFile`. `confirm`: `None` ask, `Some(true)` delete all,
/// `Some(false)` skip all read-only/hidden items.
fn delete_item(
    ctx: &mut OpContext,
    item: &Item,
    wipe_passes: u32,
    confirm: &mut Option<bool>,
    skip_errors: &mut bool,
) -> Result<bool, OpError> {
    if is_read_only_or_hidden(&item.entry) {
        let delete = match *confirm {
            Some(all) => all,
            None => {
                let answer = ctx.ask(Question::delete_read_only_or_hidden(item.path.clone()));
                ctx.check()?;
                match answer.choice {
                    Choice::Yes => true,
                    Choice::All => {
                        *confirm = Some(true);
                        true
                    }
                    Choice::SkipAll => {
                        *confirm = Some(false);
                        false
                    }
                    Choice::Skip => false,
                    _ => return Err(OpError::Aborted),
                }
            }
        };
        if !delete {
            return Ok(false);
        }
    }
    loop {
        let result = if wipe_passes > 0 {
            wipe(item, wipe_passes, ctx)?
        } else if item.entry.kind == EntryKind::Dir {
            crate::remove_dir(&item.path)
        } else {
            crate::remove_file(&item.path)
        };
        let err = match result {
            Ok(()) => return Ok(true),
            // Already gone (deleted by someone else): the goal is reached.
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(err) => err,
        };
        tracing::debug!(path = %item.path.display(), "delete: {err}");
        ctx.failed("delete", &item.path, &err);
        if *skip_errors {
            return Ok(false);
        }
        let answer = ctx.ask(Question::delete_error(item.path.clone(), &err));
        ctx.check()?;
        match answer.choice {
            Choice::Retry => {}
            Choice::Skip => return Ok(false),
            Choice::SkipAll => {
                *skip_errors = true;
                return Ok(false);
            }
            _ => return Err(OpError::Aborted),
        }
    }
}

/// Wipes one item (upstream `Wipe`); the outer `Err` is a cancel.
fn wipe(item: &Item, passes: u32, ctx: &OpContext) -> Result<io::Result<()>, OpError> {
    let path = &item.path;
    match item.entry.kind {
        EntryKind::Dir => return Ok(rename_random(path).and_then(|temp| crate::remove_dir(&temp))),
        EntryKind::File => {}
        // Links and special files: nothing to overwrite.
        _ => return Ok(rename_random(path).and_then(|temp| crate::remove_file(&temp))),
    }
    // Upstream makes read-only files writable (the user confirmed them).
    #[cfg(unix)]
    if let Some(mode) = item.entry.mode.filter(|mode| mode & 0o200 == 0) {
        use std::os::unix::fs::PermissionsExt as _;
        let writable = fs::Permissions::from_mode((mode | 0o200) & 0o7777);
        if let Err(err) = fs::set_permissions(path, writable) {
            return Ok(Err(err));
        }
    }
    #[cfg(windows)]
    if let Some(attributes) = item.entry.attributes
        && attributes & FILE_ATTRIBUTE_READONLY != 0
        && let Err(err) =
            crate::windows::set_attributes(path, attributes & !FILE_ATTRIBUTE_READONLY)
    {
        return Ok(Err(err));
    }
    // Upstream checks write access before renaming.
    let mut file = match fs::OpenOptions::new().write(true).open(path) {
        Ok(file) => file,
        Err(err) => return Ok(Err(err)),
    };
    let temp = match rename_random(path) {
        Ok(temp) => temp,
        Err(err) => return Ok(Err(err)),
    };
    let size = match file.metadata() {
        Ok(metadata) => metadata.len(),
        Err(err) => return Ok(Err(err)),
    };
    let mut buffer = vec![0u8; 64 * 1024];
    let mut random = Xorshift::seeded();
    for _ in 0..passes {
        for step in 0..3 {
            match step {
                0 => buffer.fill(0x00),
                1 => buffer.fill(0xFF),
                _ => {}
            }
            if let Err(err) = file.rewind() {
                return Ok(Err(err));
            }
            let mut left = size;
            while left > 0 {
                if step == 2 {
                    random.fill(&mut buffer);
                }
                let n = left.min(buffer.len() as u64) as usize;
                if let Err(err) = file.write_all(&buffer[..n]) {
                    return Ok(Err(err));
                }
                left -= n as u64;
                ctx.check()?;
            }
            if let Err(err) = file.sync_data() {
                return Ok(Err(err));
            }
        }
    }
    if let Err(err) = file.set_len(0) {
        return Ok(Err(err));
    }
    drop(file);
    Ok(crate::remove_file(&temp))
}

/// Renames `path` to an unused random name in its directory (upstream
/// `GetTempName`), so the old name is gone from the directory too.
fn rename_random(path: &Path) -> io::Result<PathBuf> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut random = Xorshift::seeded();
    for _ in 0..100 {
        let candidate = dir.join(format!("{:016x}", random.next()));
        // `symlink_metadata`: a dangling link also occupies the name.
        if fs::symlink_metadata(&candidate).is_err() {
            fs::rename(path, &candidate)?;
            return Ok(candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free temporary name",
    ))
}

/// Fast non-cryptographic random bytes (xorshift64*); a wipe needs noise,
/// not secrets (upstream uses ISAAC).
struct Xorshift(u64);

impl Xorshift {
    fn seeded() -> Self {
        use std::hash::{BuildHasher as _, Hasher as _};
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        );
        Self(hasher.finish() | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn fill(&mut self, buffer: &mut [u8]) {
        for chunk in buffer.chunks_mut(8) {
            let bytes = self.next().to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::{Arc, Mutex};

    use crate::link::{test_read_only, test_symlink as symlink};

    use dc_core::{
        ask::{Answer, QuestionKind},
        control::Control,
    };

    use super::*;

    fn wipe_options() -> DeleteOptions {
        DeleteOptions {
            confirm_read_only_hidden: false,
            wipe_passes: 2,
            ..DeleteOptions::default()
        }
    }

    #[test]
    fn wipe_overwrites_truncates_and_removes_every_name() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("secret");
        fs::create_dir_all(dir.join("inner")).unwrap();
        fs::write(dir.join("inner/key"), vec![b'k'; 100_000]).unwrap();
        fs::write(dir.join("note"), "plans").unwrap();
        symlink("note", dir.join("link")).unwrap();
        // A second name for the key file shows what happened to its data.
        let witness = tmp.path().join("witness");
        fs::hard_link(dir.join("inner/key"), &witness).unwrap();
        let (result, asked) = run(std::slice::from_ref(&dir), wipe_options(), &[]);
        assert!(result.unwrap().complete && asked.is_empty());
        assert!(!dir.exists());
        assert_eq!(fs::metadata(&witness).unwrap().len(), 0);
        // Only the witness is left: no temporary names behind.
        let left: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["witness"]);
    }

    #[test]
    fn wipe_handles_read_only_files() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("ro");
        fs::write(&file, "data").unwrap();
        test_read_only(&file, true);
        let (result, _) = run(std::slice::from_ref(&file), wipe_options(), &[]);
        assert!(result.unwrap().complete);
        assert!(fs::read_dir(tmp.path()).unwrap().next().is_none());
    }

    #[test]
    fn random_names_do_not_repeat() {
        let mut random = Xorshift::seeded();
        let names: std::collections::HashSet<u64> = (0..1000).map(|_| random.next()).collect();
        assert_eq!(names.len(), 1000);
        let mut buffer = [0u8; 13];
        random.fill(&mut buffer);
        assert!(buffer.iter().any(|&b| b != 0));
    }

    fn run(
        paths: &[PathBuf],
        options: DeleteOptions,
        answers: &[Choice],
    ) -> (Result<OpOutcome, OpError>, Vec<QuestionKind>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let answers = Arc::new(Mutex::new(
            answers.iter().rev().copied().collect::<Vec<_>>(),
        ));
        let asker = {
            let asked = asked.clone();
            move |q: &Question| {
                asked.lock().unwrap().push(q.kind.clone());
                Answer::from(
                    answers
                        .lock()
                        .unwrap()
                        .pop()
                        .unwrap_or_else(|| panic!("unexpected question: {q:?}")),
                )
            }
        };
        let mut ctx = OpContext::new(Control::new(), Box::new(asker), None);
        let result = DeleteOperation::new(paths.to_vec(), options).run(&mut ctx);
        let asked = asked.lock().unwrap().clone();
        (result, asked)
    }

    #[test]
    fn deletes_trees_but_not_link_targets() {
        let tmp = tempfile::tempdir().unwrap();
        let keep = tmp.path().join("keep");
        fs::create_dir(&keep).unwrap();
        fs::write(keep.join("k.txt"), "k").unwrap();
        let d = tmp.path().join("d");
        fs::create_dir_all(d.join("sub/deeper")).unwrap();
        fs::write(d.join("sub/deeper/x.txt"), "x").unwrap();
        symlink(&keep, d.join("link-to-keep")).unwrap();
        fs::write(tmp.path().join("f"), "f").unwrap();
        let (result, asked) = run(
            &[d.clone(), tmp.path().join("f")],
            DeleteOptions::default(),
            &[],
        );
        assert!(result.unwrap().complete);
        assert!(asked.is_empty());
        assert!(!d.exists());
        assert!(!tmp.path().join("f").exists());
        assert!(
            keep.join("k.txt").exists(),
            "links are deleted, not followed"
        );
    }

    #[test]
    fn read_only_and_hidden_items_are_confirmed() {
        let tmp = tempfile::tempdir().unwrap();
        let ro = tmp.path().join("ro");
        fs::write(&ro, "r").unwrap();
        test_read_only(&ro, true);
        let hidden = tmp.path().join(".hidden");
        fs::write(&hidden, "h").unwrap();
        #[cfg(windows)]
        crate::windows::set_attributes(&hidden, 0x2).unwrap();
        let plain = tmp.path().join("plain");
        fs::write(&plain, "p").unwrap();
        // Processed in reverse: plain (no question), .hidden (Skip), ro (Yes).
        let (result, asked) = run(
            &[ro.clone(), hidden.clone(), plain.clone()],
            DeleteOptions::default(),
            &[Choice::Skip, Choice::Yes],
        );
        assert!(!result.unwrap().complete);
        assert_eq!(asked.len(), 2);
        assert!(!plain.exists());
        assert!(hidden.exists(), "skipped");
        assert!(!ro.exists());
    }

    #[test]
    fn skip_all_read_only_and_no_confirmation_option() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join(".a");
        let b = tmp.path().join(".b");
        fs::write(&a, "").unwrap();
        #[cfg(windows)]
        crate::windows::set_attributes(&a, 0x2).unwrap();
        fs::write(&b, "").unwrap();
        #[cfg(windows)]
        crate::windows::set_attributes(&b, 0x2).unwrap();
        let (_, asked) = run(
            &[a.clone(), b.clone()],
            DeleteOptions::default(),
            &[Choice::SkipAll],
        );
        assert_eq!(asked.len(), 1);
        assert!(a.exists() && b.exists());

        let options = DeleteOptions {
            confirm_read_only_hidden: false,
            ..DeleteOptions::default()
        };
        let (result, asked) = run(&[a.clone(), b.clone()], options, &[]);
        assert!(result.unwrap().complete && asked.is_empty());
        assert!(!a.exists() && !b.exists());
    }

    #[cfg(unix)]
    #[test]
    fn errors_ask_and_abort_stops() {
        let tmp = tempfile::tempdir().unwrap();
        let locked = tmp.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("x"), "x").unwrap();
        fs::write(tmp.path().join("y"), "y").unwrap();
        // Without write permission on the directory its entries cannot go.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        if fs::remove_file(locked.join("x")).is_ok() {
            eprintln!("running as root: skipped");
            return;
        }
        let options = DeleteOptions {
            confirm_read_only_hidden: false,
            ..DeleteOptions::default()
        };
        // y goes first (reverse order), then x fails → Abort.
        let (result, asked) = run(
            &[locked.clone(), tmp.path().join("y")],
            options,
            &[Choice::Abort],
        );
        assert!(matches!(result, Err(OpError::Aborted)));
        assert!(matches!(asked[..], [QuestionKind::Error { .. }]));
        assert!(!tmp.path().join("y").exists());
        assert!(locked.join("x").exists());

        // Skip all: x and then its directory fail without more questions.
        let skip = DeleteOptions {
            skip_errors: true,
            ..options
        };
        let (result, asked) = run(std::slice::from_ref(&locked), skip, &[]);
        assert!(!result.unwrap().complete && asked.is_empty());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn missing_items_are_not_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let (result, asked) = run(&[tmp.path().join("gone")], DeleteOptions::default(), &[]);
        assert!(result.unwrap().complete && asked.is_empty());
    }

    #[test]
    fn deleting_removes_comments_when_asked() {
        use crate::descript::{DESCRIPT_ION, read_comment, write_comment};
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join("a"), b"a").unwrap();
        fs::create_dir(dir.join("d")).unwrap();
        fs::write(dir.join("keep"), b"k").unwrap();
        for name in ["a", "d", "keep"] {
            write_comment(dir, name, "c").unwrap();
        }
        let options = DeleteOptions {
            process_comments: true,
            ..DeleteOptions::default()
        };
        let (result, _) = run(&[dir.join("a"), dir.join("d")], options, &[]);
        assert!(result.unwrap().complete);
        assert_eq!(read_comment(dir, "a").unwrap(), None);
        assert_eq!(read_comment(dir, "d").unwrap(), None);
        assert_eq!(read_comment(dir, "keep").unwrap().as_deref(), Some("c"));

        // Deleting descript.ion with the files does not bring it back.
        let (result, _) = run(&[dir.join("keep"), dir.join(DESCRIPT_ION)], options, &[]);
        assert!(result.unwrap().complete);
        assert!(!dir.join(DESCRIPT_ION).exists());
    }
}
