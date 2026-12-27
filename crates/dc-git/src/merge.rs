// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The three versions of a file in conflict, for a merge tool.

use std::{
    fs::File,
    io::{self, BufRead as _, BufReader},
    path::{Path, PathBuf},
};

use crate::{
    blob::{Object, git_name},
    repo::{Activity, Repo},
    run::{Git, GitError, failed},
    status::path,
};

/// What git keeps of a file in conflict. "Mine" is what the user made: in a
/// rebase git has the sides the other way round, as it builds on the others'
/// commits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sides {
    /// Written to files, read-only.
    Files {
        /// What both began with; none if both made the file.
        base: Option<PathBuf>,
        mine: PathBuf,
        theirs: PathBuf,
    },
    /// Not both have it, so there is nothing to merge.
    Gone { mine: bool, theirs: bool },
}

impl Git {
    /// Writes the versions of `file` (from the root) into folders in `dir`
    /// that say whose they are. [`GitError::NoConflict`] if there is none.
    pub fn sides(
        &self,
        repo: &Repo,
        trusted: bool,
        file: &Path,
        dir: &Path,
    ) -> Result<Sides, GitError> {
        self.check_trust(repo, trusted)?;
        let [base, ours, others] = self.stages(repo, file)?;
        let (mine, theirs) = match repo.activity() {
            Some(Activity::Rebase) => (others, ours),
            _ => (ours, others),
        };
        let (mine, theirs) = match (mine, theirs) {
            (Some(mine), Some(theirs)) => (mine, theirs),
            (None, None) if base.is_none() => return Err(GitError::NoConflict),
            (mine, theirs) => {
                return Ok(Sides::Gone {
                    mine: mine.is_none(),
                    theirs: theirs.is_none(),
                });
            }
        };
        let write =
            |object, whose: &str| self.write_version(repo, Some(object), file, &dir.join(whose));
        Ok(Sides::Files {
            base: base.map(|base| write(base, "base")).transpose()?,
            mine: write(mine, "mine")?,
            theirs: write(theirs, "theirs")?,
        })
    }

    /// Whether `file` is in conflict.
    pub fn is_in_conflict(&self, repo: &Repo, file: &Path) -> Result<bool, GitError> {
        Ok(self.stages(repo, file)?.iter().any(Option::is_some))
    }

    /// What git calls the stages 1 to 3.
    fn stages(&self, repo: &Repo, file: &Path) -> Result<[Option<Object>; 3], GitError> {
        let mut command = self.look(repo);
        command.env("GIT_LITERAL_PATHSPECS", "1");
        command.args(["ls-files", "--unmerged", "-z", "--"]);
        command.arg(git_name(file));
        let out = Self::output(command)?;
        if !out.status.success() {
            return Err(failed(&out));
        }
        let mut stages = [None, None, None];
        for record in out.stdout.split(|b| *b == 0) {
            // "mode id stage TAB path"
            let Some(tab) = record.iter().position(|b| *b == b'\t') else {
                continue;
            };
            // Of a folder it names what is in it.
            if path(&record[tab + 1..]).as_deref() != Some(file) {
                continue;
            }
            let about = String::from_utf8_lossy(&record[..tab]);
            let fields: Vec<&str> = about.split(' ').collect();
            if let [mode, id, stage] = fields[..]
                && let Ok(stage @ 1..=3) = stage.parse::<usize>()
            {
                stages[stage - 1] = Some(Object {
                    mode: mode.to_owned(),
                    id: id.to_owned(),
                });
            }
        }
        Ok(stages)
    }
}

/// Whether git's marks of a conflict are left in `file`.
pub fn has_marks(file: &Path) -> io::Result<bool> {
    let mut reader = BufReader::new(File::open(file)?);
    let (mut begun, mut line) = (false, Vec::new());
    let is = |line: &[u8], mark: &[u8]| {
        line.strip_prefix(mark)
            .is_some_and(|rest| matches!(rest.first(), None | Some(b' ' | b'\r' | b'\n')))
    };
    while reader.read_until(b'\n', &mut line)? > 0 {
        if is(&line, b"<<<<<<<") {
            begun = true;
        } else if begun && is(&line, b">>>>>>>") {
            return Ok(true);
        }
        line.clear();
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("f");
        let has = |text: &str| {
            std::fs::write(&file, text).unwrap();
            has_marks(&file).unwrap()
        };
        assert!(has("a\n<<<<<<< HEAD\nx\n=======\ny\n>>>>>>> topic\n"));
        assert!(has("<<<<<<< HEAD\r\n>>>>>>>"));
        assert!(!has("Title\n=======\ntext\n"));
        assert!(!has(">>>>>>> quoted\n<<<<<<<<<< x\n"));
        assert!(!has(""));
    }
}
