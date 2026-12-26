// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Entry names as plugins write them: with either separator, and not always
//! Unicode.

use std::path::MAIN_SEPARATOR;

use crate::wire::RawText;

fn is_separator(unit: u32) -> bool {
    unit == u32::from('/') || unit == u32::from('\\')
}

/// The bytes or UTF-16 units.
fn units(name: &RawText) -> Vec<u32> {
    match name {
        RawText::Text(text) => text.bytes().map(u32::from).collect(),
        RawText::Bytes(bytes) => bytes.iter().copied().map(u32::from).collect(),
        RawText::Wide(wide) => wide.iter().copied().map(u32::from).collect(),
    }
}

/// The part of `name` from unit `from` to `to`, both next to a separator or
/// at an end.
fn part(name: &RawText, from: usize, to: usize) -> RawText {
    match name {
        RawText::Text(text) => RawText::Text(text[from..to].to_owned()),
        RawText::Bytes(bytes) => RawText::from_bytes(&bytes[from..to]),
        RawText::Wide(wide) => RawText::from_wide(&wide[from..to]),
    }
}

/// `name` followed by `text`.
pub fn append(name: &RawText, text: &str) -> RawText {
    match name {
        RawText::Text(name) => RawText::Text(format!("{name}{text}")),
        RawText::Bytes(name) => RawText::from_bytes(&[name, text.as_bytes()].concat()),
        RawText::Wide(name) => RawText::from_wide(
            &name
                .iter()
                .copied()
                .chain(text.encode_utf16())
                .collect::<Vec<_>>(),
        ),
    }
}

/// `dir/name`, with the system's separator; `None` if one is in UTF-16 and
/// the other in bytes.
pub fn join(dir: &RawText, name: &RawText) -> Option<RawText> {
    let dir = append(dir, std::path::MAIN_SEPARATOR_STR);
    Some(match (dir, name) {
        (dir, RawText::Text(name)) => append(&dir, name),
        (RawText::Text(dir), RawText::Bytes(name)) => {
            RawText::from_bytes(&[dir.as_bytes(), name].concat())
        }
        (RawText::Bytes(dir), RawText::Bytes(name)) => {
            RawText::from_bytes(&[&dir[..], name].concat())
        }
        (RawText::Text(dir), RawText::Wide(name)) => RawText::from_wide(
            &dir.encode_utf16()
                .chain(name.iter().copied())
                .collect::<Vec<_>>(),
        ),
        (RawText::Wide(dir), RawText::Wide(name)) => RawText::from_wide(&[&dir[..], name].concat()),
        _ => return None,
    })
}

/// Without separators at the start and the end.
pub fn trim(name: &RawText) -> RawText {
    let units = units(name);
    let from = units.iter().take_while(|&&u| is_separator(u)).count();
    let rest = &units[from..];
    let end = rest.iter().rev().take_while(|&&u| is_separator(u)).count();
    part(name, from, units.len() - end)
}

/// The start of `name` with the first `count` parts of its index path
/// ([`dc_vfs_archive::index::normalize`]), without separators at its ends.
pub fn prefix(name: &RawText, count: usize) -> RawText {
    let name = trim(name);
    let units = units(&name);
    let (mut found, mut start) = (0, 0);
    while start < units.len() {
        let len = units[start..]
            .iter()
            .take_while(|&&u| !is_separator(u))
            .count();
        let end = start + len;
        let dot = u32::from('.');
        let drive = found == 0 && len == 2 && units[start + 1] == u32::from(':');
        if len > 0 && units[start..end] != [dot] && !drive {
            found += 1;
            if found == count {
                return part(&name, 0, end);
            }
        }
        start = end + 1;
    }
    name
}

/// The separator `name` uses; the system's if it has none.
pub fn separator(name: &RawText) -> char {
    match units(name).into_iter().find(|&u| is_separator(u)) {
        Some(unit) if unit == u32::from('/') => '/',
        Some(_) => '\\',
        None => MAIN_SEPARATOR,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(name: &str) -> RawText {
        RawText::Text(name.to_owned())
    }

    #[test]
    fn prefixes_follow_the_index_path() {
        for (name, count, expected) in [
            ("a/b/c", 1, "a"),
            ("a/b/c", 2, "a/b"),
            ("a/b/c/", 3, "a/b/c"),
            ("/a//b/c", 2, "a//b"),
            ("./a/./b", 1, "./a"),
            ("a\\b\\c", 2, "a\\b"),
            ("C:\\x\\y", 1, "C:\\x"),
            ("ö/ü/x", 2, "ö/ü"),
        ] {
            assert_eq!(prefix(&text(name), count), text(expected), "{name}");
        }
        let odd = RawText::from_bytes(b"\xe4/b/c");
        assert_eq!(prefix(&odd, 1), RawText::Bytes(b"\xe4".to_vec()));
        let wide = RawText::from_wide(&[0xd800, 47, 65]);
        assert_eq!(prefix(&wide, 1), RawText::Wide(vec![0xd800]));
        assert_eq!(separator(&text("a\\b")), '\\');
    }

    #[cfg(unix)]
    #[test]
    fn joining() {
        let odd = RawText::from_bytes(b"\xe4");
        let wide = RawText::from_wide(&[0xd800]);
        assert_eq!(join(&text("a"), &text("b")), Some(text("a/b")));
        assert_eq!(join(&text("a"), &odd), Some(RawText::from_bytes(b"a/\xe4")));
        assert_eq!(join(&odd, &text("b")), Some(RawText::from_bytes(b"\xe4/b")));
        assert_eq!(
            join(&text("a"), &wide),
            Some(RawText::from_wide(&[97, 47, 0xd800]))
        );
        assert_eq!(join(&odd, &wide), None);
        assert_eq!(trim(&text("//a/b/")), text("a/b"));
        assert_eq!(trim(&text("//")), text(""));
    }
}
