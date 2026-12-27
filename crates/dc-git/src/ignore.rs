// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Adding to `.gitignore`.

use std::{
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use crate::{
    blob::git_name,
    repo::Repo,
    run::{Git, GitError, failed},
};

/// As many names are given to git at once.
const AT_ONCE: usize = 100;

/// The line for one file or folder; `None` if there can be none.
pub fn line_for(path: &Path, folder: bool) -> Option<Vec<u8>> {
    let mut line = b"/".to_vec();
    line.extend(escaped(path)?);
    if folder {
        line.push(b'/');
    }
    Some(line)
}

/// The line for all files with the ending of `path`, if it has one.
pub fn line_for_ending(path: &Path) -> Option<Vec<u8>> {
    let mut line = b"*.".to_vec();
    line.extend(escaped(Path::new(path.extension()?))?);
    Some(line)
}

fn escaped(path: &Path) -> Option<Vec<u8>> {
    let name = git_name(path);
    let name = name.as_encoded_bytes();
    // These end the line, or are cut off.
    if name.is_empty() || name.iter().any(|b| matches!(b, b'\n' | b'\r')) {
        return None;
    }
    let text = name.len() - name.iter().rev().take_while(|b| **b == b' ').count();
    let mut line = Vec::with_capacity(name.len() + 1);
    for (at, &byte) in name.iter().enumerate() {
        if matches!(byte, b'\\' | b'*' | b'?' | b'[') || at >= text {
            line.push(b'\\');
        }
        line.push(byte);
    }
    Some(line)
}

impl Repo {
    /// Adds `lines` at the end of the `.gitignore` at the root, but for those
    /// it has.
    pub fn ignore(&self, lines: &[Vec<u8>]) -> io::Result<()> {
        let file = self.root.join(".gitignore");
        let old = match file.symlink_metadata() {
            // git does not follow it.
            Ok(about) if !about.is_file() => {
                return Err(io::Error::other(".gitignore is not a regular file"));
            }
            Ok(_) => fs::read(&file)?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(err) => return Err(err),
        };
        let known: Vec<&[u8]> = old
            .split(|b| *b == b'\n')
            .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
            .collect();
        let end: &[u8] = match old.windows(2).any(|two| two == b"\r\n") {
            true => b"\r\n",
            false => b"\n",
        };
        let mut new = Vec::new();
        for line in lines
            .iter()
            .filter(|line| !known.contains(&line.as_slice()))
        {
            new.extend_from_slice(line);
            new.extend_from_slice(end);
        }
        if new.is_empty() {
            return Ok(());
        }
        if !old.is_empty() && !old.ends_with(b"\n") {
            new.splice(0..0, end.iter().copied());
        }
        let mut file = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(file)?;
        file.write_all(&new)
    }
}

impl Git {
    /// Whether git follows `path`, or anything in it: ignoring does nothing
    /// then.
    pub fn follows_any(&self, repo: &Repo, paths: &[PathBuf]) -> Result<bool, GitError> {
        for paths in paths.chunks(AT_ONCE) {
            let mut command = self.look(repo);
            command
                .arg("--literal-pathspecs")
                .args(["ls-files", "-z", "--"]);
            command.args(paths.iter().map(|path| git_name(path)));
            let out = Self::output(command)?;
            if !out.status.success() {
                return Err(failed(&out));
            }
            if !out.stdout.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether git ignores all of `paths`.
    pub fn ignores_all(&self, repo: &Repo, paths: &[PathBuf]) -> Result<bool, GitError> {
        for paths in paths.chunks(AT_ONCE) {
            let mut command = self.look(repo);
            command.args(["check-ignore", "--"]);
            command.args(paths.iter().map(|path| git_name(path)));
            let out = Self::output(command)?;
            match out.status.code() {
                Some(0 | 1) => {}
                _ => return Err(failed(&out)),
            }
            // One line each: a line break in a name is written as an escape.
            if out.stdout.iter().filter(|b| **b == b'\n').count() < paths.len() {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(line: Option<Vec<u8>>) -> String {
        String::from_utf8(line.unwrap()).unwrap()
    }

    #[test]
    fn lines() {
        assert_eq!(text(line_for(Path::new("a/b.log"), false)), "/a/b.log");
        assert_eq!(text(line_for(Path::new("out"), true)), "/out/");
        assert_eq!(text(line_for(Path::new("#[x]?"), false)), r"/#\[x]\?");
        assert_eq!(text(line_for(Path::new("a b  "), false)), r"/a b\ \ ");
        assert_eq!(line_for(Path::new("a\nb"), false), None);
        assert_eq!(text(line_for_ending(Path::new("a/b.tar.gz"))), "*.gz");
        assert_eq!(line_for_ending(Path::new(".env")), None);
    }
}
