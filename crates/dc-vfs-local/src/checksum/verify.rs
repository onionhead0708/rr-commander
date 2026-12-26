// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Verifying (`cm_CheckSumVerify`; upstream `InitializeVerifyMode`,
//! `VerifyChecksumProcessFile` and `TVerifyChecksumResult`).

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use dc_core::operation::{OpContext, OpError, OpOutcome, Operation};

use super::{
    Algorithm, Item, Reader, Sink,
    format::{BadLine, Entry, parse},
    read_small,
};

/// How a file compares to its checksum.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileStatus {
    /// As it was (`Success`).
    Ok,
    /// Another checksum (`Broken`).
    Wrong,
    /// Not there (`Missing`).
    Missing,
    /// There and not readable, or no regular file, and why (`ReadError`).
    Unreadable(String),
}

/// The result for one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedFile {
    /// The checksum file that lists it; `None` for a pasted checksum.
    pub listed_in: Option<PathBuf>,
    /// The file; for a missing one, where it was looked for first.
    pub path: PathBuf,
    /// The name as listed.
    pub name: String,
    /// How it was calculated.
    pub algorithm: Algorithm,
    /// The checksum it should have.
    pub expected: String,
    /// The checksum it has, if it could be read.
    pub actual: Option<String>,
    /// The verdict.
    pub status: FileStatus,
}

/// Counts of a whole verification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VerifySummary {
    /// [`FileStatus::Ok`].
    pub ok: u64,
    /// [`FileStatus::Wrong`].
    pub wrong: u64,
    /// [`FileStatus::Missing`].
    pub missing: u64,
    /// [`FileStatus::Unreadable`].
    pub unreadable: u64,
    /// Lines no file could be read from.
    pub bad_lines: u64,
    /// Checksum files that could not be read.
    pub unread_lists: u64,
}

impl VerifySummary {
    /// The files listed.
    pub fn total(&self) -> u64 {
        self.ok + self.wrong + self.missing + self.unreadable
    }

    /// Something was checked and nothing was wrong.
    pub fn all_ok(&self) -> bool {
        self.ok > 0
            && *self
                == Self {
                    ok: self.ok,
                    ..Self::default()
                }
    }
}

/// What a verification finds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerifyEvent {
    /// A file was checked. Missing files come first, as upstream finds them
    /// before it reads anything.
    File(VerifiedFile),
    /// A line of a checksum file was not understood.
    BadLine {
        /// The checksum file.
        file: PathBuf,
        /// The line.
        line: BadLine,
    },
    /// A checksum file could not be read.
    UnreadList {
        /// The checksum file.
        file: PathBuf,
        /// Why.
        message: String,
    },
    /// The end; does not come after an abort.
    Done(VerifySummary),
}

enum Against {
    Lists(Vec<PathBuf>),
    Hash {
        file: PathBuf,
        algorithm: Algorithm,
        hash: String,
    },
}

/// Compares files with their checksums.
pub struct VerifyChecksumsOperation {
    against: Against,
    sink: Sink<VerifyEvent>,
}

impl VerifyChecksumsOperation {
    /// Checks everything the checksum files `lists` list.
    pub fn new(lists: Vec<PathBuf>, sink: Sink<VerifyEvent>) -> Self {
        Self {
            against: Against::Lists(lists),
            sink,
        }
    }

    /// Checks one file against a checksum the user has
    /// (`ShowCalcVerifyCheckSum`); clean pasted text with
    /// [`super::trim_hash`] first.
    pub fn against_hash(
        file: PathBuf,
        algorithm: Algorithm,
        hash: String,
        sink: Sink<VerifyEvent>,
    ) -> Self {
        Self {
            against: Against::Hash {
                file,
                algorithm,
                hash,
            },
            sink,
        }
    }
}

struct Verifier<'a> {
    reader: Reader<'a>,
    sink: &'a mut Sink<VerifyEvent>,
    summary: VerifySummary,
}

/// A file found on the disk, still without a verdict.
type Found = (Item, VerifiedFile);

impl Verifier<'_> {
    fn read_list(&mut self, list: &Path, found: &mut Vec<Found>) -> Result<(), OpError> {
        let text = loop {
            self.reader.ctx.check()?;
            match read_small(list) {
                Ok(text) => break text,
                Err(err) => {
                    if !self.reader.ask_error(list, &err)? {
                        self.reader.complete = false;
                        self.summary.unread_lists += 1;
                        (self.sink)(VerifyEvent::UnreadList {
                            file: list.to_owned(),
                            message: err.to_string(),
                        });
                        return Ok(());
                    }
                }
            }
        };
        let (entries, bad) = parse(list, &text);
        for line in bad {
            self.summary.bad_lines += 1;
            (self.sink)(VerifyEvent::BadLine {
                file: list.to_owned(),
                line,
            });
        }
        let dir = list.parent().unwrap_or(Path::new(""));
        for entry in entries {
            self.reader.ctx.check()?;
            self.look_up(Some(list), dir, entry, found);
        }
        Ok(())
    }

    /// `AddFile`: finds the file on the disk.
    fn look_up(&mut self, list: Option<&Path>, dir: &Path, entry: Entry, found: &mut Vec<Found>) {
        let mut file = VerifiedFile {
            listed_in: list.map(Path::to_owned),
            path: dir.join(&entry.paths[0]),
            name: entry.name,
            algorithm: entry.algorithm,
            expected: entry.hash,
            actual: None,
            status: FileStatus::Missing,
        };
        for path in entry.paths.iter().map(|path| dir.join(path)) {
            let size = match fs::metadata(&path) {
                Ok(metadata) if metadata.is_file() => metadata.len(),
                Ok(_) => 0,
                Err(err) if absent(&err) => continue,
                // It may be there: reading it tells.
                Err(_) => 0,
            };
            file.path.clone_from(&path);
            found.push((Item { path, size }, file));
            return;
        }
        self.report(file);
    }

    fn report(&mut self, file: VerifiedFile) {
        *match file.status {
            FileStatus::Ok => &mut self.summary.ok,
            FileStatus::Wrong => &mut self.summary.wrong,
            FileStatus::Missing => &mut self.summary.missing,
            FileStatus::Unreadable(_) => &mut self.summary.unreadable,
        } += 1;
        (self.sink)(VerifyEvent::File(file));
    }
}

/// Whether the error says that there is no such file (or no such name).
fn absent(error: &io::Error) -> bool {
    use io::ErrorKind::*;
    matches!(
        error.kind(),
        NotFound | NotADirectory | InvalidInput | InvalidFilename
    )
}

impl Operation for VerifyChecksumsOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        let mut verifier = Verifier {
            reader: Reader::new(ctx),
            sink: &mut self.sink,
            summary: VerifySummary::default(),
        };
        let mut found = Vec::new();
        match &self.against {
            Against::Lists(lists) => {
                for list in lists {
                    verifier.read_list(list, &mut found)?;
                }
            }
            Against::Hash {
                file,
                algorithm,
                hash,
            } => {
                let name = file.file_name().unwrap_or_default();
                let entry = Entry {
                    algorithm: *algorithm,
                    hash: hash.trim().to_ascii_lowercase(),
                    name: name.to_string_lossy().into_owned(),
                    paths: vec![file.clone()],
                };
                verifier.look_up(None, Path::new(""), entry, &mut found);
            }
        }
        verifier.reader.progress.total_files = found.len() as u64;
        verifier.reader.progress.total_bytes = found.iter().map(|(item, _)| item.size).sum();
        for (item, mut file) in found {
            match verifier.reader.hash(&item, &[file.algorithm])? {
                Ok(mut hashes) => {
                    let actual = hashes.remove(0);
                    file.status = if actual == file.expected {
                        FileStatus::Ok
                    } else {
                        FileStatus::Wrong
                    };
                    file.actual = Some(actual);
                }
                Err(message) => file.status = FileStatus::Unreadable(message),
            }
            verifier.report(file);
        }
        (verifier.sink)(VerifyEvent::Done(verifier.summary));
        Ok(verifier.reader.outcome())
    }
}
