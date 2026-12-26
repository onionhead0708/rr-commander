// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Earlier versions of a file, written to files that a program can open.

use std::{
    ffi::OsString,
    fs::{self, File},
    path::{Path, PathBuf},
    process::Stdio,
};

use dc_core::host::{self, Lifetime};

use crate::{
    repo::Repo,
    run::{Git, GitError, failed},
    status::path,
};

/// Which version of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    /// In the last commit.
    Head,
    /// Staged for the next one.
    Staged,
}

impl Version {
    /// The name of its folder, which the diff tool shows.
    fn folder(self) -> &'static str {
        match self {
            Self::Head => "HEAD",
            Self::Staged => "staged",
        }
    }
}

/// A file as git keeps it: its kind and the name of its contents.
pub(crate) struct Object {
    pub mode: String,
    pub id: String,
}

impl Git {
    /// Writes `version` of `file` (from the repository's root) into a folder
    /// of its own in `dir`, read-only and with line ends as in the working
    /// folder. A file that version does not have gives an empty one.
    ///
    /// Unless `trusted`, it is [`GitError::NotTrusted`] if that would run
    /// programs the repository names.
    pub fn extract(
        &self,
        repo: &Repo,
        trusted: bool,
        version: Version,
        file: &Path,
        dir: &Path,
    ) -> Result<PathBuf, GitError> {
        self.check_trust(repo, trusted)?;
        let mut found = (file.to_owned(), self.object(repo, version, file)?);
        if found.1.is_none()
            && version == Version::Head
            && let Some(old) = self.name_before(repo, file)?
        {
            let object = self.object(repo, version, &old)?;
            found = (old, object);
        }
        let (file, object) = found;
        self.write_version(repo, object, &file, &dir.join(version.folder()))
    }

    /// Writes `object` as `file` into the new folder `dir`, read-only; an
    /// empty file without one. Runs filters.
    pub(crate) fn write_version(
        &self,
        repo: &Repo,
        object: Option<Object>,
        file: &Path,
        dir: &Path,
    ) -> Result<PathBuf, GitError> {
        let name = file
            .file_name()
            .ok_or_else(|| GitError::Failed("no file name".into()))?;
        let to = dir.join(name);
        fs::create_dir_all(dir)?;
        let out = File::create(&to)?;
        if let Some(object) = object {
            if !object.mode.starts_with("100") {
                return Err(GitError::NotAFile);
            }
            let mut command = self.look(repo);
            let mut option = OsString::from("--path=");
            option.push(git_name(file));
            // Not `git show`, which gives line ends as they are stored.
            command.args(["cat-file", "--filters"]);
            command.arg(option).arg(&object.id);
            let mut command = host::command(command, Lifetime::Ours);
            command
                .stdin(Stdio::null())
                .stdout(out)
                .stderr(Stdio::piped());
            let done = command.spawn()?.wait_with_output()?;
            if !done.status.success() {
                return Err(failed(&done));
            }
        }
        // Changes would be lost, so programs should say so.
        let mut permissions = fs::metadata(&to)?.permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&to, permissions)?;
        Ok(to)
    }

    fn object(
        &self,
        repo: &Repo,
        version: Version,
        file: &Path,
    ) -> Result<Option<Object>, GitError> {
        let mut command = self.look(repo);
        command.env("GIT_LITERAL_PATHSPECS", "1");
        match version {
            Version::Head if !self.has_commit(repo)? => return Ok(None),
            Version::Head => command.args(["ls-tree", "-z", "HEAD", "--"]),
            Version::Staged => command.args(["ls-files", "--stage", "-z", "--"]),
        };
        command.arg(git_name(file));
        let out = Self::output(command)?;
        if !out.status.success() {
            return Err(failed(&out));
        }
        // "mode type id TAB path NUL", or "mode id stage TAB path NUL".
        let mut stages = 0;
        let mut found = None;
        for record in out.stdout.split(|b| *b == 0) {
            let Some(tab) = record.iter().position(|b| *b == b'\t') else {
                continue;
            };
            // For a folder, `ls-files` names what is in it.
            if path(&record[tab + 1..]).as_deref() != Some(file) {
                return Err(GitError::NotAFile);
            }
            let about = String::from_utf8_lossy(&record[..tab]);
            let fields: Vec<&str> = about.split(' ').collect();
            let [mode, second, third] = fields[..] else {
                continue;
            };
            let id = match version {
                Version::Head => third,
                Version::Staged => {
                    stages += usize::from(third != "0");
                    second
                }
            };
            found = Some(Object {
                mode: mode.to_owned(),
                id: id.to_owned(),
            });
        }
        match stages {
            0 => Ok(found),
            _ => Err(GitError::Conflict),
        }
    }

    pub(crate) fn has_commit(&self, repo: &Repo) -> Result<bool, GitError> {
        let mut command = self.look(repo);
        command.args(["rev-parse", "--quiet", "--verify", "HEAD^{commit}"]);
        Ok(Self::output(command)?.status.success())
    }

    /// What the last commit calls `file`, if it was renamed since, and that
    /// is staged.
    fn name_before(&self, repo: &Repo, file: &Path) -> Result<Option<PathBuf>, GitError> {
        let renames = self.renames(repo)?;
        Ok(renames
            .into_iter()
            .find_map(|(old, new)| (new == file).then_some(old)))
    }
}

/// `file` as git writes it: with `/` on Windows too.
pub(crate) fn git_name(file: &Path) -> OsString {
    match cfg!(windows) {
        true => file.to_string_lossy().replace('\\', "/").into(),
        false => file.as_os_str().to_owned(),
    }
}
