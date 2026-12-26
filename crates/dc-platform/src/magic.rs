// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! MIME types by content: the `magic` files of shared-mime-info
//! (freedesktop Shared MIME-info Database, "The magic files"). Upstream
//! does the same through `mime.cache`:
//! `doublecmd/src/platform/unix/mime/umimetype.pas`
//! (`mime_type_get_by_file`).

use std::{
    fs::File,
    io::{self, Read as _},
    path::Path,
    sync::OnceLock,
};

/// Never read more of a file than this, whatever the rules ask for.
const MAX_READ: usize = 256 * 1024;
/// How much of a file decides whether it is text.
const TEXT_SAMPLE: usize = 4096;

/// One test: `value` (under `mask`) at one of `range` offsets from
/// `offset`, and then one of `children`, if there are any.
#[derive(Debug, PartialEq, Eq)]
struct Rule {
    offset: usize,
    range: usize,
    value: Vec<u8>,
    mask: Option<Vec<u8>>,
    children: Vec<Rule>,
}

impl Rule {
    fn matches(&self, data: &[u8]) -> bool {
        self.found(data)
            && (self.children.is_empty() || self.children.iter().any(|c| c.matches(data)))
    }

    fn found(&self, data: &[u8]) -> bool {
        (self.offset..self.offset.saturating_add(self.range)).any_in(data, |at| match &self.mask {
            None => at.starts_with(&self.value),
            Some(mask) => {
                at.len() >= self.value.len()
                    && at
                        .iter()
                        .zip(&self.value)
                        .zip(mask)
                        .all(|((a, v), m)| a & m == v & m)
            }
        })
    }

    /// The last byte this rule can look at.
    fn extent(&self) -> usize {
        let own = self
            .offset
            .saturating_add(self.range)
            .saturating_add(self.value.len());
        self.children.iter().map(Rule::extent).fold(own, usize::max)
    }
}

/// Offsets tried in order, stopping at the end of the data.
trait AnyIn {
    fn any_in(self, data: &[u8], test: impl Fn(&[u8]) -> bool) -> bool;
}

impl AnyIn for std::ops::Range<usize> {
    fn any_in(self, data: &[u8], test: impl Fn(&[u8]) -> bool) -> bool {
        (self.start..self.end.min(data.len())).any(|at| test(&data[at..]))
    }
}

/// The rules of one MIME type.
#[derive(Debug, PartialEq, Eq)]
struct Section {
    priority: u32,
    mime: String,
    rules: Vec<Rule>,
}

/// The rules of all `magic` files, highest priority first.
#[derive(Debug, Default)]
pub(crate) struct Magic {
    sections: Vec<Section>,
    extent: usize,
}

/// Reads through the bytes of a `magic` file.
struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn eat(&mut self, byte: u8) -> bool {
        match self.0.split_first() {
            Some((&b, rest)) if b == byte => {
                self.0 = rest;
                true
            }
            _ => false,
        }
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(taken)
    }

    /// A decimal number; `None` if there is none.
    fn number(&mut self) -> Option<usize> {
        let digits = self.0.iter().take_while(|b| b.is_ascii_digit()).count();
        std::str::from_utf8(self.take(digits)?).ok()?.parse().ok()
    }

    fn skip_line(&mut self) {
        let end = self.0.iter().position(|&b| b == b'\n');
        self.0 = end.map_or(&[], |end| &self.0[end + 1..]);
    }

    /// `[indent]>offset=LLvalue[&mask][~word][+range]\n`
    fn rule(&mut self) -> Option<(usize, Rule)> {
        let indent = if self.0.first() == Some(&b'>') {
            0
        } else {
            self.number()?
        };
        if !self.eat(b'>') {
            return None;
        }
        let offset = self.number()?;
        if !self.eat(b'=') {
            return None;
        }
        let len = self.take(2)?;
        let len = usize::from(u16::from_be_bytes([len[0], len[1]]));
        let mut value = self.take(len)?.to_vec();
        let mut mask = match self.eat(b'&') {
            true => Some(self.take(len)?.to_vec()),
            false => None,
        };
        let word = if self.eat(b'~') { self.number()? } else { 1 };
        let range = if self.eat(b'+') { self.number()? } else { 1 };
        if !self.eat(b'\n') {
            return None;
        }
        // Numbers in the machine's own byte order are stored big-endian.
        if cfg!(target_endian = "little") && word > 1 {
            for bytes in std::iter::once(&mut value).chain(&mut mask) {
                bytes.chunks_mut(word).for_each(<[u8]>::reverse);
            }
        }
        let rule = Rule {
            offset,
            range,
            value,
            mask,
            children: Vec::new(),
        };
        Some((indent, rule))
    }
}

/// Puts `rule` below the last rule that is `indent` levels deep.
fn insert(rules: &mut Vec<Rule>, indent: usize, rule: Rule) {
    let mut level = rules;
    for _ in 0..indent {
        if level.is_empty() {
            break;
        }
        let last = level.len() - 1;
        level = &mut level[last].children;
    }
    level.push(rule);
}

/// The sections of one `magic` file; lines that make no sense are left out.
fn parse(bytes: &[u8]) -> Vec<Section> {
    let Some(rest) = bytes.strip_prefix(b"MIME-Magic\0\n") else {
        return Vec::new();
    };
    let mut cursor = Cursor(rest);
    let mut sections: Vec<Section> = Vec::new();
    while !cursor.0.is_empty() {
        if cursor.eat(b'[') {
            let end = cursor.0.iter().position(|&b| b == b'\n');
            let header = &cursor.0[..end.unwrap_or(cursor.0.len())];
            let header = String::from_utf8_lossy(header);
            if let Some((priority, mime)) = header.trim_end_matches(']').split_once(':') {
                sections.push(Section {
                    priority: priority.parse().unwrap_or(50),
                    mime: mime.to_owned(),
                    rules: Vec::new(),
                });
            }
            cursor.skip_line();
            continue;
        }
        match (cursor.rule(), sections.last_mut()) {
            (Some((indent, rule)), Some(section)) => insert(&mut section.rules, indent, rule),
            (Some(_), None) => {}
            (None, _) => cursor.skip_line(),
        }
    }
    sections
}

impl Magic {
    /// From the contents of `magic` files, the most important one first.
    pub(crate) fn from_files<'a>(files: impl IntoIterator<Item = &'a [u8]>) -> Self {
        let mut sections: Vec<Section> = files.into_iter().flat_map(parse).collect();
        sections.sort_by_key(|section| std::cmp::Reverse(section.priority));
        let extent = sections
            .iter()
            .flat_map(|section| &section.rules)
            .map(Rule::extent)
            .max()
            .unwrap_or(0);
        Self { sections, extent }
    }

    /// The desktop's database (read on first use).
    fn system() -> &'static Self {
        static MAGIC: OnceLock<Magic> = OnceLock::new();
        MAGIC.get_or_init(|| {
            let files: Vec<Vec<u8>> = crate::apps::data_dirs()
                .iter()
                .filter_map(|dir| std::fs::read(dir.join("mime/magic")).ok())
                .collect();
            Self::from_files(files.iter().map(Vec::as_slice))
        })
    }

    fn lookup(&self, data: &[u8]) -> Option<&str> {
        self.sections
            .iter()
            .find(|section| section.rules.iter().any(|rule| rule.matches(data)))
            .map(|section| section.mime.as_str())
    }

    /// The type of a file that starts with `data`: by the rules, else
    /// plain text if it looks like it (an empty file does), else a program
    /// if it may be executed. Upstream asks for the execute bit before
    /// text, but on FAT and NTFS mounts every file has it.
    fn mime_for_data(&self, data: &[u8], executable: bool) -> Option<&str> {
        self.lookup(data)
            .or_else(|| looks_like_text(data).then_some("text/plain"))
            .or_else(|| executable.then_some("application/x-executable"))
    }
}

/// No control characters besides those found in text files.
fn looks_like_text(data: &[u8]) -> bool {
    data[..data.len().min(TEXT_SAMPLE)]
        .iter()
        .all(|b| !matches!(b, 0..=7 | 0x0e..=0x1a | 0x1c..=0x1f | 0x7f))
}

/// The type of the regular file `path` by its content, if it can be told.
pub(crate) fn mime_for_content(path: &Path, executable: bool) -> io::Result<Option<String>> {
    let magic = Magic::system();
    let limit = magic.extent.clamp(TEXT_SAMPLE, MAX_READ);
    let mut data = Vec::new();
    File::open(path)?
        .take(limit as u64)
        .read_to_end(&mut data)?;
    Ok(magic.mime_for_data(&data, executable).map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn magic(body: &[u8]) -> Magic {
        let mut file = b"MIME-Magic\0\n".to_vec();
        file.extend_from_slice(body);
        Magic::from_files([file.as_slice()])
    }

    #[test]
    fn priorities_offsets_and_ranges() {
        let m = magic(
            b"[40:a/low]\n>0=\0\x02AB\n[80:a/high]\n>0=\0\x03ABC\n[50:a/range]\n>2=\0\x02ZZ+4\n",
        );
        assert_eq!(m.lookup(b"ABx"), Some("a/low"));
        assert_eq!(m.lookup(b"ABC"), Some("a/high"));
        assert_eq!(m.lookup(b"..ZZ"), Some("a/range"));
        assert_eq!(m.lookup(b".....ZZ"), Some("a/range"));
        assert_eq!(m.lookup(b"......ZZ"), None, "past the range");
        assert_eq!(m.lookup(b"A"), None, "shorter than the value");
        assert_eq!(m.extent, 8);
    }

    #[test]
    fn nested_rules_need_a_child() {
        let m = magic(b"[50:a/b]\n>0=\0\x01A\n1>1=\0\x01B\n2>2=\0\x01C\n1>1=\0\x01D\n");
        assert_eq!(m.lookup(b"ABC"), Some("a/b"));
        assert_eq!(m.lookup(b"AD"), Some("a/b"));
        assert_eq!(m.lookup(b"ABx"), None);
        assert_eq!(m.lookup(b"A"), None);
    }

    #[test]
    fn masks_word_sizes_and_newlines_in_values() {
        let m = magic(
            b"[50:a/mask]\n>0=\0\x02\x10\x0a&\xf0\xff\n[50:a/host]\n>0=\0\x02\x12\x34~2\n[50:a/after]\n>0=\0\x01Q\n",
        );
        assert_eq!(m.lookup(b"\x1f\x0a"), Some("a/mask"));
        assert_eq!(m.lookup(&0x1234u16.to_ne_bytes()), Some("a/host"));
        assert_eq!(m.lookup(b"Q"), Some("a/after"));
    }

    #[test]
    fn broken_files_do_no_harm() {
        assert!(parse(b"something else").is_empty());
        let m = magic(b">0=\0\x01A\n[50:a/b]\nnonsense\n>0=\0\x01B\n>0=\xff\xffcut");
        assert_eq!(m.lookup(b"B"), Some("a/b"));
        assert_eq!(m.lookup(b"A"), None);
    }

    #[test]
    fn text_then_programs() {
        let m = magic(b"[50:a/b]\n>0=\0\x02#!\n");
        assert_eq!(m.mime_for_data(b"#!x", true), Some("a/b"));
        assert_eq!(m.mime_for_data(b"", false), Some("text/plain"));
        assert_eq!(
            m.mime_for_data("gr\u{fc}n\r\n".as_bytes(), true),
            Some("text/plain")
        );
        assert_eq!(m.mime_for_data(b"\0\x01", false), None);
        assert_eq!(
            m.mime_for_data(b"\0\x01", true),
            Some("application/x-executable")
        );
    }
}
