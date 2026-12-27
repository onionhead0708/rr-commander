// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Comparing panels and files (upstream `cm_CompareDirectories`,
//! `cm_CompareContents`, `RunExtDiffer` in
//! `doublecmd/src/umaincommands.pas` and `ushowform.pas`). No I/O here.
//!
//! File contents are compared by an external diff tool (there is no
//! built-in differ): [`DIFFERS`] lists the ones we know, with the
//! arguments they need for folders.

use std::{cmp::Ordering, ffi::OsStr, time::SystemTime};

/// Upstream `FileTimeCompare`: times within 3.1 s are the same (FAT
/// keeps 2 s steps). A missing time is older than any.
pub fn file_time_compare(a: Option<SystemTime>, b: Option<SystemTime>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => {
            let diff = match a.duration_since(b) {
                Ok(d) => d.as_secs_f64(),
                Err(e) => -e.duration().as_secs_f64(),
            };
            if diff.abs() < 3.1 {
                Ordering::Equal
            } else if diff > 0.0 {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        }
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
    }
}

/// One entry of a panel for [`compare_dirs`].
#[derive(Clone, Copy, Debug)]
pub struct CompareEntry<'a> {
    /// Its name.
    pub name: &'a OsStr,
    /// A folder or a link to one.
    pub is_dir: bool,
    /// Its modification time.
    pub modified: Option<SystemTime>,
}

/// Upstream `cm_CompareDirectories`: which entries of the active
/// (`source`) and the other (`target`) panel to mark (`Some(true)`),
/// unmark (`Some(false)`) or leave (`None`), so that what is missing or
/// newer on one side is marked there. Only files, or only folders, or
/// both take part. Names match exactly (Unix).
pub fn compare_dirs(
    source: &[CompareEntry],
    target: &[CompareEntry],
    files: bool,
    dirs: bool,
) -> (Vec<Option<bool>>, Vec<Option<bool>>) {
    let takes_part = |e: &CompareEntry| if e.is_dir { dirs } else { files };
    let mut source_marks: Vec<Option<bool>> = source
        .iter()
        .map(|e| takes_part(e).then_some(true))
        .collect();
    let by_name: std::collections::HashMap<&OsStr, usize> = source
        .iter()
        .enumerate()
        .filter(|(_, e)| takes_part(e))
        .map(|(i, e)| (e.name, i))
        .collect();
    let mut target_marks = vec![None; target.len()];
    for (t, entry) in target.iter().enumerate() {
        if !takes_part(entry) {
            continue;
        }
        match by_name.get(entry.name) {
            None => target_marks[t] = Some(true),
            Some(&s) => match file_time_compare(source[s].modified, entry.modified) {
                Ordering::Equal => source_marks[s] = Some(false),
                Ordering::Greater => target_marks[t] = Some(false),
                Ordering::Less => {
                    source_marks[s] = Some(false);
                    target_marks[t] = Some(true);
                }
            },
        }
    }
    (source_marks, target_marks)
}

/// A diff tool we can find and start by ourselves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KnownDiffer {
    /// Its name for messages.
    pub name: &'static str,
    /// Program names to look for in `PATH`.
    pub programs: &'static [&'static str],
    /// Arguments before two folders (to include subfolders).
    pub folder_args: &'static [&'static str],
    /// The program inside a macOS `/Applications` bundle.
    pub mac_app: Option<&'static str>,
    /// How to merge with it.
    pub merge: Merge,
}

/// How a tool is called to merge; see [`MergeFiles`] for what is filled in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Merge {
    /// Its arguments.
    pub args: &'static [&'static str],
    /// Those for two files without a common ancestor, if they are others.
    pub args_without_base: Option<&'static [&'static str]>,
    /// Whether it ends without success if conflicts are left.
    pub tells: bool,
}

/// The files of a merge.
#[derive(Clone, Copy, Debug)]
pub struct MergeFiles<'a> {
    /// `{base}`: what both began with.
    pub base: &'a str,
    /// `{mine}`
    pub mine: &'a str,
    /// `{theirs}`
    pub theirs: &'a str,
    /// `{result}`: where to write.
    pub result: &'a str,
}

impl MergeFiles<'_> {
    /// `args` with the names of the files.
    pub fn fill_in(&self, args: &[String]) -> Vec<String> {
        args.iter().map(|arg| self.fill_in_one(arg)).collect()
    }

    fn fill_in_one(&self, mut arg: &str) -> String {
        let names = [
            ("{base}", self.base),
            ("{mine}", self.mine),
            ("{theirs}", self.theirs),
            ("{result}", self.result),
        ];
        let mut out = String::new();
        // In one go: a file can be called `{mine}` too.
        while let Some(at) = arg.find('{') {
            out.push_str(&arg[..at]);
            arg = &arg[at..];
            match names.iter().find(|(key, _)| arg.starts_with(key)) {
                Some((key, name)) => {
                    out.push_str(name);
                    arg = &arg[key.len()..];
                }
                None => {
                    out.push('{');
                    arg = &arg[1..];
                }
            }
        }
        out + arg
    }
}

const OXIDEMERGE: Merge = Merge {
    args: &[
        "{mine}", "{base}", "{theirs}", "-o", "{result}", "--dl", "Mine", "--dr", "Theirs", "--wl",
        "--wr",
    ],
    args_without_base: None,
    // Since 0.9.13.
    tells: true,
};

const MELD: Merge = Merge {
    args: &["--output={result}", "{mine}", "{base}", "{theirs}"],
    args_without_base: None,
    tells: false,
};

/// As git's own `mergetools/winmerge`: the third pane is the result.
#[cfg(windows)]
const WINMERGE: Merge = Merge {
    args: &[
        "-u", "-e", "-dl", "Mine", "-dr", "Theirs", "{mine}", "{theirs}", "{result}",
    ],
    args_without_base: None,
    tells: false,
};

/// Its backup would be a new file in the repository; we make our own.
#[cfg(not(windows))]
const KDIFF3: Merge = Merge {
    args: &[
        "--auto",
        "--cs",
        "CreateBakFiles=0",
        "-o",
        "{result}",
        "{base}",
        "{mine}",
        "{theirs}",
    ],
    args_without_base: Some(&[
        "--auto",
        "--cs",
        "CreateBakFiles=0",
        "-o",
        "{result}",
        "{mine}",
        "{theirs}",
    ]),
    tells: true,
};

/// The diff tools we look for, in order of preference for this system.
#[cfg(not(windows))]
pub const DIFFERS: &[KnownDiffer] = &[
    KnownDiffer {
        name: "OxideMerge",
        programs: &["oxidemerge"],
        folder_args: &["-r"],
        mac_app: Some("OxideMerge.app/Contents/MacOS/oxidemerge"),
        merge: OXIDEMERGE,
    },
    KnownDiffer {
        name: "Meld",
        programs: &["meld"],
        folder_args: &[],
        mac_app: Some("Meld.app/Contents/MacOS/Meld"),
        merge: MELD,
    },
    KnownDiffer {
        name: "KDiff3",
        programs: &["kdiff3"],
        folder_args: &[],
        mac_app: Some("kdiff3.app/Contents/MacOS/kdiff3"),
        merge: KDIFF3,
    },
];

/// The diff tools we look for, in order of preference for this system.
#[cfg(windows)]
pub const DIFFERS: &[KnownDiffer] = &[
    KnownDiffer {
        name: "WinMerge",
        programs: &["WinMergeU.exe"],
        folder_args: &["/r"],
        mac_app: None,
        merge: WINMERGE,
    },
    KnownDiffer {
        name: "OxideMerge",
        programs: &["oxidemerge.exe"],
        folder_args: &["-r"],
        mac_app: None,
        merge: OXIDEMERGE,
    },
    KnownDiffer {
        name: "Meld",
        programs: &["Meld.exe", "meld.exe"],
        folder_args: &[],
        mac_app: None,
        merge: MELD,
    },
];

/// What to suggest installing when no diff tool is found.
#[cfg(not(windows))]
pub const INSTALL_HINT: &str = "No compare tool found. Install OxideMerge \
     (https://github.com/kuopinghsu/OxideMerge) or Meld, or set the [differ] \
     path in settings.toml.";
/// What to suggest installing when no diff tool is found.
#[cfg(windows)]
pub const INSTALL_HINT: &str = "No compare tool found. Install WinMerge \
     (https://winmerge.org), or set the [differ] path in settings.toml.";

/// The known differ a program path belongs to, by its file name.
pub fn known_differ(program: &std::path::Path) -> Option<&'static KnownDiffer> {
    let name = program.file_name()?.to_str()?;
    DIFFERS.iter().find(|d| {
        d.programs.iter().any(|p| p.eq_ignore_ascii_case(name))
            || name
                .to_ascii_lowercase()
                .starts_with(&d.name.to_ascii_lowercase())
    })
}

/// Upstream `RunExtDiffer`: the configured parameters, then the paths.
/// Folders get the known tool's folder arguments first when the
/// parameters are empty (ours: upstream's built-in differ handles
/// folders by itself).
pub fn differ_args(
    differ: Option<&KnownDiffer>,
    parameters: &[String],
    folders: bool,
    paths: &[String],
) -> Vec<String> {
    let mut args: Vec<String> = parameters.to_vec();
    if folders
        && parameters.is_empty()
        && let Some(d) = differ
    {
        args.extend(d.folder_args.iter().map(|a| (*a).to_owned()));
    }
    args.extend(paths.iter().cloned());
    args
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn at(secs: u64) -> Option<SystemTime> {
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
    }

    fn entry(name: &str, is_dir: bool, modified: Option<SystemTime>) -> CompareEntry<'_> {
        CompareEntry {
            name: OsStr::new(name),
            is_dir,
            modified,
        }
    }

    #[test]
    fn the_files_of_a_merge() {
        let files = MergeFiles {
            base: "b",
            mine: "{theirs}",
            theirs: "t",
            result: "r",
        };
        let args = ["--output={result}", "{mine}", "{x}{base}", "{", "plain"];
        let args = files.fill_in(&args.map(str::to_owned));
        assert_eq!(args, ["--output=r", "{theirs}", "{x}b", "{", "plain"]);
        for known in DIFFERS {
            let args: Vec<String> = known.merge.args.iter().map(|a| (*a).to_owned()).collect();
            assert!(files.fill_in(&args).iter().any(|arg| arg.ends_with('r')));
        }
    }

    #[test]
    fn times_within_three_seconds_are_equal() {
        assert_eq!(file_time_compare(at(100), at(103)), Ordering::Equal);
        assert_eq!(file_time_compare(at(104), at(100)), Ordering::Greater);
        assert_eq!(file_time_compare(at(100), at(104)), Ordering::Less);
        assert_eq!(file_time_compare(None, at(1)), Ordering::Less);
    }

    #[test]
    fn missing_and_newer_files_are_marked_like_upstream() {
        let source = [
            entry("same", false, at(100)),
            entry("newer-here", false, at(500)),
            entry("older-here", false, at(100)),
            entry("only-here", false, at(100)),
            entry("dir", true, None),
        ];
        let target = [
            entry("same", false, at(101)),
            entry("newer-here", false, at(100)),
            entry("older-here", false, at(500)),
            entry("only-there", false, at(100)),
            entry("dir", true, None),
            entry("dir-there", true, None),
        ];
        let (s, t) = compare_dirs(&source, &target, true, false);
        assert_eq!(s, [Some(false), Some(true), Some(false), Some(true), None]);
        assert_eq!(t, [None, Some(false), Some(true), Some(true), None, None]);
        let (s, t) = compare_dirs(&source, &target, false, true);
        assert_eq!(s, [None, None, None, None, Some(false)]);
        assert_eq!(t, [None, None, None, None, None, Some(true)]);
    }

    #[test]
    fn differ_arguments() {
        let paths = ["a".to_owned(), "b".to_owned()];
        let oxide = known_differ(std::path::Path::new("/usr/bin/oxidemerge"));
        #[cfg(not(windows))]
        {
            assert_eq!(oxide.unwrap().name, "OxideMerge");
            assert_eq!(differ_args(oxide, &[], true, &paths), ["-r", "a", "b"]);
            let appimage =
                known_differ(std::path::Path::new("/opt/OxideMerge-1.2-x86_64.AppImage"));
            assert_eq!(appimage.unwrap().name, "OxideMerge");
        }
        assert_eq!(differ_args(oxide, &[], false, &paths), ["a", "b"]);
        let params = ["--ignore-eol".to_owned()];
        assert_eq!(
            differ_args(oxide, &params, true, &paths),
            ["--ignore-eol", "a", "b"],
            "own parameters replace the folder arguments"
        );
        assert!(known_differ(std::path::Path::new("/usr/bin/vim")).is_none());
    }
}
