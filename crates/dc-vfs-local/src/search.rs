// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Find Files on local disks (upstream `TFindThread`,
//! `doublecmd/src/ufindthread.pas`, and the checks in
//! `doublecmd/src/ufindfiles.pas`).
//!
//! The walk lists each directory, checks every entry (directories too) by
//! name, date, size and attributes and, for files, by content; then goes
//! into subdirectories within the depth that are not excluded. Results
//! stream to a callback; the walk is cancellable through a [`Control`].
//!
//! Upstream rules kept: a mask without `*` or `?` matches part of the name
//! when "partial name" is on (`abc` becomes `*abc*`); excluded folders
//! match by name, by path relative to the start, or by absolute path;
//! links to directories are followed only on request, with cycles cut;
//! the text is searched in every chosen encoding; empty files and
//! directories never match a text search, also with "not containing".
//!
//! Also ported: duplicates (`CheckDuplicate`), entries of archives
//! through an [`ArchiveReader`] (`FindInArchive`) and in-place replace
//! (`FileReplaceString`); see ADR-000055 for the differences.
//!
//! Differences: an attribute type letter (`d`, `r`, `l`, …) tests the file
//! type itself (upstream tests mode bits, so a link also counts as a
//! regular file); with a size limit, directories do not match (upstream
//! compares a directory's own block size). Case-insensitive and whole-word
//! text search runs on decoded text with `regex`, so a match may not span
//! more than 64 KiB of a regular expression's line.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use dc_core::{Control, EntryKind, FileEntry, MaskList};
use encoding_rs::Encoding;
use regex::Regex;

use crate::stat_entry;

/// What to look for.
#[derive(Clone, Debug, Default)]
pub struct SearchQuery {
    /// Where the walk starts.
    pub start: PathBuf,
    /// File masks (`*.txt;*.md`, `|` excludes), or a regular expression
    /// when `regex_names`. Empty means all names.
    pub masks: String,
    /// Masks (or a regular expression) for names that are left out.
    pub exclude_files: String,
    /// `;`-separated masks of folders not to enter: names, paths relative
    /// to the start, or absolute paths.
    pub exclude_dirs: String,
    /// Masks are regular expressions (upstream `RegExp`).
    pub regex_names: bool,
    /// A mask without wildcards matches part of a name
    /// (`IsPartialNameSearch`).
    pub partial_names: bool,
    /// Subfolder levels to search below the start; `None` for all.
    pub depth: Option<u32>,
    /// Follow links to directories (`FollowSymLinks`).
    pub follow_links: bool,
    /// Attribute pattern, upstream syntax: `d+ur-` (has, has not), `!`
    /// negates, `|` separates alternatives; octal numbers are mode bits.
    pub attributes: String,
    /// Modified at or after.
    pub modified_from: Option<SystemTime>,
    /// Modified at or before.
    pub modified_to: Option<SystemTime>,
    /// At least this many bytes.
    pub size_min: Option<u64>,
    /// At most this many bytes.
    pub size_max: Option<u64>,
    /// Text in the files.
    pub text: Option<TextQuery>,
    /// Also look inside archives (`FindInArchives`); needs a reader from
    /// [`Searcher::with_archives`].
    pub archives: bool,
    /// Report only files that have duplicates (`Duplicates`).
    pub duplicates: Option<DuplicateQuery>,
}

/// What makes two files duplicates (upstream `DuplicateName`,
/// `DuplicateSize`, `DuplicateHash`, `DuplicateContent`). Hash and
/// content imply the size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DuplicateQuery {
    /// Same name (case-sensitive, as file names here).
    pub name: bool,
    /// Same size.
    pub size: bool,
    /// Same SHA-256 of the content.
    pub hash: bool,
    /// Same content, compared byte by byte.
    pub content: bool,
}

/// Text to find inside files.
#[derive(Clone, Debug, Default)]
pub struct TextQuery {
    /// The text, a regular expression with `regex`, or hex bytes with
    /// `hex` (`48 65 6c` or `48656c`).
    pub text: String,
    /// Match case.
    pub case_sensitive: bool,
    /// Only whole words.
    pub whole_word: bool,
    /// The text is a regular expression (`TextRegExp`).
    pub regex: bool,
    /// Find files that do not contain it (`NotContainingText`).
    pub not_containing: bool,
    /// The text is hex bytes (`HexValue`); encodings are ignored.
    pub hex: bool,
    /// Encoding labels to search in (`utf-8`, `utf-16le`, `windows-1252`,
    /// …); empty means UTF-8.
    pub encodings: Vec<String>,
    /// Replace every match with this in the files found
    /// (`IsReplaceText`); `$1` names a group with `regex`. Not with `hex`
    /// or `not_containing`, and never inside archives.
    pub replace: Option<String>,
}

/// Something the walk reports.
#[derive(Clone, Debug)]
pub enum SearchEvent {
    /// A directory is being searched.
    Directory(PathBuf),
    /// A match.
    Found {
        /// Its full path; for an entry inside an archive, the archive's.
        path: PathBuf,
        /// The path inside the archive at `path` (no leading `/`).
        inner: Option<String>,
        /// Its `lstat` data (or the archive's data on the entry).
        entry: FileEntry,
        /// With duplicates: the group, counted from 1 in the order the
        /// groups got their second file. The group's first file is
        /// reported just before the second one.
        group: Option<u32>,
    },
}

/// Totals of a finished search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchStats {
    /// Entries checked.
    pub scanned: u64,
    /// Matches.
    pub found: u64,
    /// Entries or directories that could not be read.
    pub errors: u64,
    /// Files whose text was replaced.
    pub replaced: u64,
}

/// Why a search cannot run.
#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    /// The start folder cannot be read.
    #[error("{}: {source}", path.display())]
    Start {
        /// The folder.
        path: PathBuf,
        /// Why.
        source: io::Error,
    },
    /// A regular expression does not compile.
    #[error("invalid regular expression: {0}")]
    Regex(String),
    /// An encoding label is unknown.
    #[error("unknown encoding: {0}")]
    Encoding(String),
    /// The hex text is not hex.
    #[error("invalid hex value: {0}")]
    Hex(String),
    /// Replace cannot be combined with hex or "not containing".
    #[error(
        "text can only be replaced in plain or regular-expression searches for files containing it"
    )]
    Replace,
    /// A [`FileIndex`] failed, or cannot do what the query wants.
    #[error("{0}")]
    Index(String),
    /// A [`FileCondition`] cannot be checked.
    #[error("{0}")]
    Condition(String),
    /// Cancelled.
    #[error("cancelled")]
    Aborted,
}

/// File type values of the attribute letters (upstream
/// `UnixAttrStrToFileAttr`).
const TYPES: [(&str, u32); 7] = [
    ("f", 0o010000),
    ("c", 0o020000),
    ("d", 0o040000),
    ("b", 0o060000),
    ("r", 0o100000),
    ("l", 0o120000),
    ("s", 0o140000),
];
const PERMISSIONS: [(&str, u32); 12] = [
    ("ur", 0o400),
    ("uw", 0o200),
    ("ux", 0o100),
    ("gr", 0o040),
    ("gw", 0o020),
    ("gx", 0o010),
    ("or", 0o004),
    ("ow", 0o002),
    ("ox", 0o001),
    ("us", 0o4000),
    ("gs", 0o2000),
    ("sb", 0o1000),
];

/// One `|` alternative of an attribute pattern.
#[derive(Debug, Default, PartialEq, Eq)]
struct AttrCheck {
    have: u32,
    have_not: u32,
    kind: Option<u32>,
    kind_not: Vec<u32>,
    /// The same for Windows attributes, from letters like `r+h-`.
    windows_have: u32,
    windows_have_not: u32,
    negated: bool,
}

impl AttrCheck {
    fn matches_windows(&self, attributes: u32) -> bool {
        let ok = attributes & self.windows_have == self.windows_have
            && attributes & self.windows_have_not == 0;
        ok != self.negated
    }

    fn matches(&self, mode: u32) -> bool {
        let kind = mode & 0o170000;
        let ok = mode & self.have == self.have
            && mode & self.have_not == 0
            && self.kind.is_none_or(|k| k == kind)
            && !self.kind_not.contains(&kind);
        ok != self.negated
    }
}

fn parse_attributes(pattern: &str) -> Vec<AttrCheck> {
    pattern
        .split('|')
        .filter(|part| !part.trim().is_empty())
        .map(|part| {
            let mut check = AttrCheck::default();
            let mut token = String::new();
            for (i, c) in part.chars().enumerate() {
                match c {
                    '+' | '-' => {
                        let have = c == '+';
                        if let Some(&(.., bit)) = dc_core::entry::WINDOWS_ATTRIBUTES
                            .iter()
                            .find(|(letter, ..)| token.chars().eq([*letter]))
                        {
                            match have {
                                true => check.windows_have |= bit,
                                false => check.windows_have_not |= bit,
                            }
                        }
                        if let Some(&(_, kind)) = TYPES.iter().find(|(s, _)| *s == token) {
                            if have {
                                check.kind = Some(kind);
                            } else {
                                check.kind_not.push(kind);
                            }
                        } else {
                            let bits = PERMISSIONS
                                .iter()
                                .find(|(s, _)| *s == token)
                                .map(|&(_, bits)| bits)
                                .or_else(|| u32::from_str_radix(&token, 8).ok())
                                .unwrap_or(0);
                            if have {
                                check.have |= bits;
                            } else {
                                check.have_not |= bits;
                            }
                        }
                        token.clear();
                    }
                    '!' if i == 0 => check.negated = true,
                    ' ' | '!' => token.clear(),
                    c => token.push(c),
                }
            }
            check
        })
        .collect()
}

/// Upstream `FileMaskOptionsToChecks`: masks without wildcards match part
/// of the name.
fn partial(masks: &str) -> String {
    let wrap = |part: &str| -> String {
        part.split(';')
            .map(|mask| {
                if mask.is_empty() || mask.contains(['*', '?']) {
                    mask.to_owned()
                } else {
                    format!("*{mask}*")
                }
            })
            .collect::<Vec<_>>()
            .join(";")
    };
    match masks.split_once('|') {
        Some((include, exclude)) => format!("{}|{}", wrap(include), wrap(exclude)),
        None => wrap(masks),
    }
}

enum NameMatcher {
    Masks {
        include: MaskList,
        exclude: Option<MaskList>,
    },
    Regex {
        include: Option<Regex>,
        exclude: Option<Regex>,
    },
}

impl NameMatcher {
    fn matches(&self, name: &str) -> bool {
        match self {
            Self::Masks { include, exclude } => {
                include.matches(name) && !exclude.as_ref().is_some_and(|e| e.matches(name))
            }
            Self::Regex { include, exclude } => {
                include.as_ref().is_none_or(|r| r.is_match(name))
                    && !exclude.as_ref().is_some_and(|r| r.is_match(name))
            }
        }
    }
}

fn regex(pattern: &str) -> Result<Regex, SearchError> {
    Regex::new(pattern).map_err(|err| SearchError::Regex(err.to_string()))
}

/// How one encoding is searched.
enum Needle {
    /// Exact bytes (hex, or case-sensitive plain text); `replace` is the
    /// replacement in the same encoding.
    Bytes {
        bytes: Vec<u8>,
        replace: Option<Vec<u8>>,
    },
    /// A regular expression over decoded text; `keep` is how many
    /// characters of a chunk's end to carry into the next one (`None`:
    /// from the last line break).
    Decoded {
        encoding: &'static Encoding,
        regex: Regex,
        keep: Option<usize>,
        /// The replacement and whether `$` groups expand in it.
        replace: Option<(String, bool)>,
    },
}

/// Largest tail carried between chunks for a regular expression.
const MAX_CARRY: usize = 64 * 1024;
const CHUNK: usize = 256 * 1024;

fn parse_hex(text: &str) -> Result<Vec<u8>, SearchError> {
    let digits: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if digits.is_empty()
        || !digits.len().is_multiple_of(2)
        || !digits.chars().all(|c| c.is_ascii_hexdigit())
    {
        return Err(SearchError::Hex(text.to_owned()));
    }
    (0..digits.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&digits[i..i + 2], 16))
        .collect::<Result<_, _>>()
        .map_err(|_| SearchError::Hex(text.to_owned()))
}

fn encode(text: &str, encoding: &'static Encoding) -> Option<Vec<u8>> {
    if encoding == encoding_rs::UTF_16LE {
        return Some(text.encode_utf16().flat_map(u16::to_le_bytes).collect());
    }
    if encoding == encoding_rs::UTF_16BE {
        return Some(text.encode_utf16().flat_map(u16::to_be_bytes).collect());
    }
    let (bytes, _, unmappable) = encoding.encode(text);
    (!unmappable).then(|| bytes.into_owned())
}

fn needles(query: &TextQuery) -> Result<Vec<Needle>, SearchError> {
    if query.replace.is_some() && (query.hex || query.not_containing) {
        return Err(SearchError::Replace);
    }
    if query.hex {
        return Ok(vec![Needle::Bytes {
            bytes: parse_hex(&query.text)?,
            replace: None,
        }]);
    }
    let labels: Vec<&str> = if query.encodings.is_empty() {
        vec!["utf-8"]
    } else {
        query.encodings.iter().map(String::as_str).collect()
    };
    let mut needles = Vec::new();
    for label in labels {
        let encoding = Encoding::for_label(label.trim().as_bytes())
            .ok_or_else(|| SearchError::Encoding(label.to_owned()))?;
        if query.case_sensitive && !query.whole_word && !query.regex {
            // Text the encoding cannot represent is in no such file.
            if let Some(bytes) = encode(&query.text, encoding) {
                let replace = match &query.replace {
                    // A replacement the encoding cannot hold is not written.
                    Some(text) => match encode(text, encoding) {
                        Some(bytes) => Some(bytes),
                        None => continue,
                    },
                    None => None,
                };
                needles.push(Needle::Bytes { bytes, replace });
            }
            continue;
        }
        let mut pattern = if query.regex {
            query.text.clone()
        } else {
            regex::escape(&query.text)
        };
        if query.whole_word {
            pattern = format!(r"\b(?:{pattern})\b");
        }
        if !query.case_sensitive {
            pattern = format!("(?i){pattern}");
        }
        let keep = (!query.regex).then(|| query.text.chars().count() + 1);
        needles.push(Needle::Decoded {
            encoding,
            regex: regex(&pattern)?,
            keep,
            replace: query.replace.clone().map(|text| (text, query.regex)),
        });
    }
    Ok(needles)
}

fn read_full(file: &mut dyn Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(filled)
}

/// The running state of one needle over a stream.
enum Scan<'a> {
    Bytes {
        finder: Box<memchr::memmem::Finder<'a>>,
        window: Vec<u8>,
    },
    Decoded {
        needle: &'a Needle,
        decoder: encoding_rs::Decoder,
        text: String,
    },
}

impl<'a> Scan<'a> {
    fn new(needle: &'a Needle) -> Self {
        match needle {
            Needle::Bytes { bytes, .. } => Self::Bytes {
                finder: Box::new(memchr::memmem::Finder::new(bytes)),
                window: Vec::new(),
            },
            Needle::Decoded { encoding, .. } => Self::Decoded {
                needle,
                decoder: encoding.new_decoder_without_bom_handling(),
                text: String::new(),
            },
        }
    }

    /// Feeds the next `data`; `last` with the stream's end. True on a
    /// match.
    fn feed(&mut self, data: &[u8], last: bool) -> bool {
        match self {
            Self::Bytes { finder, window } => {
                let len = finder.needle().len();
                if len == 0 {
                    return false;
                }
                window.extend_from_slice(data);
                if finder.find(window).is_some() {
                    return true;
                }
                window.drain(..window.len().saturating_sub(len - 1));
                false
            }
            Self::Decoded {
                needle,
                decoder,
                text,
            } => {
                let Needle::Decoded { regex, keep, .. } = needle else {
                    return false;
                };
                if let Some(extra) = decoder.max_utf8_buffer_length(data.len()) {
                    text.reserve(extra);
                }
                let _ = decoder.decode_to_string(data, text, last);
                if regex.is_match(text) {
                    return true;
                }
                if last {
                    return false;
                }
                let from = match keep {
                    Some(chars) => text
                        .char_indices()
                        .rev()
                        .nth(chars.saturating_sub(1))
                        .map_or(0, |(i, _)| i),
                    None => text.rfind('\n').map_or(0, |i| i + 1),
                };
                let mut from = from.max(text.len().saturating_sub(MAX_CARRY));
                while !text.is_char_boundary(from) {
                    from += 1;
                }
                text.drain(..from);
                false
            }
        }
    }
}

/// Reads `data` once and runs every needle over it; the index of the
/// first needle that matches.
fn scan(
    data: &mut dyn Read,
    needles: &[Needle],
    control: &Control,
) -> Result<io::Result<Option<usize>>, SearchError> {
    let mut scans: Vec<Scan> = needles.iter().map(Scan::new).collect();
    let mut chunk = vec![0u8; CHUNK];
    loop {
        control.check().map_err(|_| SearchError::Aborted)?;
        let n = match read_full(data, &mut chunk) {
            Ok(n) => n,
            Err(err) => return Ok(Err(err)),
        };
        let last = n < chunk.len();
        if let Some(index) = scans.iter_mut().position(|s| s.feed(&chunk[..n], last)) {
            return Ok(Ok(Some(index)));
        }
        if last {
            return Ok(Ok(None));
        }
    }
}

fn replace_bytes(data: &[u8], needle: &[u8], with: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut rest = data;
    while let Some(at) = memchr::memmem::find(rest, needle) {
        out.extend_from_slice(&rest[..at]);
        out.extend_from_slice(with);
        rest = &rest[at + needle.len()..];
    }
    out.extend_from_slice(rest);
    out
}

impl Needle {
    /// Replaces every match in `data` (upstream `FileReplaceString`); the
    /// new content, `Ok(None)` when nothing changes or there is nothing to
    /// replace with.
    fn replace_in(&self, data: &[u8]) -> Result<Option<Vec<u8>>, String> {
        let out = match self {
            Self::Bytes {
                bytes,
                replace: Some(with),
            } => replace_bytes(data, bytes, with),
            Self::Decoded {
                encoding,
                regex,
                replace: Some((with, expand)),
                ..
            } => {
                // Bytes that are not text in the encoding would be lost.
                let text = encoding
                    .decode_without_bom_handling_and_without_replacement(data)
                    .ok_or_else(|| format!("not {} text", encoding.name()))?;
                let replaced = if *expand {
                    regex.replace_all(&text, with.as_str())
                } else {
                    regex.replace_all(&text, regex::NoExpand(with))
                };
                encode(&replaced, encoding)
                    .ok_or_else(|| format!("the result does not fit {}", encoding.name()))?
            }
            _ => return Ok(None),
        };
        Ok((out != data).then_some(out))
    }
}

/// The callback of [`ArchiveReader::for_each`]: an entry's path inside
/// the archive, its data on the entry and maybe a reader of its content;
/// returns `false` to stop.
pub type EntryVisitor<'a> =
    dyn FnMut(&str, &FileEntry, Option<&mut dyn Read>) -> io::Result<bool> + 'a;

/// Reads the text of documents such as `.docx`, for
/// [`Searcher::with_documents`]; implemented by the archive crate, which
/// depends on this one.
pub trait DocumentReader: Send + Sync {
    /// Whether `path` names a document this reader reads.
    fn is_document(&self, path: &Path) -> bool;

    /// Its text; what is read so far when `control` is cancelled.
    fn text(&self, path: &Path, control: &Control) -> io::Result<String>;
}

/// Reads archives for [`SearchQuery::archives`]; implemented by the
/// archive crate, which depends on this one.
pub trait ArchiveReader: Send + Sync {
    /// Whether `path` names an archive this reader opens.
    fn is_archive(&self, path: &Path) -> bool;

    /// Calls `f` for every entry of `archive` with its path inside the
    /// archive and, when `with_data`, a reader of a file's data; `f`
    /// returns `false` to stop.
    fn for_each(&self, archive: &Path, with_data: bool, f: &mut EntryVisitor<'_>)
    -> io::Result<()>;

    /// [`Self::for_each`] that also stops when `control` is cancelled
    /// while the reader waits for something other than `f`, such as a
    /// plugin or a program; then it may end with `Ok`. The search calls
    /// this one; by default it is `for_each`.
    fn for_each_with(
        &self,
        archive: &Path,
        with_data: bool,
        control: &Control,
        f: &mut EntryVisitor<'_>,
    ) -> io::Result<()> {
        let _ = control;
        self.for_each(archive, with_data, f)
    }
}

/// Where a search walks when that is not the local disk: a server or a file
/// system plugin.
pub trait SearchTree: Send + Sync {
    /// Everything in the folder `dir`.
    fn list(&self, dir: &Path, control: &Control) -> io::Result<Vec<FileEntry>>;

    /// The contents of the file `path`.
    fn open(&self, path: &Path, control: &Control) -> io::Result<Box<dyn Read>>;
}

/// A further condition on the files of a search; content plugins are asked
/// through it.
pub trait FileCondition: Send + Sync {
    /// Whether the local file `path` fulfils it.
    fn matches(
        &self,
        path: &Path,
        entry: &FileEntry,
        control: &Control,
    ) -> Result<bool, ConditionError>;
}

/// Why a [`FileCondition`] has no answer.
#[derive(Debug)]
pub enum ConditionError {
    /// This file cannot be read.
    File(String),
    /// No file can be: the search ends.
    All(String),
}

/// Finds files faster than a walk, such as a search plugin that asks a
/// database. What it finds may be out of date, or too much.
pub trait FileIndex: Send + Sync {
    /// Looks for what `query` describes. `on_event` gets what it finds and
    /// returns `false` when no more is wanted, which is no error. The error
    /// is for the user.
    fn find(
        &self,
        query: &IndexQuery,
        control: &Control,
        on_event: &mut dyn FnMut(IndexEvent) -> bool,
    ) -> Result<(), String>;
}

/// What a [`FileIndex`] is asked for. It may ignore any of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IndexQuery {
    /// The folder to search, with all below.
    pub start: PathBuf,
    /// A file mask.
    pub mask: String,
    /// As [`SearchQuery::attributes`].
    pub attributes: String,
    /// Modified at or after.
    pub modified_from: Option<SystemTime>,
    /// Modified at or before.
    pub modified_to: Option<SystemTime>,
    /// At least this many bytes.
    pub size_min: Option<u64>,
    /// At most this many bytes.
    pub size_max: Option<u64>,
    /// Text in the files.
    pub text: Option<String>,
    /// Match the case of `text`.
    pub case_sensitive: bool,
    /// Files that do not contain `text`.
    pub not_containing: bool,
}

/// Something a [`FileIndex`] reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexEvent {
    /// Files or folders, with full paths.
    Files(Vec<PathBuf>),
    /// Where it is looking now.
    Current(PathBuf),
}

/// A file that may get duplicates (upstream `TDuplicate`).
struct Group {
    path: PathBuf,
    entry: FileEntry,
    hash: Option<[u8; 32]>,
    /// Files found after the first one.
    count: u32,
    /// Its number, given when the second file joins.
    index: u32,
}

/// Groups by name and/or size (upstream's hash-list key).
type GroupKey = (Option<std::ffi::OsString>, Option<u64>);

/// What changes while one search runs.
struct Walk<'a> {
    control: &'a Control,
    stats: SearchStats,
    visited: HashSet<PathBuf>,
    groups: HashMap<GroupKey, Vec<Group>>,
    next_group: u32,
    on_event: &'a mut dyn FnMut(SearchEvent),
}

impl Walk<'_> {
    fn check(&self) -> Result<(), SearchError> {
        self.control.check().map_err(|_| SearchError::Aborted)
    }
}

/// A prepared search.
pub struct Searcher {
    query: SearchQuery,
    names: NameMatcher,
    exclude_dirs: Vec<(bool, MaskList)>,
    attributes: Vec<AttrCheck>,
    needles: Option<(Vec<Needle>, bool)>,
    /// Files whose text is not what is in them, and what to find in it.
    documents: Option<(Arc<dyn DocumentReader>, Vec<Needle>)>,
    archives: Option<Arc<dyn ArchiveReader>>,
    condition: Option<Arc<dyn FileCondition>>,
    tree: Option<Arc<dyn SearchTree>>,
}

impl Searcher {
    /// Checks and compiles `query`.
    pub fn new(query: SearchQuery) -> Result<Self, SearchError> {
        let names = if query.regex_names {
            let optional = |s: &str| (!s.is_empty()).then(|| regex(s)).transpose();
            NameMatcher::Regex {
                include: optional(&query.masks)?,
                exclude: optional(&query.exclude_files)?,
            }
        } else {
            let masks = if query.partial_names {
                partial(&query.masks)
            } else {
                query.masks.clone()
            };
            NameMatcher::Masks {
                include: MaskList::new(&masks),
                exclude: (!query.exclude_files.trim().is_empty())
                    .then(|| MaskList::new(&query.exclude_files)),
            }
        };
        let exclude_dirs = query
            .exclude_dirs
            .split(';')
            .map(str::trim)
            .filter(|mask| !mask.is_empty())
            .map(|mask| (Path::new(mask).is_absolute(), MaskList::new(mask)))
            .collect();
        let needles = match &query.text {
            Some(text) => Some((needles(text)?, text.not_containing)),
            None => None,
        };
        Ok(Self {
            attributes: parse_attributes(&query.attributes),
            names,
            exclude_dirs,
            needles,
            documents: None,
            archives: None,
            condition: None,
            tree: None,
            query,
        })
    }

    /// Lets the search look inside archives `reader` opens, when the query
    /// asks for it.
    #[must_use]
    pub fn with_archives(mut self, reader: Arc<dyn ArchiveReader>) -> Self {
        self.archives = Some(reader);
        self
    }

    /// Lets the search for text look at what is written in the documents
    /// `reader` knows, instead of the bytes of their files. Text is not
    /// replaced in them. A search for hex bytes still means the file's.
    #[must_use]
    pub fn with_documents(mut self, reader: Arc<dyn DocumentReader>) -> Self {
        if let Some(text) = self.query.text.as_ref().filter(|text| !text.hex) {
            let text = TextQuery {
                encodings: Vec::new(),
                replace: None,
                ..text.clone()
            };
            // It was compiled before, for the encodings of the query.
            self.documents = needles(&text).ok().map(|needles| (reader, needles));
        }
        self
    }

    /// Finds only what fulfils `condition` too. Nothing inside archives
    /// does.
    #[must_use]
    pub fn with_condition(mut self, condition: Arc<dyn FileCondition>) -> Self {
        self.condition = Some(condition);
        self
    }

    /// Searches `tree` instead of the local disk, from `start` (by default
    /// the query's). Archives in it are not opened, text is not replaced,
    /// links to folders are not followed, and no [`FileCondition`] is asked.
    #[must_use]
    pub fn with_tree(mut self, tree: Arc<dyn SearchTree>, start: Option<PathBuf>) -> Self {
        self.tree = Some(tree);
        self.query.archives = false;
        self.query.follow_links = false;
        self.condition = None;
        if let Some(text) = &mut self.query.text
            && text.replace.take().is_some()
            && let Ok(plain) = needles(text)
        {
            self.needles = Some((plain, text.not_containing));
        }
        if let Some(start) = start {
            self.query.start = start;
        }
        self
    }

    /// The names in `dir` and what they are, in order; `None` for one that
    /// cannot be read.
    #[allow(clippy::type_complexity)]
    fn list(
        &self,
        dir: &Path,
        control: &Control,
    ) -> io::Result<Vec<(OsString, Option<FileEntry>)>> {
        let mut entries: Vec<_> = match &self.tree {
            Some(tree) => tree
                .list(dir, control)?
                .into_iter()
                .map(|entry| (entry.name.clone(), Some(entry)))
                .collect(),
            None => fs::read_dir(dir)?
                .filter_map(|e| e.ok().map(|e| (e.file_name(), None)))
                .collect(),
        };
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(entries)
    }

    fn open(&self, path: &Path, control: &Control) -> io::Result<Box<dyn Read>> {
        match &self.tree {
            Some(tree) => tree.open(path, control),
            None => Ok(Box::new(fs::File::open(path)?)),
        }
    }

    /// Walks the tree; `on_event` gets every directory and match.
    pub fn run(
        &self,
        control: &Control,
        on_event: &mut dyn FnMut(SearchEvent),
    ) -> Result<SearchStats, SearchError> {
        let start = &self.query.start;
        let start_error = |source| SearchError::Start {
            path: start.clone(),
            source,
        };
        // Listing twice is slow on a server.
        let first = match &self.tree {
            Some(_) => match self.list(start, control) {
                Ok(first) => Some(first),
                Err(_) if control.is_cancelled() => return Err(SearchError::Aborted),
                Err(err) => return Err(start_error(err)),
            },
            None => fs::read_dir(start).map(|_| None).map_err(start_error)?,
        };
        let mut walk = Walk {
            control,
            stats: SearchStats::default(),
            visited: HashSet::new(),
            groups: HashMap::new(),
            next_group: 0,
            on_event,
        };
        if self.query.follow_links
            && let Ok(real) = dunce::canonicalize(start)
        {
            walk.visited.insert(real);
        }
        self.walk(start, Path::new(""), 0, first, &mut walk)?;
        Ok(walk.stats)
    }

    /// Lets `index` find the files instead of walking the tree.
    ///
    /// With `check` only those are reported that fulfil the whole query, as
    /// in [`Self::run`]; otherwise whatever the index finds, if it exists.
    /// Neither looks inside archives or replaces text.
    pub fn run_index(
        &self,
        index: &dyn FileIndex,
        check: bool,
        control: &Control,
        on_event: &mut dyn FnMut(SearchEvent),
    ) -> Result<SearchStats, SearchError> {
        if self.query.archives {
            return Err(SearchError::Index(
                "search plugins do not look inside archives".into(),
            ));
        }
        if self
            .query
            .text
            .as_ref()
            .is_some_and(|t| t.replace.is_some())
        {
            return Err(SearchError::Index(
                "text cannot be replaced in a search with a search plugin".into(),
            ));
        }
        let start = &self.query.start;
        let real = dunce::canonicalize(start)
            .and_then(|real| fs::read_dir(&real).map(|_| real))
            .map_err(|source| SearchError::Start {
                path: start.clone(),
                source,
            })?;
        let mut walk = Walk {
            control,
            stats: SearchStats::default(),
            visited: HashSet::new(),
            groups: HashMap::new(),
            next_group: 0,
            on_event,
        };
        for query in self.index_queries(check, &real) {
            let mut failed = None;
            let result = index.find(&query, control, &mut |event| {
                let files = match event {
                    IndexEvent::Files(files) => files,
                    IndexEvent::Current(path) => {
                        (walk.on_event)(SearchEvent::Directory(path));
                        return true;
                    }
                };
                for path in files {
                    if let Err(err) = self.indexed(path, &real, check, &mut walk) {
                        failed = Some(err);
                        return false;
                    }
                }
                true
            });
            if let Some(err) = failed {
                return Err(err);
            }
            walk.check()?;
            result.map_err(SearchError::Index)?;
        }
        Ok(walk.stats)
    }

    /// What to ask an index. With `check` so that it rather finds too much:
    /// one mask at a time, as few know lists of them, and nothing that only
    /// this search understands.
    fn index_queries(&self, check: bool, real: &Path) -> Vec<IndexQuery> {
        let q = &self.query;
        let masks = if q.partial_names && !q.regex_names {
            partial(&q.masks)
        } else {
            q.masks.clone()
        };
        let text = (q.text.as_ref()).filter(|text| !check || !(text.regex || text.hex));
        let query = IndexQuery {
            start: if check { real } else { &q.start }.to_owned(),
            mask: masks,
            attributes: q.attributes.clone(),
            modified_from: q.modified_from,
            modified_to: q.modified_to,
            size_min: q.size_min,
            size_max: q.size_max,
            text: text.map(|text| text.text.clone()),
            case_sensitive: text.is_some_and(|text| text.case_sensitive),
            not_containing: text.is_some_and(|text| text.not_containing),
        };
        if !check {
            return vec![query];
        }
        let include = query.mask.split('|').next().unwrap_or_default();
        let mut masks: Vec<String> = Vec::new();
        for mask in include.split([';', ',']).map(str::trim) {
            // Others take these for more than a character.
            let mask = mask.replace(['[', ']', '\\'], "?");
            if !mask.is_empty() && !masks.contains(&mask) {
                masks.push(mask);
            }
        }
        if q.regex_names || masks.is_empty() || masks.iter().any(|m| m == "*" || m == "*.*") {
            masks = vec!["*".into()];
        }
        masks
            .into_iter()
            .map(|mask| IndexQuery {
                mask,
                ..query.clone()
            })
            .collect()
    }

    /// Reports `path`, found by an index, if it is wanted. `real` is the
    /// start folder without links.
    fn indexed(
        &self,
        path: PathBuf,
        real: &Path,
        check: bool,
        walk: &mut Walk,
    ) -> Result<(), SearchError> {
        walk.check()?;
        let start = &self.query.start;
        let path = if check {
            let rel = path
                .strip_prefix(real)
                .or_else(|_| path.strip_prefix(start));
            let Some(rel) = rel.ok().filter(|rel| self.may_reach(rel)) else {
                return Ok(());
            };
            // As a walk would find it.
            start.join(rel.components().collect::<PathBuf>())
        } else {
            path
        };
        if !path.is_absolute() || !walk.visited.insert(path.clone()) {
            return Ok(());
        }
        let entry = match stat_entry(&path) {
            Ok(entry) => entry,
            Err(err) => {
                // An index is seldom up to date.
                let gone = [io::ErrorKind::NotFound, io::ErrorKind::NotADirectory];
                if !gone.contains(&err.kind()) {
                    walk.stats.errors += 1;
                }
                return Ok(());
            }
        };
        walk.stats.scanned += 1;
        if let Some(dir) = path.parent() {
            (walk.on_event)(SearchEvent::Directory(dir.to_owned()));
        }
        if !check {
            walk.stats.found += 1;
            (walk.on_event)(SearchEvent::Found {
                path,
                inner: None,
                entry,
                group: None,
            });
        } else if self.check(&path, &entry, walk)? {
            self.found(path, entry, walk)?;
        }
        Ok(())
    }

    /// Whether a walk gets to `rel`, below the start, by the depth and the
    /// excluded folders.
    fn may_reach(&self, rel: &Path) -> bool {
        let parts: Vec<_> = rel.components().collect();
        let Some((_, dirs)) = parts.split_last() else {
            return false;
        };
        if self
            .query
            .depth
            .is_some_and(|depth| dirs.len() as u64 > depth.into())
            || !parts
                .iter()
                .all(|part| matches!(part, std::path::Component::Normal(_)))
        {
            return false;
        }
        let mut sub = PathBuf::new();
        dirs.iter().all(|dir| {
            let name = dir.as_os_str();
            sub.push(name);
            self.may_enter(&name.to_string_lossy(), &sub, &self.query.start.join(&sub))
        })
    }

    #[allow(clippy::type_complexity)]
    fn walk(
        &self,
        dir: &Path,
        rel: &Path,
        level: u32,
        listed: Option<Vec<(OsString, Option<FileEntry>)>>,
        walk: &mut Walk,
    ) -> Result<(), SearchError> {
        walk.check()?;
        (walk.on_event)(SearchEvent::Directory(dir.to_owned()));
        let listed = listed.map_or_else(|| self.list(dir, walk.control), Ok);
        let names = match listed {
            Ok(names) => names,
            Err(err) => {
                walk.check()?;
                tracing::debug!(dir = %dir.display(), "search: {err}");
                walk.stats.errors += 1;
                return Ok(());
            }
        };
        for (name, known) in names {
            walk.check()?;
            let path = dir.join(&name);
            let entry = match known.map_or_else(|| stat_entry(&path), Ok) {
                Ok(entry) => entry,
                Err(_) => {
                    walk.stats.errors += 1;
                    continue;
                }
            };
            walk.stats.scanned += 1;
            // Upstream `DoFile`: an archive's entries come before the
            // archive itself.
            if self.query.archives
                && !entry.is_dir_like()
                // The parts of a document would be found again.
                && self.document(&path).is_none()
                && let Some(reader) = &self.archives
                && reader.is_archive(&path)
            {
                self.search_archive(reader.as_ref(), &path, walk)?;
            }
            if self.check(&path, &entry, walk)? {
                self.found(path.clone(), entry.clone(), walk)?;
            }
            if !entry.is_dir_like() || self.query.depth.is_some_and(|depth| level >= depth) {
                continue;
            }
            let sub_rel = rel.join(&name);
            if !self.may_enter(&name.to_string_lossy(), &sub_rel, &path) {
                continue;
            }
            if self.query.follow_links {
                // Cut cycles: a directory reached twice is searched once.
                if !dunce::canonicalize(&path).is_ok_and(|real| walk.visited.insert(real)) {
                    continue;
                }
            } else if entry.is_symlink() {
                continue;
            }
            self.walk(&path, &sub_rel, level + 1, None, walk)?;
        }
        Ok(())
    }

    /// The reader for `path` and what to find, if it is a document. It
    /// reads local files only.
    fn document(&self, path: &Path) -> Option<(&dyn DocumentReader, &[Needle])> {
        if self.tree.is_some() {
            return None;
        }
        let (reader, needles) = self.documents.as_ref()?;
        (reader.is_document(path)).then_some((reader.as_ref(), needles))
    }

    /// Reports a match, or with duplicates its group (upstream
    /// `AddDuplicateFile`).
    fn found(&self, path: PathBuf, entry: FileEntry, walk: &mut Walk) -> Result<(), SearchError> {
        let Some(dups) = self.query.duplicates else {
            walk.stats.found += 1;
            (walk.on_event)(SearchEvent::Found {
                path,
                inner: None,
                entry,
                group: None,
            });
            return Ok(());
        };
        let Some((first, group)) = self.duplicate(dups, &path, &entry, walk)? else {
            return Ok(());
        };
        for (path, entry) in first.into_iter().chain([(path, entry)]) {
            walk.stats.found += 1;
            (walk.on_event)(SearchEvent::Found {
                path,
                inner: None,
                entry,
                group: Some(group),
            });
        }
        Ok(())
    }

    /// Upstream `CheckDuplicate`: the group `path` joins, and the group's
    /// first file when `path` is its second; `None` when it starts a new
    /// group (or cannot be read).
    #[allow(clippy::type_complexity)]
    fn duplicate(
        &self,
        dups: DuplicateQuery,
        path: &Path,
        entry: &FileEntry,
        walk: &mut Walk,
    ) -> Result<Option<(Option<(PathBuf, FileEntry)>, u32)>, SearchError> {
        // Regular files only (upstream also groups links to files).
        if entry.kind != EntryKind::File {
            return Ok(None);
        }
        let by_size = dups.size || dups.hash || dups.content;
        let key = (
            dups.name.then(|| entry.name.clone()),
            by_size.then_some(entry.size),
        );
        let mut own_hash = None;
        let control = walk.control;
        let groups = walk.groups.entry(key).or_default();
        for group in groups.iter_mut() {
            let same = if dups.hash {
                if group.hash.is_none() {
                    match file_hash(self.open(&group.path, control), control)? {
                        Some(hash) => group.hash = Some(hash),
                        None => {
                            // The first file went away: this one takes
                            // its place (upstream does the same).
                            group.path = path.to_owned();
                            group.entry = entry.clone();
                            return Ok(None);
                        }
                    }
                }
                if own_hash.is_none() {
                    own_hash = file_hash(self.open(path, control), control)?;
                    if own_hash.is_none() {
                        walk.stats.errors += 1;
                        return Ok(None);
                    }
                }
                group.hash == own_hash
            } else if dups.content {
                same_content(
                    self.open(&group.path, control),
                    self.open(path, control),
                    control,
                )?
            } else {
                true
            };
            if same {
                group.count += 1;
                let first = if group.count == 1 {
                    walk.next_group += 1;
                    group.index = walk.next_group;
                    Some((group.path.clone(), group.entry.clone()))
                } else {
                    None
                };
                return Ok(Some((first, group.index)));
            }
        }
        groups.push(Group {
            path: path.to_owned(),
            entry: entry.clone(),
            hash: own_hash,
            count: 0,
            index: 0,
        });
        Ok(None)
    }

    /// Upstream `FindInArchive`: checks every entry of `archive` like a
    /// file (`CheckHeader`) and reports the matches.
    fn search_archive(
        &self,
        reader: &dyn ArchiveReader,
        archive: &Path,
        walk: &mut Walk,
    ) -> Result<(), SearchError> {
        let mut aborted = false;
        let with_data = self.needles.is_some();
        let control = walk.control;
        let result =
            reader.for_each_with(archive, with_data, control, &mut |inner, entry, data| {
                if walk.check().is_err() {
                    aborted = true;
                    return Ok(false);
                }
                walk.stats.scanned += 1;
                match self.check_archive_entry(inner, entry, data, walk) {
                    Ok(true) => {
                        walk.stats.found += 1;
                        (walk.on_event)(SearchEvent::Found {
                            path: archive.to_owned(),
                            inner: Some(inner.to_owned()),
                            entry: entry.clone(),
                            group: None,
                        });
                    }
                    Ok(false) => {}
                    Err(SearchError::Aborted) => {
                        aborted = true;
                        return Ok(false);
                    }
                    Err(err) => tracing::debug!("search in {}: {err}", archive.display()),
                }
                Ok(true)
            });
        if aborted {
            return Err(SearchError::Aborted);
        }
        if let Err(err) = result {
            tracing::debug!(archive = %archive.display(), "search: {err}");
            walk.stats.errors += 1;
        }
        Ok(())
    }

    fn check_archive_entry(
        &self,
        inner: &str,
        entry: &FileEntry,
        data: Option<&mut dyn Read>,
        walk: &mut Walk,
    ) -> Result<bool, SearchError> {
        // Plugins read local files.
        if self.condition.is_some() {
            return Ok(false);
        }
        // Text is searched in files only (upstream skips folders; links
        // would give their target's name).
        if self.needles.is_some() && entry.kind != EntryKind::File {
            return Ok(false);
        }
        // Upstream tests only the name of the entry's own folder.
        let parent = Path::new(inner)
            .parent()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy());
        if let Some(parent) = parent
            && self
                .exclude_dirs
                .iter()
                .any(|(absolute, mask)| !absolute && mask.matches(&parent))
        {
            return Ok(false);
        }
        if !self.check_entry(entry) {
            return Ok(false);
        }
        let Some((needles, not_containing)) = &self.needles else {
            return Ok(true);
        };
        let Some(data) = data else {
            return Ok(false);
        };
        if entry.size == 0 {
            return Ok(false);
        }
        match scan(data, needles, walk.control)? {
            Ok(found) => Ok(found.is_some() != *not_containing),
            Err(err) => {
                tracing::debug!(inner, "search: {err}");
                walk.stats.errors += 1;
                Ok(false)
            }
        }
    }

    fn may_enter(&self, name: &str, rel: &Path, full: &Path) -> bool {
        let rel = rel.to_string_lossy();
        let full = full.to_string_lossy();
        !self.exclude_dirs.iter().any(|(absolute, mask)| {
            if *absolute {
                mask.matches(&full)
            } else {
                mask.matches(name) || mask.matches(&rel)
            }
        })
    }

    /// Whether `entry` has the name, date, size and attributes asked for;
    /// nothing is read.
    pub fn fits(&self, entry: &FileEntry) -> bool {
        self.check_entry(entry)
    }

    /// Name, date, size and attributes.
    fn check_entry(&self, entry: &FileEntry) -> bool {
        let q = &self.query;
        if !self.names.matches(&entry.name.to_string_lossy()) {
            return false;
        }
        if q.modified_from.is_some() || q.modified_to.is_some() {
            let Some(modified) = entry.modified else {
                return false;
            };
            if q.modified_from.is_some_and(|from| modified < from)
                || q.modified_to.is_some_and(|to| modified > to)
            {
                return false;
            }
        }
        if q.size_min.is_some() || q.size_max.is_some() {
            if entry.is_dir_like() {
                return false;
            }
            if q.size_min.is_some_and(|min| entry.size < min)
                || q.size_max.is_some_and(|max| entry.size > max)
            {
                return false;
            }
        }
        if !self.attributes.is_empty() {
            // Archive entries may have no mode: their type still counts.
            let mode = entry.mode.unwrap_or(match entry.kind {
                EntryKind::Dir => 0o040000,
                EntryKind::Symlink { .. } => 0o120000,
                _ => 0o100000,
            });
            let matches = |check: &AttrCheck| match entry.attributes {
                Some(attributes) if entry.mode.is_none() => check.matches_windows(attributes),
                _ => check.matches(mode),
            };
            if !self.attributes.iter().any(matches) {
                return false;
            }
        }
        true
    }

    fn check(&self, path: &Path, entry: &FileEntry, walk: &mut Walk) -> Result<bool, SearchError> {
        if !self.check_entry(entry) {
            return Ok(false);
        }
        // Before the text, which may be replaced.
        if let Some(condition) = &self.condition {
            match condition.matches(path, entry, walk.control) {
                Ok(true) => {}
                Ok(false) => return Ok(false),
                Err(_) if walk.control.is_cancelled() => return Err(SearchError::Aborted),
                Err(ConditionError::File(err)) => {
                    tracing::debug!(path = %path.display(), "search: {err}");
                    walk.stats.errors += 1;
                    return Ok(false);
                }
                Err(ConditionError::All(err)) => return Err(SearchError::Condition(err)),
            }
        }
        let Some((needles, not_containing)) = &self.needles else {
            return Ok(true);
        };
        let is_file = match &entry.kind {
            EntryKind::File => entry.size > 0,
            // A link to a file: its target's size is unknown here.
            EntryKind::Symlink {
                target_is_dir: Some(false),
                ..
            } => true,
            _ => false,
        };
        if !is_file {
            return Ok(false);
        }
        let document = self.document(path);
        let found = match document {
            Some((reader, needles)) => match reader.text(path, walk.control) {
                Ok(text) => scan(&mut text.as_bytes(), needles, walk.control)?,
                Err(err) => Err(err),
            },
            None => match self.open(path, walk.control) {
                Ok(mut file) => scan(&mut file, needles, walk.control)?,
                Err(err) => Err(err),
            },
        };
        let found = match found {
            Ok(found) => found,
            Err(err) => {
                tracing::debug!(path = %path.display(), "search: {err}");
                walk.stats.errors += 1;
                return Ok(false);
            }
        };
        if let Some(index) = found
            && !*not_containing
            && document.is_none()
        {
            match replace_in_file(path, &needles[index]) {
                Ok(true) => walk.stats.replaced += 1,
                Ok(false) => {}
                Err(err) => {
                    tracing::warn!(path = %path.display(), "replace: {err}");
                    walk.stats.errors += 1;
                }
            }
        }
        Ok(found.is_some() != *not_containing)
    }
}

/// Writes the replaced text over `path` in place, so its mode, owner and
/// links stay (upstream rewrites the file the same way). True when it
/// changed.
fn replace_in_file(path: &Path, needle: &Needle) -> Result<bool, String> {
    let has_replace = match needle {
        Needle::Bytes { replace, .. } => replace.is_some(),
        Needle::Decoded { replace, .. } => replace.is_some(),
    };
    if !has_replace {
        return Ok(false);
    }
    let data = fs::read(path).map_err(|err| err.to_string())?;
    let Some(new) = needle.replace_in(&data)? else {
        return Ok(false);
    };
    fs::write(path, new).map_err(|err| err.to_string())?;
    Ok(true)
}

/// SHA-256 of a file; `None` when it cannot be read.
fn file_hash(
    file: io::Result<impl Read>,
    control: &Control,
) -> Result<Option<[u8; 32]>, SearchError> {
    use sha2::Digest as _;
    let Ok(mut file) = file else {
        return Ok(None);
    };
    let mut hasher = sha2::Sha256::new();
    let mut chunk = vec![0u8; CHUNK];
    loop {
        control.check().map_err(|_| SearchError::Aborted)?;
        match file.read(&mut chunk) {
            Ok(0) => return Ok(Some(hasher.finalize().into())),
            Ok(n) => hasher.update(&chunk[..n]),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Ok(None),
        }
    }
}

/// Upstream `CompareFiles`: byte by byte; false when either cannot be
/// read.
fn same_content(
    a: io::Result<impl Read>,
    b: io::Result<impl Read>,
    control: &Control,
) -> Result<bool, SearchError> {
    let (Ok(mut a), Ok(mut b)) = (a, b) else {
        return Ok(false);
    };
    let mut x = vec![0u8; CHUNK];
    let mut y = vec![0u8; CHUNK];
    loop {
        control.check().map_err(|_| SearchError::Aborted)?;
        let (Ok(n), Ok(m)) = (read_full(&mut a, &mut x), read_full(&mut b, &mut y)) else {
            return Ok(false);
        };
        if n != m || x[..n] != y[..m] {
            return Ok(false);
        }
        if n < CHUNK {
            return Ok(true);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::{
        os::unix::fs::{PermissionsExt as _, symlink},
        time::Duration,
    };

    use super::*;

    /// start/ a.txt "hello world", b.md "Hello", sub/c.txt "nothing",
    /// sub/deep/d.txt "hello", node_modules/e.txt "hello", empty.txt ""
    fn tree() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("sub/deep")).unwrap();
        fs::create_dir_all(root.join("node_modules")).unwrap();
        fs::write(root.join("a.txt"), "hello world").unwrap();
        fs::write(root.join("b.md"), "Hello").unwrap();
        fs::write(root.join("sub/c.txt"), "nothing").unwrap();
        fs::write(root.join("sub/deep/d.txt"), "hello").unwrap();
        fs::write(root.join("node_modules/e.txt"), "hello").unwrap();
        fs::write(root.join("empty.txt"), "").unwrap();
        tmp
    }

    fn find(query: SearchQuery) -> Vec<String> {
        let start = query.start.clone();
        let searcher = Searcher::new(query).unwrap();
        let mut found = Vec::new();
        searcher
            .run(&Control::new(), &mut |event| {
                if let SearchEvent::Found { path, .. } = event {
                    found.push(path.strip_prefix(&start).unwrap().display().to_string());
                }
            })
            .unwrap();
        found.sort();
        found
    }

    fn query(root: &Path, masks: &str) -> SearchQuery {
        SearchQuery {
            start: root.to_owned(),
            masks: masks.into(),
            ..SearchQuery::default()
        }
    }

    fn text(text: &str) -> TextQuery {
        TextQuery {
            text: text.into(),
            ..TextQuery::default()
        }
    }

    #[test]
    fn masks_find_files_and_folders_in_all_levels() {
        let tmp = tree();
        assert_eq!(
            find(query(tmp.path(), "*.txt")),
            [
                "a.txt",
                "empty.txt",
                "node_modules/e.txt",
                "sub/c.txt",
                "sub/deep/d.txt"
            ]
        );
        // Folders match too, as upstream.
        assert_eq!(find(query(tmp.path(), "deep")), ["sub/deep"]);
        // Exclusion after `|`.
        assert_eq!(find(query(tmp.path(), "*.txt|?.txt")), ["empty.txt"]);
    }

    #[test]
    fn partial_names_regex_names_and_exclude_files() {
        let tmp = tree();
        let mut q = query(tmp.path(), "dee");
        assert!(find(q.clone()).is_empty());
        q.partial_names = true;
        assert_eq!(find(q.clone()), ["sub/deep"]);
        q.masks = "*.md;pty".into();
        assert_eq!(find(q), ["b.md", "empty.txt"]);

        let mut q = query(tmp.path(), r"^[a-c]\.");
        q.regex_names = true;
        q.exclude_files = "md$".into();
        assert_eq!(find(q), ["a.txt", "sub/c.txt"]);

        let mut q = query(tmp.path(), "*.txt");
        q.exclude_files = "e*".into();
        assert_eq!(find(q).len(), 3);
    }

    #[test]
    fn depth_and_excluded_folders() {
        let tmp = tree();
        let mut q = query(tmp.path(), "*.txt");
        q.depth = Some(0);
        assert_eq!(find(q.clone()), ["a.txt", "empty.txt"]);
        q.depth = Some(1);
        assert_eq!(find(q.clone()).len(), 4);
        q.depth = None;
        // By name, by relative path, by absolute path.
        q.exclude_dirs = "node_modules".into();
        assert_eq!(find(q.clone()).len(), 4);
        q.exclude_dirs = "sub/deep".into();
        assert!(!find(q.clone()).contains(&"sub/deep/d.txt".to_owned()));
        q.exclude_dirs = format!("{}/sub", tmp.path().display());
        assert_eq!(find(q), ["a.txt", "empty.txt", "node_modules/e.txt"]);
    }

    #[test]
    fn links_are_followed_on_request_without_cycles() {
        let tmp = tree();
        symlink(tmp.path().join("sub"), tmp.path().join("link")).unwrap();
        symlink(tmp.path(), tmp.path().join("sub/loop")).unwrap();
        let mut q = query(tmp.path(), "c.txt");
        assert_eq!(find(q.clone()), ["sub/c.txt"]);
        q.follow_links = true;
        // `sub` is searched once, through whichever way comes first.
        assert_eq!(find(q), ["link/c.txt"]);
    }

    #[test]
    fn text_search_case_word_regex_not_containing() {
        let tmp = tree();
        let mut q = query(tmp.path(), "*");
        q.text = Some(text("hello"));
        assert_eq!(
            find(q.clone()),
            ["a.txt", "b.md", "node_modules/e.txt", "sub/deep/d.txt"]
        );
        q.text = Some(TextQuery {
            case_sensitive: true,
            ..text("Hello")
        });
        assert_eq!(find(q.clone()), ["b.md"]);
        q.text = Some(TextQuery {
            whole_word: true,
            ..text("hell")
        });
        assert!(find(q.clone()).is_empty());
        q.text = Some(TextQuery {
            regex: true,
            ..text("wor.d$")
        });
        assert_eq!(find(q.clone()), ["a.txt"]);
        // Not containing: empty files and folders never match.
        q.text = Some(TextQuery {
            not_containing: true,
            ..text("hello")
        });
        assert_eq!(find(q), ["sub/c.txt"]);
    }

    #[test]
    fn text_in_other_encodings_hex_and_across_chunks() {
        let tmp = tempfile::tempdir().unwrap();
        let utf16: Vec<u8> = "Grüße".encode_utf16().flat_map(u16::to_le_bytes).collect();
        fs::write(tmp.path().join("u16.txt"), utf16).unwrap();
        fs::write(tmp.path().join("latin.txt"), b"Gr\xfc\xdfe").unwrap();
        fs::write(tmp.path().join("utf8.txt"), "Grüße").unwrap();
        let mut big = vec![b'x'; CHUNK - 3];
        big.extend_from_slice(b"NEEDLE");
        fs::write(tmp.path().join("big.bin"), &big).unwrap();

        let mut q = query(tmp.path(), "*");
        q.text = Some(text("grüße"));
        assert_eq!(find(q.clone()), ["utf8.txt"]);
        q.text = Some(TextQuery {
            encodings: vec!["utf-8".into(), "utf-16le".into(), "windows-1252".into()],
            ..text("grüße")
        });
        assert_eq!(find(q.clone()), ["latin.txt", "u16.txt", "utf8.txt"]);
        q.text = Some(TextQuery {
            case_sensitive: true,
            encodings: vec!["utf-16le".into()],
            ..text("Grüße")
        });
        assert_eq!(find(q.clone()), ["u16.txt"]);
        // Across the chunk boundary, as bytes and as decoded text.
        q.text = Some(TextQuery {
            case_sensitive: true,
            ..text("NEEDLE")
        });
        assert_eq!(find(q.clone()), ["big.bin"]);
        q.text = Some(text("needle"));
        assert_eq!(find(q.clone()), ["big.bin"]);
        q.text = Some(TextQuery {
            hex: true,
            ..text("4E 45 45")
        });
        assert_eq!(find(q), ["big.bin"]);
    }

    #[test]
    fn date_size_and_attribute_filters() {
        let tmp = tree();
        let old = SystemTime::now() - Duration::from_secs(10 * 86400);
        fs::File::options()
            .write(true)
            .open(tmp.path().join("a.txt"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let mut q = query(tmp.path(), "*.txt");
        q.depth = Some(0);
        q.modified_to = Some(SystemTime::now() - Duration::from_secs(86400));
        assert_eq!(find(q.clone()), ["a.txt"]);
        q.modified_to = None;
        q.modified_from = Some(SystemTime::now() - Duration::from_secs(86400));
        assert_eq!(find(q.clone()), ["empty.txt"]);
        q.modified_from = None;

        q.size_min = Some(1);
        assert_eq!(find(q.clone()), ["a.txt"]);
        q.size_min = None;
        q.size_max = Some(0);
        assert_eq!(find(q.clone()), ["empty.txt"]);
        q.size_max = None;

        fs::set_permissions(tmp.path().join("a.txt"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(tmp.path().join("b.md"), fs::Permissions::from_mode(0o664)).unwrap();
        fs::set_permissions(
            tmp.path().join("empty.txt"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        q.attributes = "ux+".into();
        assert_eq!(find(q.clone()), ["a.txt"]);
        q.attributes = "!ux+".into();
        assert_eq!(find(q.clone()), ["empty.txt"]);
        q.masks = "*".into();
        q.attributes = "d+".into();
        assert_eq!(find(q.clone()), ["node_modules", "sub"]);
        q.attributes = "d-gw-".into();
        assert_eq!(find(q), ["a.txt", "empty.txt"]);
    }

    #[test]
    fn attribute_patterns_parse_like_upstream() {
        let checks = parse_attributes("d+ur+ow-|!r+|0700+");
        assert_eq!(checks.len(), 3);
        assert_eq!(checks[0].kind, Some(0o040000));
        assert_eq!((checks[0].have, checks[0].have_not), (0o400, 0o002));
        assert!(checks[1].negated);
        assert_eq!(checks[2].have, 0o700);
    }

    #[test]
    fn bad_input_is_reported_and_cancel_stops() {
        let tmp = tree();
        let mut q = query(tmp.path(), "(");
        q.regex_names = true;
        assert!(matches!(Searcher::new(q), Err(SearchError::Regex(_))));
        let mut q = query(tmp.path(), "*");
        q.text = Some(TextQuery {
            encodings: vec!["klingon".into()],
            ..text("x")
        });
        assert!(matches!(Searcher::new(q), Err(SearchError::Encoding(_))));
        let mut q = query(tmp.path(), "*");
        for bad in ["4G", "4é", "123"] {
            q.text = Some(TextQuery {
                hex: true,
                ..text(bad)
            });
            assert!(matches!(Searcher::new(q.clone()), Err(SearchError::Hex(_))));
        }

        let control = Control::new();
        control.cancel();
        let searcher = Searcher::new(query(tmp.path(), "*")).unwrap();
        assert!(matches!(
            searcher.run(&control, &mut |_| {}),
            Err(SearchError::Aborted)
        ));
        let missing = Searcher::new(query(&tmp.path().join("nope"), "*")).unwrap();
        assert!(matches!(
            missing.run(&Control::new(), &mut |_| {}),
            Err(SearchError::Start { .. })
        ));
    }

    fn events(searcher: &Searcher) -> Vec<(String, Option<String>, Option<u32>)> {
        let mut found = Vec::new();
        searcher
            .run(&Control::new(), &mut |event| {
                if let SearchEvent::Found {
                    path, inner, group, ..
                } = event
                {
                    let name = path.file_name().unwrap().to_string_lossy().into_owned();
                    found.push((name, inner, group));
                }
            })
            .unwrap();
        found
    }

    #[test]
    fn duplicates_by_name_size_hash_and_content() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("x")).unwrap();
        fs::create_dir_all(root.join("y")).unwrap();
        fs::create_dir_all(root.join("z")).unwrap();
        fs::write(root.join("x/a"), "same").unwrap();
        fs::write(root.join("y/a"), "same").unwrap();
        fs::write(root.join("z/a"), "diff").unwrap();
        fs::write(root.join("b"), "same").unwrap();
        fs::write(root.join("c"), "other!").unwrap();
        let run = |dups: DuplicateQuery| {
            let searcher = Searcher::new(SearchQuery {
                duplicates: Some(dups),
                ..query(root, "*")
            })
            .unwrap();
            let mut found: Vec<(String, u32)> = Vec::new();
            searcher
                .run(&Control::new(), &mut |event| {
                    if let SearchEvent::Found { path, group, .. } = event {
                        let rel = path.strip_prefix(root).unwrap().display().to_string();
                        found.push((rel, group.unwrap()));
                    }
                })
                .unwrap();
            found
        };
        // Walk order: b, c, x/a, y/a, z/a. Folders never take part.
        let name = run(DuplicateQuery {
            name: true,
            ..Default::default()
        });
        assert_eq!(
            name,
            [("x/a".into(), 1), ("y/a".into(), 1), ("z/a".into(), 1)]
        );
        let size = run(DuplicateQuery {
            size: true,
            ..Default::default()
        });
        assert_eq!(
            size,
            [
                ("b".into(), 1),
                ("x/a".into(), 1),
                ("y/a".into(), 1),
                ("z/a".into(), 1)
            ]
        );
        for dups in [
            DuplicateQuery {
                hash: true,
                ..Default::default()
            },
            DuplicateQuery {
                size: true,
                content: true,
                ..Default::default()
            },
        ] {
            assert_eq!(
                run(dups),
                [("b".into(), 1), ("x/a".into(), 1), ("y/a".into(), 1)],
                "{dups:?}"
            );
        }
        let name_hash = run(DuplicateQuery {
            name: true,
            hash: true,
            ..Default::default()
        });
        assert_eq!(name_hash, [("x/a".into(), 1), ("y/a".into(), 1)]);
    }

    #[test]
    fn duplicate_groups_are_numbered_when_they_get_a_second_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for (name, text) in [("1", "aa"), ("2", "b"), ("3", "c"), ("4", "dd")] {
            fs::write(root.join(name), text).unwrap();
        }
        let searcher = Searcher::new(SearchQuery {
            duplicates: Some(DuplicateQuery {
                size: true,
                ..Default::default()
            }),
            ..query(root, "*")
        })
        .unwrap();
        // "2"+"3" (size 1) meet first: group 1; then "1"+"4": group 2.
        let groups: Vec<_> = events(&searcher)
            .into_iter()
            .map(|(name, _, group)| (name, group.unwrap()))
            .collect();
        assert_eq!(
            groups,
            [
                ("2".into(), 1),
                ("3".into(), 1),
                ("1".into(), 2),
                ("4".into(), 2)
            ]
        );
    }

    #[test]
    fn replace_text_in_found_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join("a.txt"), "Hello hello HELLO").unwrap();
        fs::write(root.join("b.txt"), "nothing").unwrap();
        let utf16: Vec<u8> = "say hi".encode_utf16().flat_map(u16::to_le_bytes).collect();
        fs::write(root.join("c.txt"), utf16).unwrap();
        fs::write(root.join("bin"), b"hello\xff\xfe").unwrap();
        let run = |text: TextQuery| {
            let searcher = Searcher::new(SearchQuery {
                text: Some(text),
                ..query(root, "*")
            })
            .unwrap();
            searcher.run(&Control::new(), &mut |_| {}).unwrap()
        };
        let read = |name: &str| fs::read(root.join(name)).unwrap();

        // Case-sensitive: bytes, also in a file that is not text.
        let stats = run(TextQuery {
            replace: Some("bye".into()),
            case_sensitive: true,
            ..text("hello")
        });
        assert_eq!((stats.found, stats.replaced), (2, 2));
        assert_eq!(read("a.txt"), b"Hello bye HELLO");
        assert_eq!(read("bin"), b"bye\xff\xfe");

        // Case-insensitive: decoded text; a file that is not valid text
        // is found but left alone.
        fs::write(root.join("bin"), b"hello\xff\xfe").unwrap();
        let stats = run(TextQuery {
            replace: Some("$0!".into()),
            ..text("hello")
        });
        assert_eq!((stats.found, stats.replaced, stats.errors), (2, 1, 1));
        assert_eq!(read("a.txt"), b"$0! bye $0!", "plain text: no groups");
        assert_eq!(read("bin"), b"hello\xff\xfe");

        // Regular expression with groups, in UTF-16.
        let stats = run(TextQuery {
            replace: Some("${1}ya".into()),
            regex: true,
            encodings: vec!["utf-16le".into()],
            ..text("(s)ay")
        });
        assert_eq!(stats.replaced, 1);
        let utf16: Vec<u8> = "sya hi".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(read("c.txt"), utf16);

        // Not with hex or "not containing".
        for bad in [
            TextQuery {
                hex: true,
                replace: Some("x".into()),
                ..text("41")
            },
            TextQuery {
                not_containing: true,
                replace: Some("x".into()),
                ..text("a")
            },
        ] {
            assert!(matches!(
                Searcher::new(SearchQuery {
                    text: Some(bad),
                    ..query(root, "*")
                }),
                Err(SearchError::Replace)
            ));
        }
    }

    /// An "archive" is a text file of `path=content` lines; a path
    /// ending in `/` is a folder.
    struct FakeArchives;

    impl ArchiveReader for FakeArchives {
        fn is_archive(&self, path: &Path) -> bool {
            path.extension().is_some_and(|e| e == "arc")
        }

        fn for_each(
            &self,
            archive: &Path,
            with_data: bool,
            f: &mut EntryVisitor<'_>,
        ) -> io::Result<()> {
            for line in fs::read_to_string(archive)?.lines() {
                let (path, content) = line.split_once('=').unwrap();
                let dir = path.ends_with('/');
                let path = path.trim_end_matches('/');
                let entry = FileEntry {
                    name: Path::new(path).file_name().unwrap().into(),
                    kind: if dir { EntryKind::Dir } else { EntryKind::File },
                    size: content.len() as u64,
                    modified: None,
                    accessed: None,
                    created: None,
                    mode: None,
                    uid: None,
                    gid: None,
                    attributes: None,
                };
                let mut data = content.as_bytes();
                let data = (with_data && !dir).then_some(&mut data as &mut dyn Read);
                if !f(path, &entry, data)? {
                    break;
                }
            }
            Ok(())
        }
    }

    #[test]
    fn a_condition_comes_before_the_text() {
        struct Named(&'static str);
        impl FileCondition for Named {
            fn matches(
                &self,
                path: &Path,
                entry: &FileEntry,
                _: &Control,
            ) -> Result<bool, ConditionError> {
                assert_eq!(path.file_name(), Some(&*entry.name));
                match entry.name.to_str().unwrap() {
                    "bad" => Err(ConditionError::File("no".into())),
                    "end" => Err(ConditionError::All("broken".into())),
                    name => Ok(name == self.0),
                }
            }
        }
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", "b", "bad"] {
            fs::write(dir.path().join(name), "old").unwrap();
        }
        let search = || {
            let query = SearchQuery {
                start: dir.path().to_owned(),
                text: Some(TextQuery {
                    text: "old".into(),
                    replace: Some("new".into()),
                    ..TextQuery::default()
                }),
                ..SearchQuery::default()
            };
            let searcher = Searcher::new(query).unwrap();
            let searcher = searcher.with_condition(Arc::new(Named("a")));
            searcher.run(&Control::new(), &mut |_| {})
        };
        let stats = search().unwrap();
        assert_eq!((stats.found, stats.replaced, stats.errors), (1, 1, 1));
        assert_eq!(fs::read_to_string(dir.path().join("b")).unwrap(), "old");
        fs::write(dir.path().join("end"), "old").unwrap();
        assert_eq!(search().unwrap_err().to_string(), "broken");
    }

    #[test]
    fn an_archive_reader_gets_the_search_control() {
        /// Cancels the search through the control it is given.
        struct Cancelling;
        impl ArchiveReader for Cancelling {
            fn is_archive(&self, _: &Path) -> bool {
                true
            }
            fn for_each(&self, _: &Path, _: bool, _: &mut EntryVisitor<'_>) -> io::Result<()> {
                unreachable!("the search calls for_each_with")
            }
            fn for_each_with(
                &self,
                _: &Path,
                _: bool,
                control: &Control,
                _: &mut EntryVisitor<'_>,
            ) -> io::Result<()> {
                control.cancel();
                Ok(())
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("a.arc"), "").unwrap();
        fs::write(tmp.path().join("b.arc"), "").unwrap();
        let searcher = Searcher::new(SearchQuery {
            archives: true,
            ..query(tmp.path(), "*")
        })
        .unwrap()
        .with_archives(Arc::new(Cancelling));
        let result = searcher.run(&Control::new(), &mut |_| {});
        assert!(matches!(result, Err(SearchError::Aborted)), "{result:?}");
        // The default goes to for_each.
        let mut seen = Vec::new();
        FakeArchives
            .for_each_with(
                &tmp.path().join("x.arc"),
                false,
                &Control::new(),
                &mut |inner, _, _| {
                    seen.push(inner.to_owned());
                    Ok(true)
                },
            )
            .unwrap_err();
        assert!(seen.is_empty());
    }

    #[test]
    fn archives_are_searched_on_request() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(
            root.join("pack.arc"),
            "docs/=\ndocs/a.txt=hello\nb.txt=bye\nskip/c.txt=hello\n",
        )
        .unwrap();
        fs::write(root.join("plain.txt"), "hello").unwrap();
        let run = |q: SearchQuery| {
            let searcher = Searcher::new(q)
                .unwrap()
                .with_archives(Arc::new(FakeArchives));
            events(&searcher)
                .into_iter()
                .map(|(name, inner, _)| match inner {
                    Some(inner) => format!("{name}:{inner}"),
                    None => name,
                })
                .collect::<Vec<_>>()
        };
        let base = SearchQuery {
            archives: true,
            exclude_dirs: "skip".into(),
            ..query(root, "*.txt")
        };
        assert_eq!(
            run(base.clone()),
            ["pack.arc:docs/a.txt", "pack.arc:b.txt", "plain.txt"]
        );
        // Folders inside match masks too, but never a text search.
        assert_eq!(
            run(SearchQuery {
                masks: "docs".into(),
                ..base.clone()
            }),
            ["pack.arc:docs"]
        );
        assert_eq!(
            run(SearchQuery {
                text: Some(text("hello")),
                masks: "*".into(),
                ..base.clone()
            }),
            // The archive file itself holds "hello" too.
            ["pack.arc:docs/a.txt", "pack.arc", "plain.txt"]
        );
        // Off by default.
        assert_eq!(
            run(SearchQuery {
                archives: false,
                ..base
            }),
            ["plain.txt"]
        );
    }

    #[test]
    fn several_encodings_are_searched_in_one_read() {
        let needles = needles(&TextQuery {
            encodings: vec!["utf-16le".into(), "utf-8".into()],
            case_sensitive: true,
            ..text("ab")
        })
        .unwrap();
        let mut data: &[u8] = b"xxabxx";
        assert_eq!(
            scan(&mut data, &needles, &Control::new()).unwrap().unwrap(),
            Some(1)
        );
        let mut data: &[u8] = b"a\0b\0";
        assert_eq!(
            scan(&mut data, &needles, &Control::new()).unwrap().unwrap(),
            Some(0)
        );
    }

    /// Gives everything it was made with, and keeps the questions.
    struct FakeIndex(Vec<PathBuf>, std::sync::Mutex<Vec<IndexQuery>>);

    impl FakeIndex {
        fn new(files: Vec<PathBuf>) -> Self {
            Self(files, Default::default())
        }

        fn masks(&self) -> Vec<String> {
            let asked = std::mem::take(&mut *self.1.lock().unwrap());
            asked.into_iter().map(|query| query.mask).collect()
        }
    }

    impl FileIndex for FakeIndex {
        fn find(
            &self,
            query: &IndexQuery,
            _: &Control,
            on_event: &mut dyn FnMut(IndexEvent) -> bool,
        ) -> Result<(), String> {
            self.1.lock().unwrap().push(query.clone());
            for path in &self.0 {
                if path.ends_with("broken") {
                    return Err("broken".into());
                }
                if !on_event(IndexEvent::Files(vec![path.clone()])) {
                    break;
                }
            }
            Ok(())
        }
    }

    fn find_index(
        index: &FakeIndex,
        check: bool,
        query: SearchQuery,
    ) -> Result<(Vec<String>, SearchStats), SearchError> {
        let start = query.start.clone();
        let mut found = Vec::new();
        let stats =
            Searcher::new(query)?.run_index(index, check, &Control::new(), &mut |event| {
                if let SearchEvent::Found { path, .. } = event {
                    let path = path.strip_prefix(&start).unwrap_or(&path);
                    found.push(path.display().to_string());
                }
            })?;
        Ok((found, stats))
    }

    #[test]
    fn what_an_index_finds_is_checked() {
        let tmp = tree();
        let root = &dunce::canonicalize(tmp.path()).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let mut files: Vec<PathBuf> = [
            "a.txt",
            "a.txt",
            "b.md",
            "gone.txt",
            "sub/",
            "sub/c.txt",
            "sub/../a.txt",
            "sub/deep/d.txt",
            "node_modules/e.txt",
            "",
        ]
        .map(|name| root.join(name))
        .into();
        files.push(outside.path().to_owned());
        files.push("a.txt".into());
        let index = FakeIndex::new(files);
        let find = |query| find_index(&index, true, query).unwrap().0;

        let mut q = query(root, "*.TXT; *.md;;*.TXT|b*");
        q.exclude_dirs = "node_modules".into();
        assert_eq!(find(q.clone()), ["a.txt", "sub/c.txt", "sub/deep/d.txt"]);
        assert_eq!(index.masks(), ["*.TXT", "*.md"]);
        q.depth = Some(1);
        assert_eq!(find(q.clone()), ["a.txt", "sub/c.txt"]);
        q.depth = Some(0);
        assert_eq!(find(q.clone()), ["a.txt"]);

        // The text is looked for here, whatever the index does with it.
        let mut q = query(root, "");
        q.text = Some(text("hello"));
        assert_eq!(
            find(q.clone()),
            ["a.txt", "b.md", "sub/deep/d.txt", "node_modules/e.txt"]
        );
        q.text = Some(TextQuery {
            regex: true,
            ..text("^hello$")
        });
        index.masks();
        find(q);
        assert_eq!(index.1.lock().unwrap()[0].text, None);
        index.masks();

        // What others may read differently is asked for loosely.
        let mut q = query(root, "x[1]");
        q.partial_names = true;
        assert!(find(q).is_empty());
        let mut q = query(root, "^su.$");
        q.regex_names = true;
        assert_eq!(find(q), ["sub"]);
        assert_eq!(index.masks(), ["*x?1?*", "*"]);

        // Duplicates are grouped as in a walk.
        let mut q = query(root, "*.txt");
        q.duplicates = Some(DuplicateQuery {
            content: true,
            ..DuplicateQuery::default()
        });
        assert_eq!(find(q), ["sub/deep/d.txt", "node_modules/e.txt"]);
    }

    #[test]
    fn an_index_knows_folders_without_links() {
        let tmp = tree();
        let links = tempfile::tempdir().unwrap();
        let link = links.path().join("link");
        symlink(tmp.path(), &link).unwrap();
        let real = dunce::canonicalize(tmp.path()).unwrap();
        let index = FakeIndex::new(vec![real.join("a.txt"), link.join("b.md")]);
        let (found, _) = find_index(&index, true, query(&link, "*")).unwrap();
        assert_eq!(found, ["a.txt", "b.md"], "below the start as it was given");
        assert_eq!(index.1.lock().unwrap()[0].start, real);
    }

    #[test]
    fn an_index_can_be_taken_at_its_word() {
        let tmp = tree();
        let root = tmp.path();
        let other = tempfile::NamedTempFile::new().unwrap();
        let index = FakeIndex::new(vec![
            root.join("b.md"),
            root.join("gone"),
            other.path().to_owned(),
        ]);
        let mut q = query(root, "ext:md;x");
        q.size_min = Some(1 << 40);
        let (found, stats) = find_index(&index, false, q).unwrap();
        assert_eq!(found, ["b.md", other.path().to_str().unwrap()]);
        assert_eq!((stats.scanned, stats.found, stats.errors), (2, 2, 0));
        assert_eq!(index.masks(), ["ext:md;x"]);
    }

    #[test]
    fn an_index_cannot_do_everything() {
        let tmp = tree();
        let root = tmp.path();
        let index = FakeIndex::new(vec![root.join("a.txt"), root.join("broken")]);
        let fails = |query| find_index(&index, true, query).unwrap_err().to_string();
        assert_eq!(fails(query(root, "*")), "broken");
        let mut q = query(root, "*");
        q.archives = true;
        assert!(fails(q).contains("archives"));
        let mut q = query(root, "*");
        q.text = Some(TextQuery {
            replace: Some("x".into()),
            ..text("hello")
        });
        assert!(fails(q).contains("replaced"));
        assert_eq!(
            fs::read_to_string(root.join("a.txt")).unwrap(),
            "hello world"
        );
        assert!(fails(query(&root.join("none"), "*")).contains("none"));

        let control = Control::new();
        control.cancel();
        let searcher = Searcher::new(query(root, "*")).unwrap();
        let result = searcher.run_index(&index, true, &control, &mut |_| {});
        assert!(matches!(result, Err(SearchError::Aborted)));
    }

    /// A tree in memory: paths and contents, folders without any.
    struct Memory(std::collections::BTreeMap<PathBuf, Option<&'static str>>);

    impl SearchTree for Memory {
        fn list(&self, dir: &Path, _: &Control) -> io::Result<Vec<FileEntry>> {
            if dir.ends_with("locked") || self.0.get(dir) != Some(&None) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let inside = self.0.iter().filter(|(path, _)| path.parent() == Some(dir));
            let entry = |(path, data): (&PathBuf, &Option<&str>)| FileEntry {
                name: path.file_name().unwrap().to_owned(),
                size: data.map_or(0, str::len) as u64,
                kind: match data {
                    Some(_) => EntryKind::File,
                    None => EntryKind::Dir,
                },
                ..stat_entry(Path::new("/")).unwrap()
            };
            // Servers have an order of their own.
            Ok(inside.rev().map(entry).collect())
        }

        fn open(&self, path: &Path, _: &Control) -> io::Result<Box<dyn Read>> {
            match self.0.get(path) {
                Some(Some(data)) => Ok(Box::new(data.as_bytes())),
                _ => Err(io::ErrorKind::NotFound.into()),
            }
        }
    }

    #[test]
    fn other_trees_are_searched_the_same_way() {
        let files = [
            ("/r", None),
            ("/r/a.txt", Some("needle")),
            ("/r/b.txt", Some("other")),
            ("/r/d", None),
            ("/r/d/c.txt", Some("needle")),
            ("/r/d/x.zip", Some("needle")),
            ("/r/locked", None),
        ];
        let tree = Arc::new(Memory(files.map(|(p, d)| (p.into(), d)).into()));
        let run = |start: &str, change: fn(&mut SearchQuery)| {
            let mut query = query(Path::new("/nowhere"), "");
            change(&mut query);
            let searcher = Searcher::new(query).unwrap();
            let searcher = searcher.with_tree(tree.clone(), Some(start.into()));
            let mut found = Vec::new();
            let stats = searcher.run(&Control::new(), &mut |event| {
                if let SearchEvent::Found { path, .. } = event {
                    found.push(path.display().to_string());
                }
            });
            stats.map(|stats| (found, stats.errors))
        };
        let (found, errors) = run("/r", |q| q.masks = "*.txt".into()).unwrap();
        assert_eq!(found, ["/r/a.txt", "/r/b.txt", "/r/d/c.txt"]);
        assert_eq!(errors, 1);
        let with_text = |q: &mut SearchQuery| {
            q.archives = true;
            q.follow_links = true;
            q.text = Some(TextQuery {
                replace: Some("gone".into()),
                ..text("NEEDLE")
            });
        };
        let (found, _) = run("/r", with_text).unwrap();
        assert_eq!(found, ["/r/a.txt", "/r/d/c.txt", "/r/d/x.zip"]);
        let same = |q: &mut SearchQuery| {
            q.duplicates = Some(DuplicateQuery {
                content: true,
                ..DuplicateQuery::default()
            });
        };
        assert_eq!(run("/r", same).unwrap().0.len(), 3);
        assert!(matches!(
            run("/r/locked", |_| {}),
            Err(SearchError::Start { .. })
        ));
    }
}
