// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! File comments in `descript.ion` (upstream `TDescription`,
//! `doublecmd/src/udescr.pas`; the Total Commander / 4DOS format).
//!
//! One line per file: `name comment`, or `"name with spaces" comment`.
//! Line breaks inside a comment are stored as U+00A0 (upstream
//! `fdescredit.pas` `nbsp`). The file keeps its encoding (UTF-8, with or
//! without BOM, or UTF-16 with BOM) and line ends; a new file is UTF-8
//! with BOM (upstream `gDescWriteEncoding` default). Files in a legacy
//! code page are not changed: they are refused, not guessed.

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
};

/// The comment file's name.
pub const DESCRIPT_ION: &str = "descript.ion";

/// How a line break inside a comment is stored.
pub const LINE_BREAK: char = '\u{a0}';

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
}

/// A parsed `descript.ion`.
struct Descriptions {
    encoding: Encoding,
    crlf: bool,
    lines: Vec<String>,
}

fn decode(bytes: &[u8]) -> io::Result<Descriptions> {
    let utf16 = |rest: &[u8], le: bool| -> io::Result<String> {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| {
                if le {
                    u16::from_le_bytes(pair)
                } else {
                    u16::from_be_bytes(pair)
                }
            })
            .collect();
        String::from_utf16(&units).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    };
    let (encoding, text) = match bytes {
        [0xEF, 0xBB, 0xBF, rest @ ..] => (Encoding::Utf8Bom, utf8(rest)?),
        [0xFF, 0xFE, rest @ ..] => (Encoding::Utf16Le, utf16(rest, true)?),
        [0xFE, 0xFF, rest @ ..] => (Encoding::Utf16Be, utf16(rest, false)?),
        _ => (Encoding::Utf8, utf8(bytes)?),
    };
    let crlf = text.contains("\r\n");
    let lines = text
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    Ok(Descriptions {
        encoding,
        crlf,
        lines,
    })
}

fn utf8(bytes: &[u8]) -> io::Result<String> {
    String::from_utf8(bytes.to_vec()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "descript.ion is not in UTF-8 or UTF-16; it is left unchanged",
        )
    })
}

fn encode(descriptions: &Descriptions) -> Vec<u8> {
    let end = if descriptions.crlf { "\r\n" } else { "\n" };
    let mut text = String::new();
    for line in &descriptions.lines {
        text.push_str(line);
        text.push_str(end);
    }
    match descriptions.encoding {
        Encoding::Utf8 => text.into_bytes(),
        Encoding::Utf8Bom => [&[0xEF, 0xBB, 0xBF][..], text.as_bytes()].concat(),
        Encoding::Utf16Le => [0xFF, 0xFE]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect(),
        Encoding::Utf16Be => [0xFE, 0xFF]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_be_bytes))
            .collect(),
    }
}

/// Splits a line into its file name and comment (upstream `Find` and
/// `GetDescription`).
fn split(line: &str) -> Option<(&str, &str)> {
    if let Some(rest) = line.strip_prefix('"') {
        let end = rest.find("\" ")?;
        Some((&rest[..end], &rest[end + 2..]))
    } else {
        line.split_once(' ')
    }
}

impl Descriptions {
    /// The index of `name`'s line; the last one wins, as upstream.
    fn find(&self, name: &str) -> Option<usize> {
        self.lines
            .iter()
            .rposition(|line| split(line).is_some_and(|(file, _)| file == name))
    }
}

fn path_of(dir: &Path) -> PathBuf {
    dir.join(DESCRIPT_ION)
}

fn read(dir: &Path) -> io::Result<Option<Descriptions>> {
    match fs::read(path_of(dir)) {
        Ok(bytes) => decode(&bytes).map(Some),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// The comment of `name` in `dir`, with line breaks as `\n`.
pub fn read_comment(dir: &Path, name: &str) -> io::Result<Option<String>> {
    let Some(descriptions) = read(dir)? else {
        return Ok(None);
    };
    Ok(descriptions.find(name).and_then(|index| {
        split(&descriptions.lines[index]).map(|(_, comment)| comment.replace(LINE_BREAK, "\n"))
    }))
}

/// Every comment in `dir`'s `descript.ion` by file name, line breaks as
/// spaces, for a panel's Comment column; the last line of a name wins.
pub fn read_all(dir: &Path) -> io::Result<HashMap<String, String>> {
    let Some(descriptions) = read(dir)? else {
        return Ok(HashMap::new());
    };
    Ok(descriptions
        .lines
        .iter()
        .filter_map(|line| split(line))
        .map(|(name, comment)| (name.to_owned(), comment.replace(LINE_BREAK, " ")))
        .collect())
}

/// Sets the comment of `name` in `dir`; an empty comment removes it, and
/// the file goes when no comment is left (upstream `fdescredit.pas`,
/// `PrepareDescrFile`).
pub fn write_comment(dir: &Path, name: &str, comment: &str) -> io::Result<()> {
    let mut descriptions = read(dir)?.unwrap_or(Descriptions {
        encoding: Encoding::Utf8Bom,
        crlf: false,
        lines: Vec::new(),
    });
    let comment = comment
        .trim_end_matches('\n')
        .replace('\n', &LINE_BREAK.to_string());
    let line = line_for(name, &comment);
    match (descriptions.find(name), comment.is_empty()) {
        (Some(index), true) => {
            descriptions.lines.remove(index);
        }
        (Some(index), false) => descriptions.lines[index] = line,
        (None, true) => return Ok(()),
        (None, false) => descriptions.lines.push(line),
    }
    let path = path_of(dir);
    if descriptions.lines.is_empty() {
        return match fs::remove_file(&path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
    }
    fs::write(path, encode(&descriptions))
}

/// The line for `name` with `comment` (already in stored form).
fn line_for(name: &str, comment: &str) -> String {
    if name.contains(' ') {
        format!("\"{name}\" {comment}")
    } else {
        format!("{name} {comment}")
    }
}

/// Comments that follow files through an operation (upstream `TDescription`
/// with `gProcessComments`): changes are kept per folder and written by
/// [`Comments::save`]. A folder whose `descript.ion` cannot be read (legacy
/// code page) is left alone.
#[derive(Default)]
pub struct Comments {
    /// Per folder: its comments (`None`: unreadable), and whether changed.
    dirs: HashMap<PathBuf, (Option<Descriptions>, bool)>,
}

fn split_path(path: &Path) -> Option<(&Path, &str)> {
    Some((path.parent()?, path.file_name()?.to_str()?))
}

impl Comments {
    /// No changes yet.
    pub fn new() -> Self {
        Self::default()
    }

    fn dir(&mut self, dir: &Path) -> &mut (Option<Descriptions>, bool) {
        self.dirs.entry(dir.to_owned()).or_insert_with(|| {
            let descriptions = match read(dir) {
                Ok(found) => Some(found.unwrap_or(Descriptions {
                    encoding: Encoding::Utf8Bom,
                    crlf: false,
                    lines: Vec::new(),
                })),
                Err(err) => {
                    tracing::debug!(dir = %dir.display(), "comments left alone: {err}");
                    None
                }
            };
            (descriptions, false)
        })
    }

    /// Whether `dir`'s comments can be read, so that they will follow.
    pub fn readable(&mut self, dir: &Path) -> bool {
        self.dir(dir).0.is_some()
    }

    /// Takes `path`'s comment out (stored form), if any.
    fn take(&mut self, path: &Path) -> Option<String> {
        let (dir, name) = split_path(path)?;
        let (Some(d), changed) = self.dir(dir) else {
            return None;
        };
        let index = d.find(name)?;
        let line = d.lines.remove(index);
        *changed = true;
        split(&line).map(|(_, comment)| comment.to_owned())
    }

    /// `path`'s comment (stored form), if any.
    fn get(&mut self, path: &Path) -> Option<String> {
        let (dir, name) = split_path(path)?;
        let (Some(d), _) = self.dir(dir) else {
            return None;
        };
        let index = d.find(name)?;
        split(&d.lines[index]).map(|(_, comment)| comment.to_owned())
    }

    /// Sets `path`'s comment (stored form), replacing one it had.
    fn set(&mut self, path: &Path, comment: &str) {
        let Some((dir, name)) = split_path(path) else {
            return;
        };
        let (Some(d), changed) = self.dir(dir) else {
            return;
        };
        let line = line_for(name, comment);
        match d.find(name) {
            Some(index) => d.lines[index] = line,
            None => d.lines.push(line),
        }
        *changed = true;
    }

    /// A copy: `to` gets `from`'s comment (upstream `CopyDescription`).
    pub fn copy(&mut self, from: &Path, to: &Path) {
        if let Some(comment) = self.get(from) {
            self.set(to, &comment);
        }
    }

    /// A move or rename: the comment goes with it (`MoveDescription`,
    /// `Rename`).
    pub fn moved(&mut self, from: &Path, to: &Path) {
        if from == to {
            return;
        }
        if let Some(comment) = self.take(from) {
            self.set(to, &comment);
        }
    }

    /// Several renames at once (old, new), where a new name may be another
    /// item's old one (swaps): every comment is taken out first.
    pub fn moved_all(&mut self, pairs: &[(PathBuf, PathBuf)]) {
        let taken: Vec<(&Path, Option<String>)> = pairs
            .iter()
            .filter(|(from, to)| from != to)
            .map(|(from, to)| (to.as_path(), self.take(from)))
            .collect();
        for (to, comment) in taken {
            if let Some(comment) = comment {
                self.set(to, &comment);
            }
        }
    }

    /// A delete: the comment goes (`DeleteDescription`).
    pub fn remove(&mut self, path: &Path) {
        self.take(path);
    }

    /// `dir`'s `descript.ion` itself was deleted: forget what was read
    /// (upstream `Reset`), so saving does not bring it back.
    pub fn forget(&mut self, dir: &Path) {
        self.dirs.remove(dir);
    }

    /// Writes the changed folders; a folder left without comments loses
    /// its `descript.ion`. Errors are logged (upstream: `DCDebug`).
    pub fn save(self) {
        for (dir, (descriptions, changed)) in self.dirs {
            let (Some(d), true) = (descriptions, changed) else {
                continue;
            };
            let path = path_of(&dir);
            let result = if d.lines.is_empty() {
                match fs::remove_file(&path) {
                    Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                    result => result,
                }
            } else {
                fs::write(&path, encode(&d))
            };
            if let Err(err) = result {
                tracing::warn!(path = %path.display(), "comments not saved: {err}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_plain_and_quoted_names_last_one_wins() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(
            tmp.path().join(DESCRIPT_ION),
            "a.txt first\r\n\"my file.txt\" spaced name\r\na.txt second\u{a0}line\r\n",
        )
        .unwrap();
        let read = |name| read_comment(tmp.path(), name).unwrap();
        assert_eq!(read("a.txt").as_deref(), Some("second\nline"));
        assert_eq!(read("my file.txt").as_deref(), Some("spaced name"));
        assert_eq!(read("my"), None);
        assert_eq!(read("A.TXT"), None, "names are case-sensitive");
        let all = read_all(tmp.path()).unwrap();
        assert_eq!(all["a.txt"], "second line");
        assert_eq!(all["my file.txt"], "spaced name");
    }

    #[test]
    fn writing_keeps_encoding_and_line_ends_and_removes_empty_files() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join(DESCRIPT_ION);
        fs::write(&file, "\u{feff}b keep\r\na old\r\n").unwrap();
        write_comment(tmp.path(), "a", "new\ntwo lines").unwrap();
        write_comment(tmp.path(), "c d", "added").unwrap();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "\u{feff}b keep\r\na new\u{a0}two lines\r\n\"c d\" added\r\n"
        );
        for name in ["a", "b", "c d"] {
            write_comment(tmp.path(), name, "").unwrap();
        }
        assert!(!file.exists());
    }

    #[test]
    fn new_files_are_utf8_with_bom_and_utf16_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join(DESCRIPT_ION);
        write_comment(tmp.path(), "x", "é").unwrap();
        assert_eq!(fs::read(&file).unwrap(), "\u{feff}x é\n".as_bytes());
        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("y old\n".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        fs::write(&file, utf16).unwrap();
        write_comment(tmp.path(), "y", "ünï").unwrap();
        let bytes = fs::read(&file).unwrap();
        assert_eq!(&bytes[..2], &[0xFF, 0xFE]);
        assert_eq!(
            read_comment(tmp.path(), "y").unwrap().as_deref(),
            Some("ünï")
        );
    }

    #[test]
    fn legacy_code_pages_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join(DESCRIPT_ION);
        fs::write(&file, b"a caf\xe9\n").unwrap();
        let err = write_comment(tmp.path(), "a", "x").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&file).unwrap(), b"a caf\xe9\n");
    }

    #[test]
    fn comments_follow_copies_moves_and_deletes() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(b.join(DESCRIPT_ION), "\u{feff}old kept\n").unwrap();
        write_comment(&a, "f.txt", "one\ntwo").unwrap();
        write_comment(&a, "my g", "spaced").unwrap();
        write_comment(&a, "gone", "bye").unwrap();
        let mut comments = Comments::new();
        comments.copy(&a.join("f.txt"), &b.join("f copy.txt"));
        comments.moved(&a.join("my g"), &b.join("g"));
        comments.remove(&a.join("gone"));
        comments.copy(&a.join("none"), &b.join("none"));
        comments.save();
        let read = |dir: &Path, name| read_comment(dir, name).unwrap();
        assert_eq!(read(&b, "f copy.txt").as_deref(), Some("one\ntwo"));
        assert_eq!(read(&a, "f.txt").as_deref(), Some("one\ntwo"));
        assert_eq!(read(&b, "g").as_deref(), Some("spaced"));
        assert_eq!(read(&a, "my g"), None);
        assert_eq!(read(&a, "gone"), None);
        assert_eq!(read(&b, "old").as_deref(), Some("kept"));
        // The BOM file keeps its BOM.
        assert!(
            fs::read(b.join(DESCRIPT_ION))
                .unwrap()
                .starts_with(&[0xEF, 0xBB, 0xBF])
        );

        // The last comment going takes the file with it.
        let mut comments = Comments::new();
        comments.remove(&a.join("f.txt"));
        comments.save();
        assert!(!a.join(DESCRIPT_ION).exists());
    }

    #[test]
    fn unreadable_comment_files_are_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = [b'f', b' ', 0xE9, b'\n'];
        fs::write(tmp.path().join(DESCRIPT_ION), legacy).unwrap();
        let mut comments = Comments::new();
        comments.remove(&tmp.path().join("f"));
        comments.copy(&tmp.path().join("f"), &tmp.path().join("g"));
        comments.save();
        assert_eq!(fs::read(tmp.path().join(DESCRIPT_ION)).unwrap(), legacy);
    }

    #[test]
    fn swapped_names_swap_comments() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        write_comment(dir, "a", "was a").unwrap();
        write_comment(dir, "b", "was b").unwrap();
        let mut comments = Comments::new();
        comments.moved_all(&[
            (dir.join("a"), dir.join("b")),
            (dir.join("b"), dir.join("a")),
        ]);
        comments.save();
        assert_eq!(read_comment(dir, "b").unwrap().as_deref(), Some("was a"));
        assert_eq!(read_comment(dir, "a").unwrap().as_deref(), Some("was b"));
    }
}
