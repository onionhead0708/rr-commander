// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The commits that changed a file.

use std::{
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, SystemTime},
};

use dc_core::host::{self, Lifetime};

use crate::{
    blob::git_name,
    repo::Repo,
    run::{Git, GitError},
    status::path,
};

/// A commit that changed a file. Paths are from the repository's root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    /// The commit's full number, and that of the one before it.
    pub id: String,
    pub parent: Option<String>,
    pub author: String,
    pub time: Option<SystemTime>,
    /// The first line of the message.
    pub subject: String,
    /// What the file was called then; `None` if the commit deleted it.
    pub path: Option<PathBuf>,
    /// What it was called before; `None` if the commit made it.
    pub before: Option<PathBuf>,
}

impl Git {
    /// Goes through the commits that changed `file`, the newest first, from
    /// the commit `from` on, and also before the file was renamed. Merges are
    /// left out, as in `git log`. Stops when `found` returns false.
    pub fn history(
        &self,
        repo: &Repo,
        from: Option<&str>,
        file: &Path,
        found: &mut dyn FnMut(Revision) -> bool,
    ) -> Result<(), GitError> {
        let mut file = file.to_owned();
        let from = match from {
            Some(from) => from,
            None if !self.has_commit(repo)? => return Ok(()),
            None => {
                // A new name that is staged is in no commit yet.
                let renames = self.renames(repo)?;
                if let Some((old, _)) = renames.into_iter().find(|(_, new)| *new == file) {
                    file = old;
                }
                "HEAD"
            }
        };
        let mut command = self.look(repo);
        command.env("GIT_LITERAL_PATHSPECS", "1");
        command.args(["log", "--follow", "--raw", "--root", "-M", "-z"]);
        // Checking signatures would run a program.
        command.args(["--no-abbrev", "--no-color", "--no-show-signature"]);
        command.arg("--format=%x01%H%x00%P%x00%an%x00%ct%x00%s");
        command.args([from, "--"]).arg(git_name(&file));
        let mut command = host::command(command, Lifetime::Ours);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn()?;
        let read = match child.stdout.take() {
            Some(out) => parse(BufReader::new(out), found),
            None => Err(io::ErrorKind::BrokenPipe.into()),
        };
        if !matches!(read, Ok(true)) {
            let _ = child.kill();
        }
        let status = child.wait()?;
        match read? && !status.success() {
            true => Err(GitError::Failed(format!("git log: {status}"))),
            false => Ok(()),
        }
    }
}

/// Reads what git prints. Whether all was read.
fn parse(mut out: impl BufRead, found: &mut dyn FnMut(Revision) -> bool) -> io::Result<bool> {
    let mut next = || -> io::Result<Option<Vec<u8>>> {
        let mut field = Vec::new();
        if out.read_until(0, &mut field)? == 0 {
            return Ok(None);
        }
        field.pop_if(|last| *last == 0);
        Ok(Some(field))
    };
    let mut commit: Option<Revision> = None;
    while let Some(field) = next()? {
        let text = String::from_utf8_lossy(&field).into_owned();
        if let Some(id) = text.trim_start().strip_prefix('\u{1}') {
            let mut text = || {
                let field = next()?.unwrap_or_default();
                Ok::<_, io::Error>(String::from_utf8_lossy(&field).into_owned())
            };
            let parents = text()?;
            commit = Some(Revision {
                id: id.to_owned(),
                parent: parents.split(' ').next().map(str::to_owned),
                author: text()?,
                time: text()?
                    .parse()
                    .ok()
                    .map(|seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)),
                subject: text()?,
                path: None,
                before: None,
            });
            continue;
        }
        // ":mode mode id id STATUS", then the name, or the old and the new.
        let Some(change) = text.trim_start().strip_prefix(':') else {
            continue;
        };
        let status = change.rsplit(' ').next().and_then(|s| s.chars().next());
        let name = path(&next()?.unwrap_or_default());
        let (before, after) = match status {
            Some('A') => (None, name),
            Some('D') => (name, None),
            Some('R' | 'C') => (name, path(&next()?.unwrap_or_default())),
            _ => (name.clone(), name),
        };
        if let Some(mut revision) = commit.take() {
            revision.parent = revision.parent.filter(|parent| !parent.is_empty());
            revision.path = after;
            revision.before = before;
            if !found(revision) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
