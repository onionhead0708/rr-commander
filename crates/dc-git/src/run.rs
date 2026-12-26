// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Starting `git`.

use std::{
    io,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

use dc_core::host::{self, Lifetime};

use crate::{repo::Repo, status::Status};

/// Why there is no answer from git.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// The repository's own configuration names programs that reading the
    /// status would run.
    #[error("the repository's configuration names programs to run")]
    NotTrusted,
    /// The command would run these, which the repository brings along.
    #[error("this runs programs of the repository: {}", .0.join(", "))]
    WouldRun(Vec<String>),
    /// git refuses folders of other users (`safe.directory`).
    #[error("{0}")]
    OtherOwner(String),
    /// A folder, a link or a submodule.
    #[error("only files can be compared")]
    NotAFile,
    #[error("the file is in conflict: there is no staged version")]
    Conflict,
    #[error("another git is at work in this repository")]
    Busy,
    #[error("stopped")]
    Stopped,
    /// A merge or the like waits to be finished.
    #[error("there is something unfinished in this repository")]
    Unfinished(crate::Activity),
    #[error("there is nothing to continue or to abort")]
    NothingOpen,
    #[error("there is no current branch")]
    NoBranch,
    #[error("there is no commit yet")]
    NoCommit,
    #[error("the repository has no server (remote)")]
    NoRemote,
    /// The branch follows none of a server.
    #[error("{0} follows no branch of a server")]
    NoUpstream(String),
    /// The server's branch that the current one follows is not there.
    #[error("{0} is not on the server")]
    Gone(String),
    #[error("the file is not in conflict")]
    NoConflict,
    /// The current commit is on no branch.
    #[error("the current commit is on no branch")]
    Loose,
    /// Files that bringing back a stash entry would write over.
    #[error("these files are in the way: {}", list(.0))]
    InTheWay(Vec<PathBuf>),
    /// A folder that a commit does not have.
    #[error("this folder is not in that version")]
    NotThere,
    #[error("there is no version called {0}")]
    NoSuchVersion(String),
    #[error("there are no changes")]
    NoChanges,
    #[error("this is not in git's stash any more")]
    NotStashed,
    #[error("the last commit does not have this file")]
    NotCommitted,
    #[error("the server does not have the last commit")]
    NotPushed,
    #[error("the website of this server is not known")]
    NoWebsite,
    /// The server has commits that are not here.
    #[error("{0} has commits that are not here")]
    Behind(String),
    /// What git printed when it was not about the server.
    #[error("{0}")]
    Local(String),
    #[error("git cannot be started: {0}")]
    Start(#[from] io::Error),
    /// What git printed.
    #[error("{0}")]
    Failed(String),
}

fn list(files: &[PathBuf]) -> String {
    let names: Vec<_> = files.iter().map(|f| f.display().to_string()).collect();
    names.join(", ")
}

/// The git program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Git {
    program: PathBuf,
}

/// Variables that point git at another repository, set when we were started
/// from a git hook or alias.
const ELSEWHERE: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
];

/// Where Homebrew and MacPorts put programs. An app started from the Finder
/// does not have them on its `PATH`.
#[cfg(target_os = "macos")]
const MAC_DIRS: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"];

impl Git {
    /// The program `configured`, or if that is empty the installed one.
    pub fn locate(configured: &str) -> Option<Self> {
        let configured = configured.trim();
        if !configured.is_empty() {
            let program = host::which(configured.as_ref())?;
            return Some(Self { program });
        }
        #[cfg(target_os = "macos")]
        {
            let own = MAC_DIRS.iter().map(|dir| PathBuf::from(dir).join("git"));
            if let Some(program) = own.into_iter().find(|p| host::is_executable(p)) {
                return Some(Self { program });
            }
        }
        let program = host::which("git".as_ref())?;
        // Without Apple's tools this one only offers to install them, in a
        // window that would come up again and again.
        #[cfg(target_os = "macos")]
        if program == std::path::Path::new("/usr/bin/git") {
            let tools = Command::new("/usr/bin/xcode-select")
                .arg("-p")
                .stdin(Stdio::null())
                .output();
            if !tools.is_ok_and(|out| out.status.success()) {
                return None;
            }
        }
        Some(Self { program })
    }

    pub fn program(&self) -> &std::path::Path {
        &self.program
    }

    /// A git command in `repo` that only looks. It asks nothing, connects to
    /// nothing and does not write, so that a git at work elsewhere is not
    /// disturbed.
    pub(crate) fn look(&self, repo: &Repo) -> Command {
        let mut command = self.command(repo);
        command
            // A plain `git status` writes the index, which would also wake
            // whoever watches it.
            .arg("--no-optional-locks")
            // In a partial clone a missing object is fetched, with a program
            // or an address the repository can name.
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("LC_ALL", "C");
        command
    }

    /// A git command in `repo`. There is no terminal to ask questions in.
    pub(crate) fn command(&self, repo: &Repo) -> Command {
        let mut command = self.command_in(&repo.root);
        // With a broken `.git` it would take a repository further up.
        if let Some(parent) = repo.root.parent() {
            command.env("GIT_CEILING_DIRECTORIES", parent);
        }
        command
    }

    /// The same in a folder that need not be a repository.
    pub(crate) fn command_in(&self, dir: &std::path::Path) -> Command {
        let mut command = Command::new(&self.program);
        command
            .current_dir(dir)
            // A program the repository can name, run by every status.
            .args(["-c", "core.fsmonitor=false"])
            .env("GIT_TERMINAL_PROMPT", "0");
        for name in ELSEWHERE {
            command.env_remove(name);
        }
        #[cfg(target_os = "macos")]
        {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let dirs = std::env::split_paths(&path).chain(MAC_DIRS.iter().map(PathBuf::from));
            if let Ok(path) = std::env::join_paths(dirs) {
                command.env("PATH", path);
            }
        }
        command
    }

    pub(crate) fn output(command: Command) -> io::Result<Output> {
        let mut command = host::command(command, Lifetime::Ours);
        command.stdin(Stdio::null()).output()
    }

    /// Whether the repository's own configuration, or a file that includes,
    /// names filter programs (`filter.*.clean` and others). Filters of the user's own
    /// configuration do not count. Reading the configuration runs nothing.
    fn names_programs(&self, repo: &Repo) -> Result<bool, GitError> {
        let own = self.own_settings(repo, r"^filter\..*\.(clean|smudge|process)$")?;
        Ok(!own.is_empty())
    }

    /// The settings like `pattern` that the repository's own configuration
    /// has, or a file that includes.
    pub(crate) fn own_settings(&self, repo: &Repo, pattern: &str) -> Result<Vec<String>, GitError> {
        let mut command = self.look(repo);
        command.args(["config", "--includes", "--null", "--show-scope"]);
        command.args(["--get-regexp", pattern]);
        let out = Self::output(command)?;
        match out.status.code() {
            Some(0) => Ok(own_keys(&out.stdout)),
            // Nothing found.
            Some(1) => Ok(Vec::new()),
            _ => Err(failed(&out)),
        }
    }

    pub(crate) fn check_trust(&self, repo: &Repo, trusted: bool) -> Result<(), GitError> {
        match !trusted && self.names_programs(repo)? {
            true => Err(GitError::NotTrusted),
            false => Ok(()),
        }
    }

    /// The status of the whole repository. Unless `trusted`, it is
    /// [`GitError::NotTrusted`] if reading it would run programs the
    /// repository names.
    pub fn status(&self, repo: &Repo, trusted: bool) -> Result<Status, GitError> {
        self.check_trust(repo, trusted)?;
        let mut command = self.look(repo);
        command.args([
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--untracked-files=normal",
            "--ignored=matching",
            // Else git runs in each submodule, with its configuration.
            "--ignore-submodules=dirty",
            "--no-renames",
        ]);
        let out = Self::output(command)?;
        if !out.status.success() {
            return Err(failed(&out));
        }
        let mut status = Status::parse(&out.stdout);
        status.activity = repo.activity();
        Ok(status)
    }
}

/// `scope NUL key LF value NUL …`: the keys whose scope is the repository's.
fn own_keys(output: &[u8]) -> Vec<String> {
    let fields: Vec<&[u8]> = output.split(|b| *b == 0).collect();
    let (pairs, _) = fields.as_chunks::<2>();
    pairs
        .iter()
        .filter(|[scope, _]| is_own_scope(scope))
        .map(|[_, setting]| {
            let key = setting.split(|b| *b == b'\n').next().unwrap_or_default();
            String::from_utf8_lossy(key).into_owned()
        })
        .collect()
}

/// A scope git adds later is better not trusted.
pub(crate) fn is_own_scope(scope: &[u8]) -> bool {
    !matches!(scope, b"" | b"system" | b"global" | b"command")
}

pub(crate) fn failed(out: &Output) -> GitError {
    let text = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    if text.contains("safe.directory") {
        GitError::OtherOwner(text)
    } else if text.is_empty() {
        GitError::Failed(format!("git: {}", out.status))
    } else {
        GitError::Failed(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes() {
        assert!(own_keys(b"").is_empty());
        assert!(
            own_keys(b"system\0filter.lfs.clean\ngit-lfs clean\0global\0filter.x.clean\nlocal\0")
                .is_empty()
        );
        assert_eq!(
            own_keys(b"system\0filter.lfs.clean\nx\0local\0filter.e.clean\nsh\0"),
            ["filter.e.clean"]
        );
        assert_eq!(
            own_keys(b"worktree\0filter.e.process\nsh\0"),
            ["filter.e.process"]
        );
    }
}
