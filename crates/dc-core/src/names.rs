// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Free "copy" names (upstream `GetNextCopyName`,
//! `doublecmd/src/ufileprocs.pas:195`).

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

use crate::options::DuplicateRename;

/// Splits `name` into stem and extension (with its dot) the way upstream
/// `RemoveFileExt`/`ExtractFileExt` do: the last dot, unless it is the first
/// character (`.bashrc` has no extension).
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(0) | None => (name, ""),
        Some(dot) => name.split_at(dot),
    }
}

fn candidate(style: DuplicateRename, name: &str, is_dir: bool, n: u64) -> String {
    match style {
        DuplicateRename::LegacyWithCopy => match name.strip_prefix('.') {
            // Unix: keep hidden files hidden.
            Some(rest) if cfg!(unix) => format!(".Copy ({n}) {rest}"),
            _ => format!("Copy ({n}) {name}"),
        },
        DuplicateRename::LikeWindows7 | DuplicateRename::LikeTotalCommander => {
            let suffix = match (style, n) {
                (_, 1) => String::new(),
                (DuplicateRename::LikeWindows7, n) => format!(" ({n})"),
                (_, n) => format!("({n})"),
            };
            if is_dir {
                format!("{name}{suffix}")
            } else {
                let (stem, ext) = split_ext(name);
                format!("{stem}{suffix}{ext}")
            }
        }
    }
}

/// The first "copy" name for `path` for which `exists` is false. `is_dir`
/// keeps the dot of directory names (no extension split).
///
/// Like upstream, the Windows 7 / TC styles start with the name itself, so an
/// existing `a.txt` becomes `a (2).txt`; the legacy style starts at `Copy (1)`.
pub fn next_copy_name(
    path: &Path,
    is_dir: bool,
    style: DuplicateRename,
    exists: impl Fn(&Path) -> bool,
) -> PathBuf {
    let parent = path.parent().unwrap_or(Path::new(""));
    let name = path.file_name().unwrap_or(OsStr::new(""));
    let name_str = name.to_string_lossy();
    // Non-UTF-8 names: work on the lossy text only for the decoration and
    // keep the original bytes where we can (legacy style prefixes only).
    let lossless = name.to_str().is_some();
    for n in 1u64.. {
        let candidate_name: OsString = if lossless || style != DuplicateRename::LegacyWithCopy {
            candidate(style, &name_str, is_dir, n).into()
        } else {
            let mut prefixed = OsString::from(format!("Copy ({n}) "));
            prefixed.push(name);
            prefixed
        };
        let candidate = parent.join(candidate_name);
        if !exists(&candidate) {
            return candidate;
        }
    }
    unreachable!("u64 copy numbers exhausted")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn next(existing: &[&str], path: &str, is_dir: bool, style: DuplicateRename) -> String {
        let existing: HashSet<PathBuf> = existing.iter().map(PathBuf::from).collect();
        next_copy_name(Path::new(path), is_dir, style, |p| existing.contains(p))
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    }

    #[test]
    fn legacy_style() {
        use DuplicateRename::LegacyWithCopy as L;
        assert_eq!(
            next(&["/d/a.txt"], "/d/a.txt", false, L),
            "/d/Copy (1) a.txt"
        );
        assert_eq!(
            next(&["/d/a.txt", "/d/Copy (1) a.txt"], "/d/a.txt", false, L),
            "/d/Copy (2) a.txt"
        );
        assert_eq!(next(&[], "/d/dir", true, L), "/d/Copy (1) dir");
    }

    #[cfg(unix)]
    #[test]
    fn legacy_style_keeps_dot_files_hidden() {
        assert_eq!(
            next(&[], "/d/.bashrc", false, DuplicateRename::LegacyWithCopy),
            "/d/.Copy (1) bashrc"
        );
    }

    #[test]
    fn windows7_style_starts_at_the_name_and_splits_the_last_extension() {
        use DuplicateRename::LikeWindows7 as W;
        assert_eq!(next(&["/d/a.txt"], "/d/a.txt", false, W), "/d/a (2).txt");
        assert_eq!(
            next(&["/d/a.tar.gz"], "/d/a.tar.gz", false, W),
            "/d/a.tar (2).gz"
        );
        assert_eq!(
            next(&["/d/.bashrc"], "/d/.bashrc", false, W),
            "/d/.bashrc (2)"
        );
        assert_eq!(next(&["/d/x.d"], "/d/x.d", true, W), "/d/x.d (2)");
        // Upstream returns the name itself when it is free.
        assert_eq!(next(&[], "/d/a.txt", false, W), "/d/a.txt");
    }

    #[test]
    fn total_commander_style() {
        use DuplicateRename::LikeTotalCommander as T;
        assert_eq!(
            next(&["/d/a.txt", "/d/a(2).txt"], "/d/a.txt", false, T),
            "/d/a(3).txt"
        );
    }
}
