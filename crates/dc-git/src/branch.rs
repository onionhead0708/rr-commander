// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Listing branches and switching to them.

use std::collections::HashMap;

use crate::{
    remote::{CONNECTORS, WRITERS, never},
    repo::Repo,
    run::{Git, GitError, failed},
    talk::Talk,
};

const SWITCH_HOOKS: &[&str] = &[
    "post-checkout",
    "post-index-change",
    "reference-transaction",
];

/// What to switch to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Switch {
    /// A branch of this repository.
    To(String),
    /// A branch only a server has: `origin/topic`. It gets one here that
    /// follows it.
    From { remote: String, name: String },
    /// A new one, from the current commit.
    New(String),
}

impl Switch {
    /// The branch's name here.
    pub fn name(&self) -> &str {
        match self {
            Self::To(name) | Self::From { name, .. } | Self::New(name) => name,
        }
    }
}

impl Git {
    /// The branches one can switch to, the last used ones first, those of
    /// servers last.
    pub fn branches(&self, repo: &Repo) -> Result<Vec<Switch>, GitError> {
        let mut command = self.look(repo);
        command.args(["for-each-ref", "--sort=-committerdate"]);
        command.args(["--format=%(HEAD)%00%(symref)%00%(refname)"]);
        command.args(["refs/heads", "refs/remotes"]);
        let out = Self::output(command)?;
        if !out.status.success() {
            return Err(failed(&out));
        }
        let remotes = self.remotes(repo)?;
        let (mut here, mut there) = (Vec::new(), Vec::new());
        let mut known = Vec::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut fields = line.splitn(3, '\0');
            let (Some(head), Some(link), Some(name)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            if let Some(name) = name.strip_prefix("refs/heads/") {
                known.push(name.to_owned());
                if head != "*" {
                    here.push(name.to_owned());
                }
            } else if let Some(name) = name.strip_prefix("refs/remotes/")
                // `origin/HEAD`
                && link.is_empty()
                // The name of a server can have a `/` too.
                && let Some(from) = remotes.iter().find_map(|remote| {
                    let name = name.strip_prefix(remote.as_str())?.strip_prefix('/')?;
                    Some(Switch::From {
                        remote: remote.clone(),
                        name: name.to_owned(),
                    })
                })
            {
                there.push(from);
            }
        }
        let used = self.last_used(repo)?;
        here.sort_by_key(|name| used.get(name).copied().unwrap_or(usize::MAX));
        there.retain(|branch| !known.iter().any(|name| name == branch.name()));
        Ok(here.into_iter().map(Switch::To).chain(there).collect())
    }

    /// The place of each branch among those switched to lately.
    fn last_used(&self, repo: &Repo) -> Result<HashMap<String, usize>, GitError> {
        let mut command = self.look(repo);
        command.args(["reflog", "show", "--no-show-signature", "--no-color"]);
        command.args(["--format=%gs", "-n", "500", "HEAD", "--"]);
        // There may be none.
        let out = Self::output(command)?;
        let mut places = HashMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            // "checkout: moving from main to topic"
            if let Some(names) = line.strip_prefix("checkout: moving from ")
                && let Some((from, to)) = names.split_once(" to ")
            {
                for name in [to, from] {
                    let next = places.len();
                    places.entry(name.to_owned()).or_insert(next);
                }
            }
        }
        Ok(places)
    }

    /// Switches. Changes go along, or git refuses; nothing is overwritten.
    pub fn switch(
        &self,
        repo: &Repo,
        trusted: bool,
        to: &Switch,
        talk: &mut Talk<'_>,
    ) -> Result<(), GitError> {
        self.check_idle(repo)?;
        // Those that connect are for files missing in a partial clone.
        let settings = format!("{CONNECTORS}|{WRITERS}|{}", crate::commit::SIGNERS);
        self.ask_first(repo, trusted, &settings, &[SWITCH_HOOKS], None)?;
        if !matches!(to, Switch::New(_)) && self.would_lose_commits(repo)? {
            return Err(GitError::Loose);
        }
        let mut command = self.quiet_editor(repo);
        command.args(["switch", "--progress"]);
        match to {
            Switch::To(name) => command.args(["--no-guess", "--", name]),
            Switch::From { remote, name } => {
                command.args(["--track", "-c", name]);
                command.arg(format!("refs/remotes/{remote}/{name}"))
            }
            Switch::New(name) => {
                if name.starts_with('-') {
                    return Err(GitError::Local(format!("'{name}' is not a branch name")));
                }
                command.args(["--no-track", "-c", name])
            }
        };
        // Not to be stopped halfway.
        let said = Self::follow(command, &mut never(talk))?;
        match said.success {
            true => Ok(()),
            false => Err(GitError::Local(said.error().to_string())),
        }
    }

    /// Whether the current commit is on no branch at all: only its number
    /// would lead back to it.
    fn would_lose_commits(&self, repo: &Repo) -> Result<bool, GitError> {
        let mut command = self.look(repo);
        command.args(["symbolic-ref", "--quiet", "HEAD"]);
        if Self::output(command)?.status.success() {
            return Ok(false);
        }
        let mut command = self.look(repo);
        command.args(["for-each-ref", "--count=1", "--contains=HEAD"]);
        let out = Self::output(command)?;
        match out.status.success() {
            true => Ok(out.stdout.is_empty()),
            false => Err(failed(&out)),
        }
    }
}
