// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The columns a file system plugin proposes (upstream
//! `WfxContentGetDefaultView`, `ConvertString` and `ConvertFunction`,
//! `doublecmd/src/uwfxmodule.pas`). Its text is not trusted: what does not
//! fit together is left out.

use serde::{Deserialize, Serialize};

/// No column is wider.
const MAX_WIDTH: u32 = 2000;
/// No view has more columns.
const MAX_COLUMNS: usize = 100;
/// Upstream takes the system's format, which may be a 12 hour one.
const TIME_FORMAT: &str = "hh:nn:ss";

/// A column that a file system plugin proposes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewColumn {
    /// The header. Empty for the first two, name and extension, which the
    /// app names.
    pub title: String,
    /// What it shows, as in the column sets: text and functions such as
    /// `[DC().GETFILETIME{}]`, or `[Plugin(FS).field{unit}]` for a field of
    /// this plugin.
    pub func: String,
    /// In pixels, not scaled; never 0.
    pub width: u32,
    /// Aligned to the right.
    pub right: bool,
}

/// The columns from the parts of `FsContentGetDefaultView`: name and
/// extension, for which there is only a width, and those of the plugin. A
/// view without the name is none.
pub fn columns(contents: &str, headers: &str, widths: &str) -> Vec<ViewColumn> {
    let fixed = ["GETFILENAMENOEXT", "GETFILEEXT"]
        .map(|function| (format!("[DC().{function}{{}}]"), String::new()));
    let own = items(contents)
        .into_iter()
        .map(|content| function(&content))
        .zip(items(headers));
    let columns: Vec<_> = fixed
        .into_iter()
        .chain(own)
        .zip(widths.split(',').map(width))
        .take(MAX_COLUMNS)
        .collect();
    if columns.first().is_none_or(|(_, width)| width.is_none()) {
        return Vec::new();
    }
    columns
        .into_iter()
        .filter(|((func, _), _)| !func.trim().is_empty())
        .filter_map(|((func, title), width)| {
            let (width, right) = width?;
            Some(ViewColumn {
                title,
                func,
                width,
                right,
            })
        })
        .collect()
}

/// The parts of `text` between the two characters `\n`, where `\\` is one
/// `\` (`ConvertString`).
fn items(text: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut item = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('\\', Some('\\')) => {
                chars.next();
                item.push('\\');
            }
            ('\\', Some('n')) => {
                chars.next();
                items.push(std::mem::take(&mut item));
            }
            _ => item.push(c),
        }
    }
    items.push(item);
    items
}

/// A width, negative for a column aligned to the right. `None` if it is no
/// number, or 0.
fn width(text: &str) -> Option<(u32, bool)> {
    let text = text.trim();
    let (digits, right) = match text.strip_prefix('-') {
        Some(digits) => (digits, true),
        None => (text, false),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Only fails because it is too large.
    let width = digits.parse().unwrap_or(MAX_WIDTH).min(MAX_WIDTH);
    (width > 0).then_some((width, right))
}

/// Translates each `[=…]` in `text` (`ConvertFunction`, which only knows
/// texts that are one such function).
fn function(text: &str) -> String {
    let mut result = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("[=") {
        result.push_str(before);
        let Some((field, after)) = after.split_once(']') else {
            return result;
        };
        if let Some(function) = field_function(field) {
            result.push_str(&function);
        }
        rest = after;
    }
    result + rest
}

/// `plugin.field` or `plugin.field.unit`, where the unit may have dots.
/// `None` for fields of other plugins, which know nothing of these files.
fn field_function(text: &str) -> Option<String> {
    let (plugin, field) = text.split_once('.')?;
    let (field, unit) = field.split_once('.').unwrap_or((field, ""));
    if field.is_empty() {
        return None;
    }
    if plugin.eq_ignore_ascii_case("<fs>") {
        return Some(format!("[Plugin(FS).{field}{{{unit}}}]"));
    } else if !plugin.eq_ignore_ascii_case("tc") {
        return None;
    }
    let (field, unit) = match (&*field.to_lowercase(), unit) {
        ("writedate", _) => ("GETFILETIME", unit),
        ("writetime", "") => ("GETFILETIME", TIME_FORMAT),
        ("writetime", _) => ("GETFILETIME", unit),
        ("attributestr", _) => ("GETFILEATTR", unit),
        ("size", "") => ("GETFILESIZE", ""),
        ("size", _) => {
            let unit = match &*unit.to_lowercase() {
                "bytes" => "BYTE",
                "kbytes" => "KILO",
                "mbytes" => "MEGA",
                "gbytes" => "GIGA",
                _ => "FLOAT",
            };
            ("GETFILESIZE", unit)
        }
        _ => (field, unit),
    };
    Some(format!("[DC().{field}{{{unit}}}]"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Title, function and width, negative if aligned to the right; without
    /// the first two.
    fn own(contents: &str, headers: &str, widths: &str) -> Vec<(String, String, i32)> {
        let columns = columns(contents, headers, &format!("100,30,{widths}"));
        assert_eq!(columns[0].func, "[DC().GETFILENAMENOEXT{}]");
        assert_eq!(columns[1].func, "[DC().GETFILEEXT{}]");
        assert!(columns[..2].iter().all(|column| column.title.is_empty()));
        let signed = |column: &ViewColumn| {
            let width = column.width as i32;
            if column.right { -width } else { width }
        };
        columns[2..]
            .iter()
            .map(|column| (column.title.clone(), column.func.clone(), signed(column)))
            .collect()
    }

    fn column(title: &str, func: &str, width: i32) -> (String, String, i32) {
        (title.into(), func.into(), width)
    }

    #[test]
    fn items_are_split() {
        assert_eq!(items(r"a\nbc\nd"), ["a", "bc", "d"]);
        assert_eq!(items(r"a\\nb\\"), [r"a\nb\"]);
        assert_eq!(items(r"a\x\"), [r"a\x\"]);
        assert_eq!(items(r"ä\n\nü\n"), ["ä", "", "ü", ""]);
        assert_eq!(items("ab"), ["ab"]);
        assert_eq!(items(""), [""]);
    }

    #[test]
    fn functions() {
        for (text, expected) in [
            ("[=<fs>.Size]", "[Plugin(FS).Size{}]"),
            ("[=<FS>.Größe.kB]", "[Plugin(FS).Größe{kB}]"),
            ("[=<fs>.date.dd.mm.yyyy]", "[Plugin(FS).date{dd.mm.yyyy}]"),
            ("[=tc.size]", "[DC().GETFILESIZE{}]"),
            ("[=TC.Size.Bytes]", "[DC().GETFILESIZE{BYTE}]"),
            ("[=tc.size.kbytes]", "[DC().GETFILESIZE{KILO}]"),
            ("[=tc.size.mbytes]", "[DC().GETFILESIZE{MEGA}]"),
            ("[=tc.size.gbytes]", "[DC().GETFILESIZE{GIGA}]"),
            ("[=tc.size.bkM2]", "[DC().GETFILESIZE{FLOAT}]"),
            ("[=tc.writedate]", "[DC().GETFILETIME{}]"),
            ("[=tc.writedate.d.m.y]", "[DC().GETFILETIME{d.m.y}]"),
            ("[=tc.writetime]", "[DC().GETFILETIME{hh:nn:ss}]"),
            ("[=tc.writetime.hh:nn]", "[DC().GETFILETIME{hh:nn}]"),
            ("[=tc.attributestr]", "[DC().GETFILEATTR{}]"),
            ("[=tc.other.x]", "[DC().other{x}]"),
            ("[DC().GETFILEOWNER{}]", "[DC().GETFILEOWNER{}]"),
            // More than one, and text around them.
            (
                "a [=<fs>.x] b [=tc.size] c",
                "a [Plugin(FS).x{}] b [DC().GETFILESIZE{}] c",
            ),
            ("ab", "ab"),
            // Nothing that could be asked for.
            ("[=]", ""),
            ("[=x]", ""),
            ("[=<fs>]", ""),
            ("[=<fs>.]", ""),
            ("[=other.field]", ""),
            ("[=tc.size", ""),
        ] {
            assert_eq!(function(text), expected, "{text}");
        }
    }

    #[test]
    fn widths() {
        for (text, expected) in [
            ("5", Some((5, false))),
            (" -70 ", Some((70, true))),
            ("2000", Some((2000, false))),
            ("2001", Some((2000, false))),
            ("-99999999999999999999", Some((2000, true))),
            ("-2147483648", Some((2000, true))),
        ] {
            assert_eq!(width(text), expected, "{text}");
        }
        for text in ["", "-", "--5", "0", "-0", "x", "5x", "1.5", "$5", "٣"] {
            assert_eq!(width(text), None, "{text}");
        }
    }

    #[test]
    fn a_view() {
        let contents = r"[=<fs>.Kind]\n[=tc.size]\nx";
        assert_eq!(
            own(contents, r"Kind\nSize\\\nX", "80,-60,9"),
            [
                column("Kind", "[Plugin(FS).Kind{}]", 80),
                column(r"Size\", "[DC().GETFILESIZE{}]", -60),
                column("X", "x", 9),
            ]
        );
        // The first two can be aligned too.
        let columns = columns("", "", "-100,30");
        assert_eq!(columns.len(), 2);
        assert!(columns[0].right && !columns[1].right);
    }

    #[test]
    fn what_does_not_match_is_left_out() {
        let names = |contents, headers, widths| -> Vec<String> {
            let own = own(contents, headers, widths);
            own.into_iter().map(|(title, ..)| title).collect()
        };
        assert_eq!(names(r"a\nb", r"A\nB\nC", "1,2,3"), ["A", "B"]);
        assert_eq!(names(r"a\nb\nc", r"A\nB", "1,2,3"), ["A", "B"]);
        assert_eq!(names(r"a\nb\nc", r"A\nB\nC", "1"), ["A"]);
        // The others keep their places.
        assert_eq!(names(r"a\nb\nc", r"A\nB\nC", "1,x,3"), ["A", "C"]);
        assert_eq!(names(r"a\n\nc", r"A\nB\nC", "1,2,3"), ["A", "C"]);
        assert_eq!(names(r"a\n[=x.y]\nc", r"A\n\n", "1,2,3"), ["A", ""]);
        assert!(names("", "", "").is_empty());
    }

    #[test]
    fn strange_views() {
        assert!(columns("a", "A", "").is_empty());
        assert!(columns("a", "A", "x,1,1").is_empty(), "no name");
        let without_ext = columns("a", "A", "100,0,50");
        assert_eq!(without_ext.len(), 2);
        assert_eq!(without_ext[1].title, "A");
        let (many, ones) = (r"a\n".repeat(1365), "1,".repeat(2048));
        assert_eq!(columns(&many, &many, &ones).len(), MAX_COLUMNS);
    }
}
