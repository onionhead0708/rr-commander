// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The status of a repository's files, from
//! `git status --porcelain=v2 -z --branch`.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use crate::repo::Activity;

/// What git says about a file, or about the files in a folder together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// Both sides of a merge changed it.
    pub conflict: bool,
    /// Different from what is staged.
    pub changed: bool,
    /// What is staged is different from the last commit.
    pub staged: bool,
    /// The last commit does not have it; staged, or noted to be.
    pub new: bool,
    /// git does not know it.
    pub untracked: bool,
    /// Left out by `.gitignore`. Not set for a folder with such files.
    pub ignored: bool,
}

/// The sign for a [`State`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mark {
    Conflict,
    /// Staged, and changed again.
    Mixed,
    Changed,
    Staged,
    Untracked,
}

impl State {
    /// Takes in what `other` says; `ignored` stays as it is.
    pub fn add(&mut self, other: State) {
        self.conflict |= other.conflict;
        self.changed |= other.changed;
        self.staged |= other.staged;
        self.new |= other.new;
        self.untracked |= other.untracked;
    }

    /// The sign to draw. A folder shows what matters most in it.
    pub fn mark(self, folder: bool) -> Option<Mark> {
        if self.conflict {
            Some(Mark::Conflict)
        } else if folder && self.changed {
            Some(Mark::Changed)
        } else if !folder && self.staged && (self.changed || self.untracked) {
            Some(Mark::Mixed)
        } else if self.changed {
            Some(Mark::Changed)
        } else if self.staged {
            Some(Mark::Staged)
        } else if self.untracked {
            Some(Mark::Untracked)
        } else {
            None
        }
    }
}

/// Where the working folder is at.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Head {
    /// `None` when no branch is checked out.
    pub branch: Option<String>,
    /// The commit; `None` before the first one.
    pub commit: Option<String>,
    /// Commits the upstream branch does not have, and those only it has.
    /// `None` without an upstream branch.
    pub ahead_behind: Option<(u32, u32)>,
}

/// The status of a whole repository.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub head: Head,
    /// What git waits to have finished.
    pub activity: Option<Activity>,
    /// Files, and all folders above them, by their path from the root.
    states: HashMap<PathBuf, State>,
    /// Folders git names instead of every file in them (untracked, ignored).
    whole: HashMap<PathBuf, State>,
    /// Files git follows that are not in the working folder.
    gone: Vec<PathBuf>,
}

/// A time as git prints it, in seconds since 1970. `None` for one this system
/// cannot count: a commit can have any number there.
pub(crate) fn time(text: &str) -> Option<SystemTime> {
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(text.trim().parse().ok()?))
}

/// A path as git prints it.
pub(crate) fn path(bytes: &[u8]) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    std::str::from_utf8(bytes).ok().map(PathBuf::from)
}

impl Status {
    /// Reads what git printed. Lines of a kind not known are skipped, as
    /// git's documentation asks for.
    pub fn parse(output: &[u8]) -> Self {
        let mut out = Self::default();
        let mut records = output.split(|b| *b == 0);
        while let Some(record) = records.next() {
            let Some((kind, rest)) = record.split_first_chunk::<2>() else {
                continue;
            };
            match kind {
                b"# " => out.header(&String::from_utf8_lossy(rest)),
                // XY sub mH mI mW hH hI path
                b"1 " => out.tracked(rest, 7),
                // The same with a score, and the old path as a record of its
                // own. We ask for none, but the user may use a git that
                // knows better.
                b"2 " => {
                    out.tracked(rest, 8);
                    if let Some(old) = records.next() {
                        let staged = State {
                            staged: true,
                            ..State::default()
                        };
                        out.insert(old, staged);
                    }
                }
                // XY sub m1 m2 m3 mW h1 h2 h3 path
                b"u " => {
                    if let Some(name) = rest.splitn(10, |b| *b == b' ').nth(9) {
                        out.note_gone(rest, 5, name);
                        let conflict = State {
                            conflict: true,
                            ..State::default()
                        };
                        out.insert(name, conflict);
                    }
                }
                b"? " => out.insert(
                    rest,
                    State {
                        untracked: true,
                        ..State::default()
                    },
                ),
                b"! " => out.insert(
                    rest,
                    State {
                        ignored: true,
                        ..State::default()
                    },
                ),
                _ => {}
            }
        }
        out
    }

    fn header(&mut self, text: &str) {
        let Some((key, value)) = text.split_once(' ') else {
            return;
        };
        match key {
            "branch.oid" if value != "(initial)" => self.head.commit = Some(value.to_owned()),
            "branch.head" if value != "(detached)" => self.head.branch = Some(value.to_owned()),
            "branch.ab" => {
                self.head.ahead_behind = value
                    .split_once(' ')
                    .and_then(|(a, b)| Some((a.parse().ok()?, b.strip_prefix('-')?.parse().ok()?)));
            }
            _ => {}
        }
    }

    /// `rest` is `XY`, more fields, and the path as number `at`.
    fn tracked(&mut self, rest: &[u8], at: usize) {
        let (Some(&[x, y]), Some(name)) = (
            rest.first_chunk::<2>(),
            rest.splitn(at + 1, |b| *b == b' ').nth(at),
        ) else {
            return;
        };
        let state = State {
            staged: x != b'.',
            changed: y != b'.',
            new: x == b'A' || y == b'A',
            ..State::default()
        };
        self.insert(name, state);
        self.note_gone(rest, 4, name);
    }

    /// Notes the file `name` if the field `at` of `rest`, its mode in the
    /// working folder, says that it is not there.
    fn note_gone(&mut self, rest: &[u8], at: usize, name: &[u8]) {
        if rest.split(|b| *b == b' ').nth(at) == Some(b"000000") {
            self.gone.extend(path(name));
        }
    }

    /// Files git follows that are not in the working folder, by their path
    /// from the root: deleted, staged or not.
    pub fn gone(&self) -> &[PathBuf] {
        &self.gone
    }

    fn insert(&mut self, name: &[u8], state: State) {
        let folder = name.ends_with(b"/");
        let Some(file) = path(name.strip_suffix(b"/").unwrap_or(name)) else {
            return;
        };
        if folder {
            self.whole.insert(file.clone(), state);
        }
        if !state.ignored {
            for folder in file.ancestors().skip(1) {
                self.states.entry(folder.to_owned()).or_default().add(state);
            }
        }
        let own = self.states.entry(file).or_default();
        own.add(state);
        own.ignored |= state.ignored;
    }

    /// Whether no file is changed, staged, untracked or in conflict.
    pub fn is_clean(&self) -> bool {
        self.states
            .values()
            .all(|state| state.mark(false).is_none())
    }

    /// Whether a file is in conflict.
    pub fn has_conflicts(&self) -> bool {
        self.states.values().any(|state| state.conflict)
    }

    /// The state of the file or folder `path` (from the root).
    pub fn state(&self, path: &Path) -> State {
        if let Some(state) = self.states.get(path) {
            return *state;
        }
        if self.whole.is_empty() {
            return State::default();
        }
        path.ancestors()
            .skip(1)
            .find_map(|folder| self.whole.get(folder))
            .copied()
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASHES: &str = "100644 100644 100644 7898 93829";

    fn parse(records: &[String]) -> Status {
        Status::parse((records.join("\0") + "\0").as_bytes())
    }

    fn mark(status: &Status, path: &str, folder: bool) -> Option<Mark> {
        status.state(Path::new(path)).mark(folder)
    }

    #[test]
    fn files_and_the_folders_above_them() {
        let status = parse(&[
            format!("1 MM N... {HASHES} src/a b.rs"),
            format!("1 M. N... {HASHES} src/deep/staged.rs"),
            format!("1 .M N... {HASHES} lib/changed.rs"),
            format!("1 .D N... {HASHES} gone/file"),
            "? new".into(),
            "? docs/new.md".into(),
            "u UU N... 100644 100644 100644 100644 d004 28ce 13e7 merge/both".into(),
            "? merge/other".into(),
        ]);
        assert_eq!(mark(&status, "src/a b.rs", false), Some(Mark::Mixed));
        assert_eq!(
            mark(&status, "src/deep/staged.rs", false),
            Some(Mark::Staged)
        );
        assert_eq!(mark(&status, "src/deep", true), Some(Mark::Staged));
        assert_eq!(mark(&status, "src", true), Some(Mark::Changed));
        assert_eq!(mark(&status, "gone", true), Some(Mark::Changed));
        assert_eq!(mark(&status, "docs", true), Some(Mark::Untracked));
        assert_eq!(mark(&status, "merge", true), Some(Mark::Conflict));
        assert_eq!(mark(&status, "", true), Some(Mark::Conflict));
        assert_eq!(mark(&status, "src/other.rs", false), None);
    }

    #[test]
    fn files_that_are_gone() {
        let status = parse(&[
            "1 .D N... 100644 100644 000000 7898 7898 src/a b.rs".into(),
            "1 D. N... 100644 000000 000000 7898 0000 staged".into(),
            "1 D. N... 100644 000000 100644 7898 0000 only-taken-out".into(),
            "1 .M N... 100644 100644 100644 7898 7898 changed".into(),
            "u DD N... 100644 000000 000000 000000 d004 0000 0000 both".into(),
            "u UD N... 100644 100644 000000 100644 d004 28ce 0000 kept".into(),
        ]);
        let gone: Vec<_> = status.gone().iter().map(|p| p.to_str().unwrap()).collect();
        assert_eq!(gone, ["src/a b.rs", "staged", "both"]);
    }

    #[test]
    fn a_folder_named_as_a_whole_covers_what_is_in_it() {
        let status = parse(&[
            "? new/".into(),
            "! new/a.o".into(),
            "! target/".into(),
            "! src/a.o".into(),
        ]);
        assert_eq!(mark(&status, "new/deep/file", false), Some(Mark::Untracked));
        assert!(status.state(Path::new("target")).ignored);
        assert!(status.state(Path::new("target/debug/x")).ignored);
        assert_eq!(mark(&status, "target", true), None);
        // The file is, its folder is not.
        assert!(status.state(Path::new("src/a.o")).ignored);
        assert_eq!(status.state(Path::new("src")), State::default());
        // More exact than the folder's.
        let object = status.state(Path::new("new/a.o"));
        assert!(object.ignored && !object.untracked);
        assert!(!status.state(Path::new("new")).ignored);
    }

    #[test]
    fn a_renamed_file_and_a_file_made_anew() {
        let status = parse(&[
            format!("2 R. N... {HASHES} R100 to/b"),
            "from/a".into(),
            format!("1 D. N... {HASHES} again"),
            "? again".into(),
        ]);
        assert_eq!(mark(&status, "to/b", false), Some(Mark::Staged));
        assert_eq!(mark(&status, "from", true), Some(Mark::Staged));
        assert_eq!(mark(&status, "again", false), Some(Mark::Mixed));
    }

    #[test]
    fn the_head() {
        let head = |lines: &[&str]| {
            let lines: Vec<String> = lines.iter().map(|l| format!("# {l}")).collect();
            parse(&lines).head
        };
        assert_eq!(
            head(&[
                "branch.oid 2550",
                "branch.head main",
                "branch.upstream origin/main",
                "branch.ab +2 -1"
            ]),
            Head {
                branch: Some("main".into()),
                commit: Some("2550".into()),
                ahead_behind: Some((2, 1)),
            }
        );
        let new = head(&["branch.oid (initial)", "branch.head main"]);
        assert_eq!((new.commit, new.ahead_behind), (None, None));
        assert_eq!(
            head(&["branch.oid 2550", "branch.head (detached)"]).branch,
            None
        );
    }

    #[test]
    fn times() {
        let day = Duration::from_secs(86400);
        assert_eq!(time("86400\n"), Some(SystemTime::UNIX_EPOCH + day));
        for text in ["", "-1", "x", "18446744073709551615"] {
            assert_eq!(time(text), None, "{text}");
        }
    }

    #[test]
    fn nonsense_is_skipped() {
        for text in [
            "", "\0", "1", "1 ", "1 MM", "u UU x\0", "2 R. x\0", "x y\0# z",
        ] {
            assert_eq!(Status::parse(text.as_bytes()).head, Head::default());
        }
    }
}
