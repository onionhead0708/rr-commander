// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! git's stash: changes put aside, to be brought back later.

use std::{
    collections::{BTreeSet, HashSet},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use crate::{
    actions::Kind,
    remote::{CONNECTORS, WRITERS, never},
    repo::Repo,
    run::{Git, GitError, failed},
    status::path,
    talk::Talk,
};

const STASH_HOOKS: &[&str] = &["post-index-change", "reference-transaction"];

/// An entry of the stash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stashed {
    /// Its commit. Its place in the list changes when others come and go.
    id: String,
    pub time: SystemTime,
    /// `On main: message`
    pub text: String,
}

/// How bringing one back ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    Done,
    /// The files are back, but what was staged is not staged any more.
    Unstaged,
    /// The user has to solve them. The entry is still there.
    Conflicts,
}

impl Git {
    /// The entries, the newest first.
    pub fn stashes(&self, repo: &Repo) -> Result<Vec<Stashed>, GitError> {
        let mut command = self.look(repo);
        command.args(["stash", "list", "--no-show-signature", "--no-color"]);
        command.arg("--format=%H%x00%ct%x00%gs");
        let out = Self::output(command)?;
        if !out.status.success() {
            return Err(failed(&out));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let entry = |line: &str| {
            let mut fields = line.splitn(3, '\0');
            let id = fields.next()?.to_owned();
            let time = Duration::from_secs(fields.next()?.parse().ok()?);
            Some(Stashed {
                id,
                time: SystemTime::UNIX_EPOCH + time,
                text: fields.next()?.to_owned(),
            })
        };
        Ok(text.lines().filter_map(entry).collect())
    }

    /// The files in an entry, from the root.
    pub fn stashed_files(&self, repo: &Repo, entry: &Stashed) -> Result<Vec<PathBuf>, GitError> {
        let mut files = self.stashed_changes(repo, entry)?;
        files.extend(self.stashed_new(repo, entry)?);
        Ok(files.into_iter().collect())
    }

    /// Puts all changes aside, staged ones too, and with `new` also the files
    /// git does not know. The files are then as in the last commit.
    pub fn stash(
        &self,
        repo: &Repo,
        trusted: bool,
        message: &str,
        new: bool,
        talk: &mut Talk<'_>,
    ) -> Result<(), GitError> {
        // git would forget that it was in the middle of a merge.
        self.check_idle(repo)?;
        self.may_stash(repo, trusted)?;
        let before = self.tip(repo)?;
        let mut command = self.quiet_editor(repo);
        command.args(["stash", "push"]);
        if new {
            command.arg("--include-untracked");
        }
        if !message.is_empty() {
            command.arg(format!("--message={message}"));
        }
        // Not to be stopped halfway.
        let said = Self::follow(command, &mut never(talk))?;
        if !said.success {
            return Err(GitError::Local(said.error().to_string()));
        }
        match self.tip(repo)? == before {
            true => Err(GitError::NoChanges),
            false => Ok(()),
        }
    }

    /// Brings an entry back, and with `remove` takes it off the list if that
    /// went well. [`GitError::InTheWay`] before anything is written if it
    /// has files that are changed here.
    pub fn unstash(
        &self,
        repo: &Repo,
        trusted: bool,
        entry: &Stashed,
        remove: bool,
        talk: &mut Talk<'_>,
    ) -> Result<Applied, GitError> {
        self.check_idle(repo)?;
        self.may_stash(repo, trusted)?;
        // git finds this out when a part of the files is back already.
        let in_the_way = self.in_the_way(repo, trusted, entry)?;
        if !in_the_way.is_empty() {
            return Err(GitError::InTheWay(in_the_way));
        }
        let id = &entry.id;
        let staged = !self
            .differences(repo, &format!("{id}^1"), &format!("{id}^2"))?
            .is_empty();
        let mut apply = |index: bool| {
            let mut command = self.quiet_editor(repo);
            command.args(["stash", "apply", "--quiet"]);
            if index {
                command.arg("--index");
            }
            command.arg(id);
            Self::follow(command, &mut never(talk))
        };
        let mut end = Applied::Done;
        let mut said = apply(staged)?;
        if !said.success && staged && !self.has_conflicts(repo)? {
            // What was staged does not fit the files as they are now. git
            // has not written anything then.
            end = Applied::Unstaged;
            said = apply(false)?;
        }
        if !said.success {
            return match self.has_conflicts(repo)? {
                true => Ok(Applied::Conflicts),
                false => Err(GitError::Local(said.error().to_string())),
            };
        }
        if remove {
            self.drop_stashed(repo, trusted, entry)?;
        }
        Ok(end)
    }

    /// Takes an entry off the list, for good.
    pub fn drop_stashed(
        &self,
        repo: &Repo,
        trusted: bool,
        entry: &Stashed,
    ) -> Result<(), GitError> {
        self.may_stash(repo, trusted)?;
        // git wants its place, not its name.
        let entries = self.stashes(repo)?;
        let place = entries.iter().position(|other| other.id == entry.id);
        let place = place.ok_or(GitError::NotStashed)?;
        let mut command = self.command(repo);
        command.args(["stash", "drop", "--quiet"]);
        command.arg(format!("stash@{{{place}}}"));
        let out = Self::output(command)?;
        match out.status.success() {
            true => Ok(()),
            false => Err(failed(&out)),
        }
    }

    /// The newest entry.
    pub fn last_stashed(&self, repo: &Repo) -> Result<Option<Stashed>, GitError> {
        Ok(self.stashes(repo)?.into_iter().next())
    }

    // --- helpers ------------------------------------------------------------

    fn may_stash(&self, repo: &Repo, trusted: bool) -> Result<(), GitError> {
        let settings = format!("{CONNECTORS}|{WRITERS}");
        self.ask_first(repo, trusted, &settings, &[STASH_HOOKS], None)
    }

    fn tip(&self, repo: &Repo) -> Result<Option<String>, GitError> {
        self.commit_id(repo, "refs/stash")
    }

    fn commit_id(&self, repo: &Repo, name: &str) -> Result<Option<String>, GitError> {
        let mut command = self.look(repo);
        command.args(["rev-parse", "--verify", "--quiet"]);
        command.arg(format!("{name}^{{commit}}"));
        let out = Self::output(command)?;
        let id = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        Ok((out.status.success() && !id.is_empty()).then_some(id))
    }

    fn names(&self, command: std::process::Command) -> Result<BTreeSet<PathBuf>, GitError> {
        let out = Self::output(command)?;
        if !out.status.success() {
            return Err(failed(&out));
        }
        let names = out
            .stdout
            .split(|b| *b == 0)
            .filter(|name| !name.is_empty());
        Ok(names.filter_map(path).collect())
    }

    fn differences(
        &self,
        repo: &Repo,
        old: &str,
        new: &str,
    ) -> Result<BTreeSet<PathBuf>, GitError> {
        let mut command = self.look(repo);
        command.args(["diff-tree", "-r", "-z", "--name-only", "--no-renames"]);
        command.args(["--no-ext-diff", "--no-textconv", old, new, "--"]);
        self.names(command)
    }

    /// The files git knew. Those changed back after they were staged are
    /// only in what was staged.
    fn stashed_changes(&self, repo: &Repo, entry: &Stashed) -> Result<BTreeSet<PathBuf>, GitError> {
        let id = &entry.id;
        if self.commit_id(repo, id)?.is_none() {
            return Err(GitError::NotStashed);
        }
        let base = format!("{id}^1");
        let mut files = self.differences(repo, &base, id)?;
        files.extend(self.differences(repo, &base, &format!("{id}^2"))?);
        Ok(files)
    }

    /// The files git did not know.
    fn stashed_new(&self, repo: &Repo, entry: &Stashed) -> Result<BTreeSet<PathBuf>, GitError> {
        let Some(new) = self.commit_id(repo, &format!("{}^3", entry.id))? else {
            return Ok(BTreeSet::new());
        };
        let mut command = self.look(repo);
        command.args(["ls-tree", "-r", "-z", "--name-only", "--full-tree", &new]);
        self.names(command)
    }

    /// The files here that the entry would have to write over.
    fn in_the_way(
        &self,
        repo: &Repo,
        trusted: bool,
        entry: &Stashed,
    ) -> Result<Vec<PathBuf>, GitError> {
        let changes = self.changes(repo, trusted, &[PathBuf::new()])?;
        // Ignored ones too: git would write over them without a word.
        let changed: HashSet<&Path> = changes
            .iter()
            .filter(|change| change.kind != Kind::Repository)
            .map(|change| change.path.as_path())
            .collect();
        let mut found: BTreeSet<PathBuf> = self
            .stashed_changes(repo, entry)?
            .into_iter()
            .filter(|file| file.ancestors().any(|p| changed.contains(p)))
            .collect();
        for file in self.stashed_new(repo, entry)? {
            let there = |file: &Path| repo.root.join(file).symlink_metadata().ok();
            let folders = file.ancestors().skip(1);
            let blocked = folders
                .filter(|folder| !folder.as_os_str().is_empty())
                .any(|folder| there(folder).is_some_and(|about| !about.is_dir()));
            if blocked || there(&file).is_some() {
                found.insert(file);
            }
        }
        Ok(found.into_iter().collect())
    }
}
