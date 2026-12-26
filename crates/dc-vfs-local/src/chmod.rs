// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Changing permission bits, owner, group and times (upstream `TFileSystemSetFilePropertyOperation`
//! `ufilesystemsetfilepropertyoperation.pas`, driven by the properties dialog
//! `ffileproperties.pas` and `fsetfileproperties.pas`).
//!
//! Like upstream's dialog, a change is the bits to set and the bits to
//! clear: every item keeps the bits the user did not touch, so applying
//! "group may write" to a tree does not make files executable or
//! directories unenterable. Symbolic links are left alone (`chmod` would
//! change their targets).

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use dc_core::{
    ask::{Choice, Question},
    entry::EntryKind,
    operation::{OpContext, OpError, OpOutcome, Operation, Progress},
};

use crate::stat_entry;

/// Permission bits a change may touch: rwx for owner, group and others,
/// set-user-id, set-group-id, sticky.
///
/// On Windows the operation works on attributes instead: read-only, hidden,
/// system, archive.
#[cfg(not(windows))]
pub const MODE_BITS: u32 = 0o7777;
#[cfg(windows)]
pub const MODE_BITS: u32 = crate::windows::SETTABLE;

/// Sets and clears permission bits on files and, optionally, everything
/// below directories.
#[derive(Clone, Debug)]
pub struct ChangeModeOperation {
    paths: Vec<PathBuf>,
    set: u32,
    clear: u32,
    recursive: bool,
    owner: Option<u32>,
    group: Option<u32>,
    modified: Option<SystemTime>,
    accessed: Option<SystemTime>,
}

impl ChangeModeOperation {
    /// Sets the bits in `set` and clears those in `clear` (both within
    /// [`MODE_BITS`]) on `paths`, and below them when `recursive`.
    pub fn new(paths: Vec<PathBuf>, set: u32, clear: u32, recursive: bool) -> Self {
        Self {
            paths,
            set: set & MODE_BITS,
            clear: clear & MODE_BITS & !set,
            recursive,
            owner: None,
            group: None,
            modified: None,
            accessed: None,
        }
    }

    /// Gives the items to `owner` and `group`, where they are given. Only
    /// root can give files away; the owner can choose among their groups.
    pub fn with_owner(mut self, owner: Option<u32>, group: Option<u32>) -> Self {
        (self.owner, self.group) = (owner, group);
        self
    }

    /// Sets the times that are given.
    pub fn with_times(
        mut self,
        modified: Option<SystemTime>,
        accessed: Option<SystemTime>,
    ) -> Self {
        (self.modified, self.accessed) = (modified, accessed);
        self
    }

    /// Changes one item with `mode`. The order matters: a new owner clears
    /// the set-user-id bits.
    fn change(&self, path: &Path, mode: u32) -> io::Result<()> {
        let owner = self.owner.is_some() || self.group.is_some();
        if owner {
            chown(path, self.owner, self.group)?;
        }
        let wanted = self.apply(mode);
        if wanted != mode & MODE_BITS || (owner && cfg!(unix) && wanted & 0o7000 != 0) {
            chmod(path, wanted)?;
        }
        if self.modified.is_some() || self.accessed.is_some() {
            let mut times = fs::FileTimes::new();
            if let Some(time) = self.modified {
                times = times.set_modified(time);
            }
            if let Some(time) = self.accessed {
                times = times.set_accessed(time);
            }
            crate::set_file_times(path, times)?;
        }
        Ok(())
    }

    /// The mode an item with `mode` gets.
    pub fn apply(&self, mode: u32) -> u32 {
        (mode & MODE_BITS | self.set) & !self.clear
    }
}

impl Operation for ChangeModeOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        let mut items = Vec::new();
        for path in &self.paths {
            collect(path, self.recursive, &mut items, ctx)?;
        }
        let mut progress = Progress {
            total_files: items.len() as u64,
            ..Progress::default()
        };
        let mut skip_errors = false;
        let mut complete = true;
        for (path, mode) in items {
            ctx.check()?;
            progress.current_from = path.clone();
            ctx.progress(&progress);
            complete &= try_change(ctx, &path, &mut skip_errors, || self.change(&path, mode))?;
            progress.done_files += 1;
        }
        ctx.progress_now(&progress);
        Ok(OpOutcome { complete })
    }
}

/// The items to change with their current modes; links are left out and
/// not followed.
fn collect(
    path: &Path,
    recursive: bool,
    items: &mut Vec<(PathBuf, u32)>,
    ctx: &OpContext,
) -> Result<(), OpError> {
    ctx.check()?;
    let entry = stat_entry(path).map_err(|source| OpError::Io {
        path: path.to_owned(),
        source,
    })?;
    if entry.is_symlink() {
        return Ok(());
    }
    if let Some(mode) = entry.mode.or(entry.attributes) {
        items.push((path.to_owned(), mode));
    }
    if recursive && entry.kind == EntryKind::Dir {
        match fs::read_dir(path) {
            Ok(read_dir) => {
                let mut names: Vec<_> = read_dir
                    .filter_map(|e| e.ok().map(|e| e.file_name()))
                    .collect();
                names.sort();
                for name in names {
                    collect(&path.join(name), true, items, ctx)?;
                }
            }
            Err(err) => tracing::debug!(path = %path.display(), "cannot list: {err}"),
        }
    }
    Ok(())
}

/// Runs `change` of `path` until it works or the user gives up on it.
pub fn try_change(
    ctx: &mut OpContext,
    path: &Path,
    skip_errors: &mut bool,
    mut change: impl FnMut() -> io::Result<()>,
) -> Result<bool, OpError> {
    loop {
        let err = match change() {
            Ok(()) => return Ok(true),
            Err(err) => err,
        };
        ctx.failed("change attributes of", path, &err);
        if *skip_errors {
            return Ok(false);
        }
        let answer = ctx.ask(Question::error(
            path.to_owned(),
            "change attributes of",
            &err,
        ));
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

#[cfg(unix)]
fn chown(path: &Path, owner: Option<u32>, group: Option<u32>) -> io::Result<()> {
    std::os::unix::fs::chown(path, owner, group)
}

#[cfg(not(unix))]
fn chown(_: &Path, _: Option<u32>, _: Option<u32>) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(unix)]
fn chmod(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(windows)]
fn chmod(path: &Path, attributes: u32) -> io::Result<()> {
    crate::windows::set_attributes(path, attributes)
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn attributes_below_a_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("d");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("f"), "x").unwrap();
        // Read-only and hidden; no longer changed since the last backup.
        let mut op = ChangeModeOperation::new(vec![dir.clone()], 0x3, 0x20, true);
        let asker = Box::new(|q: &Question| panic!("unexpected question {:?}", q.kind));
        let mut ctx = OpContext::new(dc_core::Control::new(), asker, None);
        assert!(op.run(&mut ctx).unwrap().complete);
        let entry = stat_entry(&dir.join("f")).unwrap();
        assert_eq!(entry.attributes_text(), "-r-h----");
        assert!(stat_entry(&dir).unwrap().is_hidden());
        crate::remove_file(&dir.join("f")).unwrap();
        crate::remove_dir(&dir).unwrap();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use dc_core::control::Control;

    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & MODE_BITS
    }

    fn run(op: &mut ChangeModeOperation) -> OpOutcome {
        let asker = Box::new(|q: &Question| panic!("unexpected question {:?}", q.kind));
        let mut ctx = OpContext::new(Control::new(), asker, None);
        op.run(&mut ctx).unwrap()
    }

    #[test]
    fn only_the_changed_bits_change() {
        let op = ChangeModeOperation::new(vec![], 0o020, 0o004, false);
        assert_eq!(op.apply(0o100755), 0o771);
        assert_eq!(op.apply(0o644), 0o660);
        // A bit both set and cleared is set.
        let op = ChangeModeOperation::new(vec![], 0o001, 0o001, false);
        assert_eq!(op.apply(0o640), 0o641);
    }

    #[test]
    fn times_and_owner() {
        use std::os::unix::fs::MetadataExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("dir");
        let file = dir.join("file");
        fs::create_dir(&dir).unwrap();
        fs::write(&file, "x").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o6755)).unwrap();
        let before = fs::metadata(&file).unwrap();
        let time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        // Our own ids: nobody else's can be given away here.
        let mut op = ChangeModeOperation::new(vec![dir.clone()], 0, 0, true)
            .with_owner(Some(before.uid()), Some(before.gid()))
            .with_times(Some(time), None);
        assert!(run(&mut op).complete);
        for path in [&dir, &file] {
            assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), time);
        }
        assert_eq!(mode(&file), 0o6755, "kept although the owner was set");
        let accessed = fs::metadata(&file).unwrap().accessed().unwrap();
        assert_eq!(accessed, before.accessed().unwrap());
    }

    #[test]
    fn recursive_keeps_directories_enterable_and_skips_links() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().join("top");
        fs::create_dir_all(top.join("sub")).unwrap();
        fs::write(top.join("sub/f"), "x").unwrap();
        let outside = tmp.path().join("outside");
        fs::write(&outside, "y").unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&outside, top.join("link")).unwrap();
        for (path, m) in [
            (&top, 0o755),
            (&top.join("sub"), 0o700),
            (&top.join("sub/f"), 0o600),
        ] {
            fs::set_permissions(path, fs::Permissions::from_mode(m)).unwrap();
        }
        // Group may read and write; others may not read.
        let mut op = ChangeModeOperation::new(vec![top.clone()], 0o060, 0o004, true);
        assert!(run(&mut op).complete);
        assert_eq!(mode(&top), 0o771);
        assert_eq!(mode(&top.join("sub")), 0o760);
        assert_eq!(mode(&top.join("sub/f")), 0o660);
        assert_eq!(mode(&outside), 0o600, "link target changed");
    }

    #[test]
    fn without_recursion_only_the_item_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("d");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("f"), "x").unwrap();
        fs::set_permissions(dir.join("f"), fs::Permissions::from_mode(0o644)).unwrap();
        let mut op = ChangeModeOperation::new(vec![dir.clone()], 0o1000, 0, false);
        run(&mut op);
        assert_eq!(mode(&dir) & 0o1000, 0o1000);
        assert_eq!(mode(&dir.join("f")), 0o644);
    }
}
