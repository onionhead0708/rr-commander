// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Committing what is staged.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
};

use dc_core::host::{self, Lifetime};

use crate::{
    repo::Repo,
    run::{Git, GitError, failed, is_own_scope},
    status::path,
};

/// The last commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Last {
    /// Its short name.
    pub id: String,
    pub message: String,
    /// A branch of a server has it, as far as is known here.
    pub pushed: bool,
}

/// Hooks that committing runs. Seen to with git 2.43; an unknown one that is
/// run is one of a git yet to come.
pub(crate) const COMMIT_HOOKS: &[&str] = &[
    "pre-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "post-rewrite",
    "pre-auto-gc",
    "post-index-change",
    "reference-transaction",
];

/// Settings that name programs committing runs: for signing, for cleaning up
/// after it, and hooks as newer versions of git have them.
pub(crate) const SIGNERS: &str =
    r"gpg\.(.*\.)?program|gpg\.ssh\.defaultkeycommand|gc\.recentobjectshook|hook\..*\.command";

impl Git {
    /// The last commit; `None` before the first one.
    pub fn last(&self, repo: &Repo) -> Result<Option<Last>, GitError> {
        if !self.has_commit(repo)? {
            return Ok(None);
        }
        let mut command = self.look(repo);
        // A signature would be checked by a program of the configuration.
        command.args(["log", "-1", "--no-show-signature", "--encoding=UTF-8"]);
        command.args(["--no-color", "--format=%h%x00%B"]);
        let out = Self::output(command)?;
        if !out.status.success() {
            return Err(failed(&out));
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let (id, message) = text.split_once('\0').unwrap_or((&text, ""));
        let mut command = self.look(repo);
        command.args(["for-each-ref", "--count=1", "--contains=HEAD"]);
        command.arg("refs/remotes");
        let remote = Self::output(command)?;
        Ok(Some(Last {
            id: id.to_owned(),
            message: message.trim_end().to_owned(),
            pushed: !remote.stdout.is_empty(),
        }))
    }

    /// Commits what is staged, or replaces the last commit. The message is
    /// taken as it is, but for spaces at line ends and empty lines around it.
    ///
    /// Hooks are run. Unless `trusted`, it is [`GitError::WouldRun`] if they
    /// or other programs come from the repository. What they print is in the
    /// error if there is one.
    pub fn commit(
        &self,
        repo: &Repo,
        trusted: bool,
        message: &str,
        amend: bool,
    ) -> Result<(), GitError> {
        self.check_trust(repo, trusted)?;
        if !trusted {
            let programs = self.programs(repo, &format!("^({SIGNERS})$"), COMMIT_HOOKS)?;
            if !programs.is_empty() {
                return Err(GitError::WouldRun(programs));
            }
        }
        // Not `look`: what that forbids, hooks would inherit.
        let mut command = self.command(repo);
        // A line with `#` in front is no comment, whatever is configured.
        command.args(["commit", "--quiet", "--cleanup=whitespace", "--file=-"]);
        if amend {
            command.arg("--amend");
        }
        let mut command = host::command(command, Lifetime::Ours);
        command.stdout(Stdio::piped());
        let out = Self::talk(command, message.as_bytes().to_vec())?;
        if out.status.success() {
            return Ok(());
        }
        // Hooks print to one, git to both.
        let text: Vec<String> = [&out.stderr, &out.stdout]
            .into_iter()
            .map(|bytes| plain(&String::from_utf8_lossy(bytes)).trim().to_owned())
            .filter(|text| !text.is_empty())
            .collect();
        Err(match text.is_empty() {
            true => failed(&out),
            false => GitError::Failed(text.join("\n")),
        })
    }

    /// Those of the `hooks` and the settings like `pattern` that are the
    /// repository's own.
    pub(crate) fn programs(
        &self,
        repo: &Repo,
        pattern: &str,
        hooks: &[&str],
    ) -> Result<Vec<String>, GitError> {
        let mut found = self.own_settings(repo, pattern)?;
        if let Some(dir) = self.own_hooks(repo)? {
            let hooks = hooks.iter().filter(|name| is_program(&dir.join(name)));
            for name in hooks {
                if !found.iter().any(|known| known == name) {
                    found.push((*name).to_owned());
                }
            }
        }
        Ok(found)
    }

    /// The folder with the hooks, unless the user has set one of their own.
    fn own_hooks(&self, repo: &Repo) -> Result<Option<PathBuf>, GitError> {
        let mut command = self.look(repo);
        command.args(["config", "--includes", "--null", "--show-scope"]);
        command.args(["--get", "core.hooksPath"]);
        let set = Self::output(command)?;
        let mut command = self.look(repo);
        command.args(["rev-parse", "--git-path", "hooks"]);
        let out = Self::output(command)?;
        if !out.status.success() {
            return Err(failed(&out));
        }
        let Some(dir) = path(out.stdout.trim_ascii_end()) else {
            return Err(GitError::Failed(
                "the folder of the hooks is unknown".into(),
            ));
        };
        let dir = repo.root.join(dir);
        let scope = set.stdout.split(|b| *b == 0).next().unwrap_or_default();
        let by_user = set.status.success() && !is_own_scope(scope);
        // The user's can still be a folder in every repository.
        Ok((!by_user || dir.starts_with(&repo.root)).then_some(dir))
    }
}

fn is_program(file: &Path) -> bool {
    // On Windows git runs it whatever it is.
    fs::metadata(file).is_ok_and(|meta| meta.is_file())
        && (cfg!(windows) || host::is_executable(file))
}

/// `text` without colours and the like.
pub(crate) fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => {
                if chars.next() == Some('[') {
                    chars.by_ref().find(|c| ('@'..='~').contains(c));
                }
            }
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

impl Repo {
    /// The message git has ready for a merge and the like, without its
    /// comments.
    pub fn prepared_message(&self) -> Option<String> {
        let text = ["MERGE_MSG", "SQUASH_MSG"]
            .iter()
            .find_map(|name| fs::read(self.git_dir.join(name)).ok())?;
        let text = String::from_utf8_lossy(&text);
        let lines: Vec<&str> = text.lines().filter(|line| !line.starts_with('#')).collect();
        let text = lines.join("\n").trim().to_owned();
        (!text.is_empty()).then_some(text)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn colours_are_taken_out() {
        assert_eq!(
            super::plain("\x1b[1;31mbad\x1b[0m line\r\nü"),
            "bad line\nü"
        );
        assert_eq!(super::plain("end\x1b["), "end");
        assert_eq!(super::plain("end\x1b"), "end");
    }
}
