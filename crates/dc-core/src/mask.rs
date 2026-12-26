// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! File masks as upstream writes them (`TMaskList`, `doublecmd/src/umasks.pas`,
//! `doublecmd/components/doublecmd/dcstrutils.pas`): `*.txt;*.md`, `?` for
//! one character, `*.*` for every name, and after `|` masks that exclude
//! (`*.txt|old*`). Matching ignores case.

/// A parsed mask list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MaskList {
    include: Vec<Vec<char>>,
    exclude: Vec<Vec<char>>,
}

impl MaskList {
    /// Parses `;`- or `,`-separated masks; an empty include part means `*`.
    pub fn new(masks: &str) -> Self {
        let (include, exclude) = masks.split_once('|').unwrap_or((masks, ""));
        let parse = |part: &str| -> Vec<Vec<char>> {
            part.split([';', ','])
                .map(str::trim)
                .filter(|mask| !mask.is_empty())
                .map(|mask| mask.to_lowercase().chars().collect())
                .collect()
        };
        let mut include = parse(include);
        if include.is_empty() {
            include.push(vec!['*']);
        }
        Self {
            include,
            exclude: parse(exclude),
        }
    }

    /// Whether `name` matches an include mask and no exclude mask.
    pub fn matches(&self, name: &str) -> bool {
        let name: Vec<char> = name.to_lowercase().chars().collect();
        self.include.iter().any(|mask| matches(mask, &name))
            && !self.exclude.iter().any(|mask| matches(mask, &name))
    }
}

/// How [`matches_mask`] compares (`TMaskOptions`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MaskOptions {
    /// `A` is not `a`.
    pub case_sensitive: bool,
    /// As Windows does: `*.*` is every name, `a*.` one without extension,
    /// and `a.*` also `a`.
    pub windows: bool,
    /// `é` is `e` (`moIgnoreAccents`).
    pub ignore_accents: bool,
}

/// Whether `name` matches one `mask` (`MatchesMask`). Unlike in a
/// [`MaskList`], `*.*` needs a dot, and an empty mask matches nothing.
pub fn matches_mask(name: &str, mask: &str, options: MaskOptions) -> bool {
    if mask.is_empty() {
        return false;
    }
    let fold = |text: &str| -> Vec<char> {
        let text = match options.ignore_accents {
            true => strip_accents(text),
            false => text.to_owned(),
        };
        match options.case_sensitive {
            true => text.chars().collect(),
            false => text.to_lowercase().chars().collect(),
        }
    };
    let (mut mask, name) = (fold(mask), fold(name));
    if !options.windows {
        return wildcard(&mask, &name);
    }
    if mask.ends_with(&['*', '.', '*']) {
        mask.truncate(mask.len() - 2);
    } else if mask.len() > 1 && mask.ends_with(&['.']) {
        mask.pop();
        // `.foo` has no extension.
        let dot = name.iter().rposition(|&c| c == '.');
        return dot.is_none_or(|dot| dot == 0) && wildcard(&mask, &name);
    }
    mask.len() > 2 && mask.strip_suffix(&['.', '*']) == Some(&name[..]) || wildcard(&mask, &name)
}

/// `text` without combining marks after canonical decomposition
/// (`café` → `cafe`).
fn strip_accents(text: &str) -> String {
    use unicode_normalization::{UnicodeNormalization as _, char::is_combining_mark};
    text.nfd().filter(|&c| !is_combining_mark(c)).collect()
}

/// The quick search/filter mask for what was typed (upstream
/// `TFileListBuilder.PrepareFilter`,
/// `doublecmd/src/fileviews/ufileviewworker.pas:680`). Without
/// `beginning` the name may start anywhere; without `ending` the part
/// before the extension may go on. A name always may go on after the
/// typed text's end, and a leading dot is part of the name.
pub fn quick_pattern(text: &str, beginning: bool, ending: bool) -> String {
    if text.is_empty() {
        return String::new();
    }
    match text.find('.') {
        Some(first) if first > 0 => {
            let last = text.rfind('.').unwrap_or(first);
            let (name, ext) = text.split_at(last);
            let mut out = String::new();
            if !beginning {
                out.push('*');
            }
            out.push_str(name);
            if !ending {
                out.push('*');
            }
            out.push_str(ext);
            out.push('*');
            out
        }
        _ => {
            let start = if beginning { "" } else { "*" };
            format!("{start}{text}*")
        }
    }
}

fn matches(mask: &[char], name: &[char]) -> bool {
    // `*.*` means every name, also names without a dot (upstream, like DOS).
    if mask == ['*', '.', '*'] {
        return true;
    }
    wildcard(mask, name)
}

fn wildcard(mask: &[char], name: &[char]) -> bool {
    // Iterative wildcard match with backtracking on the last `*`.
    let (mut m, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        match mask.get(m) {
            Some('*') => {
                star = Some((m, n));
                m += 1;
            }
            Some(&c) if c == '?' || c == name[n] => {
                m += 1;
                n += 1;
            }
            _ => match star {
                Some((sm, sn)) => {
                    m = sm + 1;
                    n = sn + 1;
                    star = Some((sm, sn + 1));
                }
                None => return false,
            },
        }
    }
    mask[m..].iter().all(|&c| c == '*')
}

/// The ignore list (upstream `glsIgnoreList`, `MatchesMaskListEx` in
/// `doublecmd/src/udcutils.pas:600`): entries matching a line are not
/// shown. Each line is a mask list; an absolute one (`/home/*/tmp`) is
/// matched against the full path, any other against the name; a line
/// ending with `/` matches only directories.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IgnoreList {
    lines: Vec<IgnoreLine>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct IgnoreLine {
    masks: MaskList,
    full_path: bool,
    dirs_only: bool,
}

impl IgnoreList {
    /// From the lines as the user wrote them; empty lines are skipped.
    pub fn new<S: AsRef<str>>(lines: &[S]) -> Self {
        let lines = lines
            .iter()
            .map(|line| line.as_ref().trim())
            .filter(|line| !line.is_empty())
            .map(|line| {
                let dirs_only = line.len() > 1 && line.ends_with('/');
                let line = if dirs_only {
                    line.trim_end_matches('/')
                } else {
                    line
                };
                IgnoreLine {
                    masks: MaskList::new(line),
                    full_path: std::path::Path::new(line).is_absolute() || line.starts_with('/'),
                    dirs_only,
                }
            })
            .collect();
        Self { lines }
    }

    /// No lines: nothing is ignored.
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Whether the entry `name` (full path `full_path`, when known) is
    /// ignored. Without a full path, absolute lines never match.
    pub fn matches(&self, name: &str, full_path: Option<&str>, is_dir: bool) -> bool {
        self.lines.iter().any(|line| {
            if line.dirs_only && !is_dir {
                return false;
            }
            match (line.full_path, full_path) {
                (true, Some(path)) => line.masks.matches(path),
                (true, None) => false,
                (false, _) => line.masks.matches(name),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{IgnoreList, MaskList, MaskOptions, matches_mask};

    #[test]
    fn quick_patterns_follow_upstream() {
        use super::quick_pattern;
        // Upstream's default: both on.
        assert_eq!(quick_pattern("abc", true, true), "abc*");
        assert_eq!(quick_pattern("abc", false, true), "*abc*");
        assert_eq!(quick_pattern("ab.tx", true, true), "ab.tx*");
        assert_eq!(quick_pattern("ab.tx", true, false), "ab*.tx*");
        assert_eq!(quick_pattern("ab.tx", false, false), "*ab*.tx*");
        assert_eq!(quick_pattern("a.b.c", true, false), "a.b*.c*");
        // A leading dot is not an extension.
        assert_eq!(quick_pattern(".bash", true, false), ".bash*");
        assert_eq!(quick_pattern("", false, false), "");
    }

    #[test]
    fn accents_can_be_ignored() {
        let plain = MaskOptions::default();
        let accents = MaskOptions {
            ignore_accents: true,
            ..MaskOptions::default()
        };
        assert!(!matches_mask("Café.txt", "cafe*", plain));
        assert!(matches_mask("Café.txt", "cafe*", accents));
        assert!(matches_mask("cafe.txt", "CAFÉ*", accents));
    }

    #[test]
    fn ignore_list_follows_upstream() {
        let list = IgnoreList::new(&[
            "*.bak;*~",
            "",
            "node_modules/",
            "/home/*/secret",
            "  Thumbs.db  ",
        ]);
        assert!(list.matches("a.BAK", None, false), "case is ignored");
        assert!(list.matches("notes.txt~", None, false));
        assert!(list.matches("thumbs.db", None, false));
        assert!(!list.matches("a.txt", None, false));
        // A trailing slash: directories only.
        assert!(list.matches("node_modules", None, true));
        assert!(!list.matches("node_modules", None, false));
        // An absolute mask: the full path, never the name.
        assert!(list.matches("secret", Some("/home/me/secret"), false));
        assert!(!list.matches("secret", Some("/tmp/secret"), false));
        assert!(!list.matches("secret", None, false));
        assert!(IgnoreList::new(&["", "  "]).is_empty());
    }

    #[test]
    fn wildcards() {
        let masks = MaskList::new("*.txt;a?c");
        assert!(masks.matches("notes.TXT"));
        assert!(masks.matches("abc"));
        assert!(!masks.matches("abcd"));
        assert!(!masks.matches("notes.txt.bak"));
        assert!(MaskList::new("*a*b*").matches("xaxxbx"));
        assert!(!MaskList::new("*a*b").matches("xaxxbx"));
    }

    #[test]
    fn star_dot_star_and_empty_match_everything() {
        assert!(MaskList::new("*.*").matches("Makefile"));
        assert!(MaskList::new("").matches("Makefile"));
    }

    #[test]
    fn exclusions() {
        let masks = MaskList::new("*.txt|old*");
        assert!(masks.matches("new.txt"));
        assert!(!masks.matches("old.txt"));
        assert!(!MaskList::new("|*.o").matches("main.o"));
        assert!(MaskList::new("|*.o").matches("main.c"));
    }

    #[test]
    fn single_masks() {
        let plain = MaskOptions::default();
        assert!(matches_mask("Notes.TXT", "*.txt", plain));
        assert!(!matches_mask("Makefile", "*.*", plain));
        assert!(!matches_mask("a", "", plain));
        let exact = MaskOptions {
            case_sensitive: true,
            ..plain
        };
        assert!(!matches_mask("Notes.TXT", "*.txt", exact));
        let windows = MaskOptions {
            windows: true,
            ..plain
        };
        let ok = |name, mask| matches_mask(name, mask, windows);
        assert!(ok("Makefile", "*.*") && ok("foobar", "foo*.*"));
        assert!(ok("foobar", "foo*.") && !ok("foobar.txt", "foo*."));
        assert!(ok(".foo", "*.") && ok("foo", "foo.") && !ok("foo.txt", "foo."));
        assert!(ok("foo", "foo.*") && ok("foo.c", "foo.*") && !ok("foob", "foo.*"));
    }
}
