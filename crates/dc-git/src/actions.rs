// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Staging, unstaging, and bringing files back.
//!
//! What is to be done is worked out from the status, file by file. git is
//! never given a folder: it would take repositories in it along.

use std::{
    collections::{BTreeSet, HashSet},
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    sync::Mutex,
};

use dc_core::host::{self, Lifetime};

use crate::{
    blob::git_name,
    repo::Repo,
    run::{Git, GitError, failed},
    status::path,
};

/// What is different about a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// git knows it.
    Tracked {
        staged: bool,
        /// What is staged is a new file.
        added: bool,
        /// What is staged is that the file is gone.
        removed: bool,
        /// Different from what is staged.
        changed: bool,
        /// Not in the working folder.
        gone: bool,
        /// A submodule, or a file of which only the name is staged
        /// (`git add -N`): there is nothing to bring back.
        no_contents: bool,
    },
    Conflict,
    Untracked,
    /// An untracked folder that is a repository itself.
    Repository,
    Ignored,
}

/// A file that is not as in the last commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// From the repository's root.
    pub path: PathBuf,
    pub kind: Kind,
}

/// What to discard; paths from the repository's root.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Discard {
    /// Changed files; their staged version comes back.
    pub changed: Vec<PathBuf>,
    /// Deleted ones, which come back too.
    pub gone: Vec<PathBuf>,
    /// Files git does not know, and folders with nothing else in them.
    pub untracked: Vec<PathBuf>,
    /// Files in conflict, submodules, repositories.
    pub left_out: usize,
    /// Files that are staged and not changed since.
    pub only_staged: usize,
}

impl Discard {
    /// Of `changes`, those in `wanted`: files and folders, by their path from
    /// the root.
    pub fn of(changes: &[Change], wanted: &[PathBuf]) -> Self {
        let mut out = Self::default();
        let mut untracked = Vec::new();
        for change in changes {
            let path = &change.path;
            match change.kind {
                Kind::Tracked { changed: false, .. } => out.only_staged += 1,
                Kind::Tracked {
                    no_contents: true, ..
                }
                | Kind::Conflict
                | Kind::Repository => out.left_out += 1,
                Kind::Tracked { gone: true, .. } => out.gone.push(path.clone()),
                Kind::Tracked { .. } => out.changed.push(path.clone()),
                Kind::Untracked => untracked.push(path),
                Kind::Ignored => {}
            }
        }
        // A folder goes as a whole if there is nothing but untracked files
        // in it. Else the trash would have each file on its own.
        let mixed: HashSet<&Path> = changes
            .iter()
            .filter(|change| change.kind != Kind::Untracked)
            .flat_map(|change| change.path.ancestors())
            .collect();
        let wanted: HashSet<&Path> = wanted.iter().map(PathBuf::as_path).collect();
        let mut units = BTreeSet::new();
        for file in untracked {
            let within: Vec<&Path> = file.ancestors().collect();
            let top = within.iter().rposition(|p| wanted.contains(p)).unwrap_or(0);
            let unit = within[..=top]
                .iter()
                .rev()
                .find(|p| !p.as_os_str().is_empty() && !mixed.contains(*p));
            units.insert(unit.map_or_else(|| file.clone(), |p| p.to_path_buf()));
        }
        out.untracked = units.into_iter().collect();
        out
    }

    pub fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.gone.is_empty() && self.untracked.is_empty()
    }
}

impl Git {
    /// The files in `wanted` (files and folders, from the root) that are not
    /// as in the last commit, each by itself.
    pub fn changes(
        &self,
        repo: &Repo,
        trusted: bool,
        wanted: &[PathBuf],
    ) -> Result<Vec<Change>, GitError> {
        self.check_trust(repo, trusted)?;
        let mut command = self.look(repo);
        command.args(["status", "--porcelain=v2", "-z", "--untracked-files=all"]);
        command.args(["--ignored=matching", "--ignore-submodules=dirty"]);
        command.arg("--no-renames");
        let out = Self::output(command)?;
        if !out.status.success() {
            return Err(failed(&out));
        }
        let wanted: HashSet<&Path> = wanted.iter().map(PathBuf::as_path).collect();
        let mut changes = parse(&out.stdout);
        changes.retain(|change| change.path.ancestors().any(|p| wanted.contains(p)));
        Ok(changes)
    }

    /// Stages `changes` as they are in the working folder, deleted files too.
    /// Files in conflict count as resolved then. Repositories and ignored
    /// files are left out.
    pub fn stage(&self, repo: &Repo, trusted: bool, changes: &[Change]) -> Result<(), GitError> {
        self.check_trust(repo, trusted)?;
        let wanted = |change: &&Change| match change.kind {
            Kind::Tracked { changed, .. } => changed,
            Kind::Conflict | Kind::Untracked => true,
            Kind::Repository | Kind::Ignored => false,
        };
        let there: HashSet<&Path> = changes
            .iter()
            .filter(wanted)
            .filter(|change| !matches!(change.kind, Kind::Tracked { gone: true, .. }))
            .map(|change| change.path.as_path())
            .collect();
        // A file or link where a folder was: git takes the folder's files
        // out itself, and refuses them by name.
        let paths = changes
            .iter()
            .filter(wanted)
            .map(|change| change.path.as_path())
            .filter(|path| !path.ancestors().skip(1).any(|p| there.contains(p)));
        self.write(repo, &["add", "-A"], paths)
    }

    /// Makes what is staged of `changes` as in the last commit again. The
    /// working files stay as they are.
    pub fn unstage(&self, repo: &Repo, trusted: bool, changes: &[Change]) -> Result<(), GitError> {
        self.check_trust(repo, trusted)?;
        let mut paths: BTreeSet<PathBuf> = changes
            .iter()
            .filter(|change| matches!(change.kind, Kind::Tracked { staged: true, .. }))
            .map(|change| change.path.clone())
            .collect();
        // Of a renamed file the panel shows only the new name.
        for (old, new) in self.renames(repo)? {
            if paths.contains(&new) {
                paths.insert(old);
            }
        }
        // `restore --staged` fails before the first commit.
        self.write(repo, &["reset", "-q"], paths.iter().map(PathBuf::as_path))
    }

    /// Whether git can write the staged versions of `paths`: tries it in the
    /// folder `scratch`. Files can be missing in a partial clone, and filters
    /// can fail.
    pub fn try_restore(
        &self,
        repo: &Repo,
        trusted: bool,
        paths: &[PathBuf],
        scratch: &Path,
    ) -> Result<(), GitError> {
        self.check_trust(repo, trusted)?;
        if paths.is_empty() {
            return Ok(());
        }
        // All that writes the index makes this first.
        if repo.git_dir.join("index.lock").exists() {
            return Err(GitError::Busy);
        }
        let mut prefix = scratch.as_os_str().to_owned();
        prefix.push("/");
        let mut option = std::ffi::OsString::from("--prefix=");
        option.push(prefix);
        let mut command = self.look(repo);
        command.args(["checkout-index", "-q", "-z", "--stdin"]);
        command.arg(option);
        Self::feed(command, paths.iter().map(PathBuf::as_path))
    }

    /// Writes the staged versions of `paths`. Where there is something it is
    /// left alone, as git would delete it, a folder with all that is in it.
    /// Returns the paths left out for that.
    pub fn restore(
        &self,
        repo: &Repo,
        trusted: bool,
        paths: &[PathBuf],
    ) -> Result<Vec<PathBuf>, GitError> {
        self.check_trust(repo, trusted)?;
        let (free, taken): (Vec<&PathBuf>, Vec<_>) =
            paths.iter().partition(|path| is_free(&repo.root, path));
        self.write(repo, &["restore"], free.into_iter().map(PathBuf::as_path))?;
        Ok(taken.into_iter().cloned().collect())
    }

    /// Files renamed since the last commit, if that is staged: old, new.
    pub fn renames(&self, repo: &Repo) -> Result<Vec<(PathBuf, PathBuf)>, GitError> {
        if !self.has_commit(repo)? {
            return Ok(Vec::new());
        }
        let mut command = self.look(repo);
        command.args(["diff-index", "--cached", "--find-renames", "-z"]);
        command.args(["--name-status", "--diff-filter=R", "HEAD", "--"]);
        let out = Self::output(command)?;
        if !out.status.success() {
            return Err(failed(&out));
        }
        // "R100 NUL old NUL new NUL".
        let fields: Vec<&[u8]> = out.stdout.split(|b| *b == 0).collect();
        Ok(fields
            .as_chunks::<3>()
            .0
            .iter()
            .filter_map(|[_, old, new]| Some((path(old)?, path(new)?)))
            .collect())
    }

    /// Runs a command that writes the index, for `paths` and nothing else.
    fn write<'a>(
        &self,
        repo: &Repo,
        args: &[&str],
        paths: impl Iterator<Item = &'a Path>,
    ) -> Result<(), GitError> {
        // Two at once, and the second one fails.
        static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
        let mut paths = paths.peekable();
        // Without a path git takes everything.
        if paths.peek().is_none() {
            return Ok(());
        }
        let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let mut command = self.look(repo);
        command
            // Programs again. None of git's hooks is meant for these.
            .args(["-c", "core.hooksPath=/dev/null"])
            // A file called `*` is only that file.
            .env("GIT_LITERAL_PATHSPECS", "1")
            .args(args)
            .args(["--pathspec-from-file=-", "--pathspec-file-nul"]);
        Self::feed(command, paths)
    }

    /// Runs `command` with `paths` as its input.
    fn feed<'a>(
        command: std::process::Command,
        paths: impl Iterator<Item = &'a Path>,
    ) -> Result<(), GitError> {
        let mut input = Vec::new();
        for path in paths {
            input.extend_from_slice(git_name(path).as_encoded_bytes());
            input.push(0);
        }
        let mut command = host::command(command, Lifetime::Ours);
        command.stdout(Stdio::null());
        let out = Self::talk(command, input)?;
        match out.status.success() {
            true => Ok(()),
            false => Err(failed(&out)),
        }
    }

    /// Runs `command` with `input`, and takes what it prints.
    pub(crate) fn talk(
        mut command: std::process::Command,
        input: Vec<u8>,
    ) -> std::io::Result<Output> {
        let mut child = command
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take();
        // On a thread: git may fill its other pipe before it has read all.
        let writer = std::thread::spawn(move || {
            // Why it does not listen, it says itself.
            stdin.map(|mut stdin| stdin.write_all(&input).ok())
        });
        let out = child.wait_with_output()?;
        let _ = writer.join();
        Ok(out)
    }
}

/// Whether nothing is at `path`, and only real folders are above it.
fn is_free(root: &Path, path: &Path) -> bool {
    let nothing = |path: &Path| {
        fs::symlink_metadata(root.join(path)).is_err_and(|err| {
            matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            )
        })
    };
    nothing(path)
        && path
            .ancestors()
            .skip(1)
            .filter(|folder| !folder.as_os_str().is_empty())
            .all(|folder| {
                nothing(folder)
                    || fs::symlink_metadata(root.join(folder)).is_ok_and(|meta| meta.is_dir())
            })
}

/// Reads `git status --porcelain=v2 -z --no-renames`.
fn parse(output: &[u8]) -> Vec<Change> {
    output
        .split(|b| *b == 0)
        .filter_map(|record| {
            let (kind, rest) = record.split_first_chunk::<2>()?;
            let (kind, name) = match kind {
                // XY sub mH mI mW hH hI path
                b"1 " => {
                    let mut fields = rest.splitn(8, |b| *b == b' ');
                    let &[x, y] = fields.next()? else {
                        return None;
                    };
                    let submodule = fields.next()?.first() == Some(&b'S');
                    let kind = Kind::Tracked {
                        staged: x != b'.',
                        added: x == b'A',
                        removed: x == b'D',
                        changed: y != b'.',
                        gone: y == b'D',
                        no_contents: submodule || y == b'A',
                    };
                    (kind, fields.nth(5)?)
                }
                b"u " => (Kind::Conflict, rest.splitn(10, |b| *b == b' ').nth(9)?),
                b"? " => match rest.strip_suffix(b"/") {
                    Some(name) => (Kind::Repository, name),
                    None => (Kind::Untracked, rest),
                },
                b"! " => (Kind::Ignored, rest.strip_suffix(b"/").unwrap_or(rest)),
                _ => return None,
            };
            let path = path(name)?;
            Some(Change { path, kind })
        })
        .collect()
}
