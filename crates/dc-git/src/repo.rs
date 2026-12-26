// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Finding the repository a folder is in, without starting `git`.

use std::{
    fs,
    path::{Path, PathBuf},
};

/// A repository with a working folder. All paths are resolved ones.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Repo {
    /// The top of the working folder.
    pub root: PathBuf,
    /// Where git keeps this working folder's data: usually `.git`, another
    /// place for worktrees and submodules.
    pub git_dir: PathBuf,
}

/// A folder in a repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub repo: Repo,
    /// The folder, relative to the root; empty for the root.
    pub prefix: PathBuf,
}

/// Something git has begun and waits to have finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Merge,
    Rebase,
    CherryPick,
    Revert,
    Bisect,
}

/// The repository that `dir` is in. `None` inside of its `.git` as well.
pub fn find(dir: &Path) -> Option<Place> {
    // git resolves links too, and names files from the real root.
    let dir = dunce::canonicalize(dir).ok()?;
    let (root, git_dir) = dir
        .ancestors()
        .find_map(|root| Some((root, git_dir(root)?)))?;
    if dir.starts_with(&git_dir) {
        return None;
    }
    let prefix = dir.strip_prefix(root).ok()?.to_owned();
    let root = root.to_owned();
    Some(Place {
        repo: Repo { root, git_dir },
        prefix,
    })
}

/// Whether `dir` is the top of a repository.
pub fn is_repository(dir: &Path) -> bool {
    git_dir(dir).is_some()
}

fn git_dir(root: &Path) -> Option<PathBuf> {
    let git = root.join(".git");
    let kind = fs::metadata(&git).ok()?;
    let dir = if kind.is_dir() {
        git
    } else {
        // A worktree's or a submodule's: "gitdir: PATH". Not a big file that
        // only has the name.
        if kind.len() > 64 * 1024 {
            return None;
        }
        let text = fs::read(&git).ok()?;
        let path = text.strip_prefix(b"gitdir:")?.trim_ascii();
        root.join(crate::status::path(path)?)
    };
    // Any folder can be called `.git`.
    let dir = dunce::canonicalize(dir).ok()?;
    dir.join("HEAD").symlink_metadata().is_ok().then_some(dir)
}

impl Repo {
    /// What git waits to have finished here, if anything.
    pub fn activity(&self) -> Option<Activity> {
        [
            ("rebase-merge", Activity::Rebase),
            ("rebase-apply", Activity::Rebase),
            ("MERGE_HEAD", Activity::Merge),
            ("CHERRY_PICK_HEAD", Activity::CherryPick),
            ("REVERT_HEAD", Activity::Revert),
            ("BISECT_LOG", Activity::Bisect),
        ]
        .into_iter()
        .find_map(|(name, activity)| self.git_dir.join(name).exists().then_some(activity))
    }
}

/// Whether a change of `name` in the git folder can change the status.
pub fn matters(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    // The rest comes and goes with every command, first of all `index.lock`.
    matches!(
        name.as_ref(),
        "index" | "HEAD" | "config" | "packed-refs" | "rebase-merge" | "rebase-apply"
    ) || (name.ends_with("_HEAD") || name == "BISECT_LOG")
}
