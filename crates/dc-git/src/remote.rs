// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Fetching, pulling and pushing, and finishing what a pull left open.
//!
//! Nothing here overwrites commits of a server: branches are named in full
//! and without the `+` that would force it.

use std::path::Path;

use crate::{
    commit::{COMMIT_HOOKS, SIGNERS},
    repo::{Activity, Repo},
    run::{Git, GitError, failed},
    talk::Talk,
};

/// Settings that name programs connecting to a server runs, or that allow
/// addresses that are programs (`ext::`). `core.alternateRefsCommand` is run
/// by a fetch if the repository borrows from another one.
pub(crate) const CONNECTORS: &str = r"core\.(sshcommand|gitproxy|askpass|alternaterefscommand)|credential\.(.*\.)?helper|remote\..*\.(uploadpack|receivepack|vcs)|protocol\.(.*\.)?allow";
/// Those that writing the files of a merge runs.
pub(crate) const WRITERS: &str = r"filter\..*\.(clean|smudge|process)|merge\..*\.driver";

const FETCH_HOOKS: &[&str] = &["reference-transaction", "pre-auto-gc"];
const PUSH_HOOKS: &[&str] = &["pre-push", "reference-transaction"];
/// For merging and rebasing, besides [`COMMIT_HOOKS`].
const MERGE_HOOKS: &[&str] = &[
    "post-merge",
    "pre-merge-commit",
    "pre-rebase",
    "post-checkout",
    "applypatch-msg",
    "pre-applypatch",
    "post-applypatch",
];

/// The server's branch that the current one follows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upstream {
    /// The name of the server; `.` for a branch of this repository.
    remote: String,
    /// The branch there, in full.
    there: String,
    /// What is known of it here, in full.
    here: String,
}

impl Upstream {
    /// `origin/main`
    pub fn name(&self) -> &str {
        let name = self.here.strip_prefix("refs/remotes/");
        name.or_else(|| self.here.strip_prefix("refs/heads/"))
            .unwrap_or(&self.here)
    }

    pub fn remote(&self) -> &str {
        &self.remote
    }
}

/// How a pull ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pulled {
    /// There was nothing new; this many commits are only here.
    Nothing { ahead: u32 },
    /// This many commits were added.
    Forward { commits: u32 },
    /// Both have new commits. Nothing was changed yet.
    Diverged {
        ahead: u32,
        behind: u32,
        upstream: Upstream,
    },
}

/// How to bring two lines of commits together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Join {
    Merge,
    Rebase,
}

/// How that ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Joined {
    Done,
    /// The user has to solve them, and then to go on.
    Conflicts,
}

/// Where a push goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Destination {
    pub remote: String,
    /// The branch here, without `refs/heads/`.
    pub branch: String,
    /// The branch there, in full.
    there: String,
    /// The branch follows that one from now on.
    pub follow: bool,
}

impl Destination {
    /// `origin/main`
    pub fn name(&self) -> String {
        let there = self.there.strip_prefix("refs/heads/");
        format!("{}/{}", self.remote, there.unwrap_or(&self.there))
    }

    /// The arguments for git.
    pub fn args(&self) -> Vec<String> {
        let mut args = vec!["push".to_owned()];
        if self.follow {
            args.push("--set-upstream".into());
        }
        args.push(self.remote.clone());
        args.push(format!("refs/heads/{}:{}", self.branch, self.there));
        args
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Push {
    To(Destination),
    /// The server has no branch for this one yet: one of these.
    New(Vec<Destination>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pushed {
    Done,
    /// The server had it all.
    Nothing,
}

/// What git has kept about the current branch.
pub(crate) struct Branch {
    name: String,
    pub upstream: Option<Upstream>,
    push_remote: String,
    push_there: String,
}

impl Git {
    /// Gets what is new from the server, and changes no file or branch here.
    pub fn fetch(&self, repo: &Repo, trusted: bool, talk: &mut Talk<'_>) -> Result<(), GitError> {
        // The one of the current branch, or git's own choice.
        let upstream = self.branch(repo).ok().and_then(|branch| branch.upstream);
        let remote = match upstream.filter(|upstream| upstream.remote != ".") {
            Some(upstream) => Some(upstream.remote),
            None if self.remotes(repo)?.is_empty() => return Err(GitError::NoRemote),
            None => None,
        };
        self.fetch_from(repo, trusted, remote.as_deref(), talk)
    }

    fn fetch_from(
        &self,
        repo: &Repo,
        trusted: bool,
        remote: Option<&str>,
        talk: &mut Talk<'_>,
    ) -> Result<(), GitError> {
        let settings = format!("{CONNECTORS}|{SIGNERS}");
        self.ask_first(repo, trusted, &settings, &[FETCH_HOOKS], None)?;
        let mut command = self.command(repo);
        // Submodules have a configuration of their own.
        command.args(["fetch", "--progress", "--no-recurse-submodules"]);
        command.args(remote.map(|remote| ["--", remote]).into_iter().flatten());
        let said = Self::follow(command, talk)?;
        said.success.then_some(()).ok_or_else(|| said.error())
    }

    /// Fetches, and adds the new commits if that is all there is to do.
    pub fn pull(
        &self,
        repo: &Repo,
        trusted: bool,
        talk: &mut Talk<'_>,
    ) -> Result<Pulled, GitError> {
        self.check_idle(repo)?;
        let branch = self.branch(repo)?;
        let Some(upstream) = branch.upstream else {
            return Err(GitError::NoUpstream(branch.name));
        };
        // Before the fetch, so that there is one question and not two.
        self.may_join(repo, trusted)?;
        if upstream.remote != "." {
            self.fetch_from(repo, trusted, Some(&upstream.remote), talk)?;
        }
        let mut command = self.look(repo);
        command.args(["rev-list", "--left-right", "--count"]);
        command.arg(format!("HEAD...{}", upstream.here)).arg("--");
        let out = Self::output(command)?;
        if !out.status.success() {
            return Err(GitError::Gone(upstream.name().to_owned()));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut counts = text.split_whitespace().map_while(|n| n.parse().ok());
        let (Some(ahead), Some(behind)) = (counts.next(), counts.next()) else {
            return Err(GitError::Failed(text.into_owned()));
        };
        match (ahead, behind) {
            (ahead, 0) => Ok(Pulled::Nothing { ahead }),
            (0, commits) => {
                let mut command = self.quiet_editor(repo);
                command.args(["merge", "--no-stat", "--ff-only", &upstream.here]);
                // Not to be stopped halfway.
                let said = Self::follow(command, &mut never(talk))?;
                match said.success {
                    true => Ok(Pulled::Forward { commits }),
                    false => Err(GitError::Local(said.error().to_string())),
                }
            }
            (ahead, behind) => Ok(Pulled::Diverged {
                ahead,
                behind,
                upstream,
            }),
        }
    }

    /// Joins the current branch with the commits of `upstream` known here.
    pub fn join(
        &self,
        repo: &Repo,
        trusted: bool,
        upstream: &Upstream,
        how: Join,
        talk: &mut Talk<'_>,
    ) -> Result<Joined, GitError> {
        self.check_idle(repo)?;
        self.may_join(repo, trusted)?;
        let mut command = self.quiet_editor(repo);
        match how {
            // `--ff` for a configuration that allows nothing else than that.
            Join::Merge => command.args(["merge", "--no-stat", "--no-edit", "--ff"]),
            Join::Rebase => command.args(["rebase", "--no-stat"]),
        };
        command.arg(&upstream.here);
        self.joined(repo, command, talk)
    }

    /// Goes on with a rebase and the like, after its conflicts are solved.
    pub fn go_on(
        &self,
        repo: &Repo,
        trusted: bool,
        talk: &mut Talk<'_>,
    ) -> Result<Joined, GitError> {
        let command = match repo.activity() {
            Some(Activity::Merge) => "merge",
            Some(Activity::Rebase) => "rebase",
            Some(Activity::CherryPick) => "cherry-pick",
            Some(Activity::Revert) => "revert",
            _ => return Err(GitError::NothingOpen),
        };
        if self.has_conflicts(repo)? {
            return Ok(Joined::Conflicts);
        }
        self.may_join(repo, trusted)?;
        let mut git = self.quiet_editor(repo);
        git.args([command, "--continue"]);
        self.joined(repo, git, talk)
    }

    /// Goes back to before a merge, rebase and the like began.
    pub fn abort(&self, repo: &Repo, trusted: bool, talk: &mut Talk<'_>) -> Result<(), GitError> {
        let command = match repo.activity() {
            Some(Activity::Merge) => "merge",
            Some(Activity::Rebase) => "rebase",
            Some(Activity::CherryPick) => "cherry-pick",
            Some(Activity::Revert) => "revert",
            _ => return Err(GitError::NothingOpen),
        };
        self.may_join(repo, trusted)?;
        let mut git = self.quiet_editor(repo);
        git.args([command, "--abort"]);
        let said = Self::follow(git, &mut never(talk))?;
        match said.success {
            true => Ok(()),
            false => Err(GitError::Local(said.error().to_string())),
        }
    }

    /// Where the current branch would be pushed to.
    pub fn destination(&self, repo: &Repo) -> Result<Push, GitError> {
        self.check_idle(repo)?;
        if !self.has_commit(repo)? {
            return Err(GitError::NoCommit);
        }
        let branch = self.branch(repo)?;
        let same = format!("refs/heads/{}", branch.name);
        let to = |remote: &str, there: &str, follow| Destination {
            remote: remote.to_owned(),
            branch: branch.name.clone(),
            there: there.to_owned(),
            follow,
        };
        // Set by `remote.*.push`.
        if !branch.push_there.is_empty() {
            return Ok(Push::To(to(&branch.push_remote, &branch.push_there, false)));
        }
        let upstream = branch.upstream.as_ref().filter(|u| u.remote != ".");
        if let Some(upstream) = upstream {
            if !branch.push_remote.is_empty() && branch.push_remote != upstream.remote {
                // Gets from one, and gives to another.
                return Ok(Push::To(to(&branch.push_remote, &same, false)));
            }
            // A branch made from `origin/main` follows that one, which is not
            // where its commits should go, unless the user says so.
            let wanted = self.setting(repo, "push.default")?;
            let any = matches!(wanted.as_deref(), Some("upstream" | "tracking"));
            if upstream.there == same || any {
                return Ok(Push::To(to(&upstream.remote, &upstream.there, false)));
            }
            return Ok(Push::New(vec![to(&upstream.remote, &same, true)]));
        }
        let mut remotes = self.remotes(repo)?;
        let first = self
            .setting(repo, "remote.pushDefault")?
            .unwrap_or_else(|| "origin".into());
        remotes.sort_by_key(|remote| *remote != first);
        match remotes.is_empty() {
            true => Err(GitError::NoRemote),
            false => Ok(Push::New(
                remotes.iter().map(|r| to(r, &same, true)).collect(),
            )),
        }
    }

    /// [`GitError::Behind`] if the server has commits we do not have.
    pub fn push(
        &self,
        repo: &Repo,
        trusted: bool,
        to: &Destination,
        talk: &mut Talk<'_>,
    ) -> Result<Pushed, GitError> {
        let settings = format!("{CONNECTORS}|{SIGNERS}");
        let hooks = &[PUSH_HOOKS];
        self.ask_first(repo, trusted, &settings, hooks, Some(&to.remote))?;
        let mut command = self.command(repo);
        let args = to.args();
        command.arg(&args[0]);
        command.args(["--progress", "--porcelain", "--recurse-submodules=no"]);
        command.args(&args[1..]);
        let said = Self::follow(command, talk)?;
        // "FLAG\tFROM:TO\tSUMMARY"
        let line = said
            .out
            .lines()
            .find(|line| line.chars().nth(1) == Some('\t'));
        if said.success {
            return Ok(match line.is_some_and(|line| line.starts_with('=')) {
                true => Pushed::Nothing,
                false => Pushed::Done,
            });
        }
        let summary = line.and_then(|line| line.rsplit('\t').next());
        match summary {
            Some(
                "[rejected] (fetch first)"
                | "[rejected] (non-fast-forward)"
                | "[rejected] (needs force)",
            ) => Err(GitError::Behind(to.name())),
            Some(summary) => Err(GitError::Failed(format!("{summary}\n{}", said.err.trim()))),
            None => Err(said.error()),
        }
    }

    /// Clones `address` into the new folder `name` in `dir`. If it is stopped,
    /// nothing is left of it.
    pub fn clone_to(
        &self,
        dir: &Path,
        address: &str,
        name: &str,
        talk: &mut Talk<'_>,
    ) -> Result<(), GitError> {
        let folder = dir.join(name);
        // Else we could not tell what is ours when it is stopped.
        if folder.symlink_metadata().is_ok() {
            return Err(GitError::Local(format!(
                "{} exists already",
                folder.display()
            )));
        }
        let mut command = self.command_in(dir);
        command.args(["clone", "--progress", "--no-recurse-submodules"]);
        command.args(["--", address, name]);
        let said = Self::follow(command, talk);
        if matches!(said, Err(GitError::Stopped)) {
            // git does that itself if it is not killed.
            let _ = std::fs::remove_dir_all(&folder);
        }
        let said = said?;
        said.success.then_some(()).ok_or_else(|| said.error())
    }

    // --- helpers ------------------------------------------------------------

    pub(crate) fn check_idle(&self, repo: &Repo) -> Result<(), GitError> {
        match repo.activity() {
            // Bisecting has no branch, which is said then.
            None | Some(Activity::Bisect) => Ok(()),
            Some(activity) => Err(GitError::Unfinished(activity)),
        }
    }

    fn may_join(&self, repo: &Repo, trusted: bool) -> Result<(), GitError> {
        let settings = format!("{CONNECTORS}|{SIGNERS}|{WRITERS}");
        let hooks = &[FETCH_HOOKS, COMMIT_HOOKS, MERGE_HOOKS];
        self.ask_first(repo, trusted, &settings, hooks, None)
    }

    /// [`GitError::WouldRun`] unless `trusted`, if the repository brings
    /// programs along, or is to be pushed to a folder, which can have hooks.
    pub(crate) fn ask_first(
        &self,
        repo: &Repo,
        trusted: bool,
        settings: &str,
        hooks: &[&[&str]],
        push_to: Option<&str>,
    ) -> Result<(), GitError> {
        if trusted {
            return Ok(());
        }
        let mut found = self.programs(repo, &format!("^({settings})$"), &hooks.concat())?;
        if let Some(remote) = push_to {
            let mut command = self.look(repo);
            command.args(["remote", "get-url", "--push", "--all", "--", remote]);
            let out = Self::output(command)?;
            let text = match out.status.success() {
                true => String::from_utf8_lossy(&out.stdout).into_owned(),
                // An address in place of a name.
                false => remote.to_owned(),
            };
            let folders = text.lines().filter(|url| is_folder(url));
            found.extend(folders.map(|url| format!("hooks in {url}")));
        }
        match found.is_empty() {
            true => Ok(()),
            false => Err(GitError::WouldRun(found)),
        }
    }

    /// For commands that would open an editor for a message.
    pub(crate) fn quiet_editor(&self, repo: &Repo) -> std::process::Command {
        let mut command = self.command(repo);
        command
            .args(["-c", "submodule.recurse=false"])
            // git knows this one, and runs nothing.
            .env("GIT_EDITOR", ":")
            .env("GIT_SEQUENCE_EDITOR", ":");
        command
    }

    fn joined(
        &self,
        repo: &Repo,
        command: std::process::Command,
        talk: &mut Talk<'_>,
    ) -> Result<Joined, GitError> {
        let said = Self::follow(command, &mut never(talk))?;
        if said.success {
            return Ok(Joined::Done);
        }
        match self.has_conflicts(repo)? {
            true => Ok(Joined::Conflicts),
            false => Err(GitError::Local(said.error().to_string())),
        }
    }

    pub(crate) fn has_conflicts(&self, repo: &Repo) -> Result<bool, GitError> {
        let mut command = self.look(repo);
        command.args(["ls-files", "--unmerged", "-z"]);
        let out = Self::output(command)?;
        match out.status.success() {
            true => Ok(!out.stdout.is_empty()),
            false => Err(failed(&out)),
        }
    }

    pub(crate) fn remotes(&self, repo: &Repo) -> Result<Vec<String>, GitError> {
        let mut command = self.look(repo);
        command.arg("remote");
        let out = Self::output(command)?;
        if !out.status.success() {
            return Err(failed(&out));
        }
        let names = String::from_utf8_lossy(&out.stdout);
        // Not one that git would take for an option.
        let names = names.lines().filter(|name| !name.starts_with('-'));
        Ok(names.map(str::to_owned).collect())
    }

    fn setting(&self, repo: &Repo, name: &str) -> Result<Option<String>, GitError> {
        let mut command = self.look(repo);
        command.args(["config", "--get", name]);
        let out = Self::output(command)?;
        let value = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        Ok((out.status.success() && !value.is_empty()).then_some(value))
    }

    pub(crate) fn branch(&self, repo: &Repo) -> Result<Branch, GitError> {
        let mut command = self.look(repo);
        command.args(["symbolic-ref", "--quiet", "HEAD"]);
        let out = Self::output(command)?;
        let full = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let Some(name) = full.strip_prefix("refs/heads/") else {
            return Err(GitError::NoBranch);
        };
        let mut command = self.look(repo);
        command.args([
            "for-each-ref",
            "--format=%(upstream)%00%(upstream:remotename)%00%(upstream:remoteref)\
             %00%(push:remotename)%00%(push:remoteref)",
        ]);
        command.arg(&full);
        let out = Self::output(command)?;
        if !out.status.success() {
            return Err(failed(&out));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        // Nothing before the first commit.
        let mut fields = text.trim_end_matches('\n').split('\0').map(str::to_owned);
        let mut next = || {
            let field = fields.next().unwrap_or_default();
            // Not one that git would take for an option.
            if field.starts_with('-') {
                String::new()
            } else {
                field
            }
        };
        let (here, remote, there) = (next(), next(), next());
        let whole = !here.is_empty() && !remote.is_empty() && !there.is_empty();
        Ok(Branch {
            name: name.to_owned(),
            upstream: whole.then_some(Upstream {
                remote,
                there,
                here,
            }),
            push_remote: next(),
            push_there: next(),
        })
    }
}

/// `talk` for what must not be stopped halfway.
pub(crate) fn never<'a>(talk: &'a mut Talk<'_>) -> Talk<'a> {
    Talk {
        stopped: &|| false,
        said: &mut *talk.said,
    }
}

/// Whether git takes `url` for a folder of this computer, as in its
/// `url_is_local_not_ssh`.
fn is_folder(url: &str) -> bool {
    if let Some((scheme, _)) = url.split_once("://") {
        return scheme.eq_ignore_ascii_case("file");
    }
    if cfg!(windows) && Path::new(url).is_absolute() {
        return true;
    }
    match (url.find(':'), url.find('/')) {
        (None, _) => true,
        (Some(colon), Some(slash)) => slash < colon,
        (Some(_), None) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::is_folder;

    #[test]
    fn folders_and_servers() {
        for url in ["/srv/x", "../x", "x", "./a:b", "file:///srv/x"] {
            assert!(is_folder(url), "{url}");
        }
        for url in ["https://host/x", "ssh://host/x", "git@host:x/y", "host:x"] {
            assert!(!is_folder(url), "{url}");
        }
        assert_eq!(is_folder(r"C:\x"), cfg!(windows));
    }
}
