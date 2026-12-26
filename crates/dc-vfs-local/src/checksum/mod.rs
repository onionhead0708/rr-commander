// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Checksums: calculate, write to checksum files, verify (upstream
//! `TFileSystemCalcChecksumOperation`,
//! `doublecmd/src/filesources/filesystem/ufilesystemcalcchecksumoperation.pas`,
//! for `cm_CheckSumCalc` and `cm_CheckSumVerify`).
//!
//! The operations report what they find through a [`Sink`], next to the
//! progress events every operation has.

mod algorithm;
mod create;
mod format;
#[cfg(test)]
pub(crate) mod tests;
mod verify;

use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read as _},
    path::{Path, PathBuf},
};

use dc_core::operation::{OpContext, OpError, OpOutcome, Operation, Progress};

pub use algorithm::{Algorithm, Hasher, trim_hash};
pub use create::{CreateChecksumsOperation, CreateOptions, Layout, default_checksum_file};
pub(crate) use format::decode;
pub use format::{BadLine, Entry, LineStyle, parse};
pub use verify::{FileStatus, VerifiedFile, VerifyChecksumsOperation, VerifyEvent, VerifySummary};

use crate::{
    conflict::ask_error,
    split::{open_regular, special_file},
};

/// Receives the findings of an operation, on its worker thread.
pub type Sink<E> = Box<dyn FnMut(E) + Send>;

/// What calculating checksums finds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChecksumEvent {
    /// The checksums of a file, in the order of the algorithms asked for.
    Hashed {
        /// The file.
        path: PathBuf,
        /// The checksums, lower-case hex digits.
        hashes: Vec<(Algorithm, String)>,
    },
    /// A file that got no checksum.
    Skipped {
        /// The file.
        path: PathBuf,
        /// Why.
        message: String,
    },
    /// A checksum file was written; the user may have given it another name.
    Written(PathBuf),
}

const BUFFER: usize = 1 << 20;

/// A file to hash.
#[derive(Clone, Debug)]
struct Item {
    path: PathBuf,
    size: u64,
}

/// What the operations share: the context, the counters and the user's
/// "Skip all".
struct Reader<'a> {
    ctx: &'a mut OpContext,
    progress: Progress,
    skip_all_errors: bool,
    /// Whether nothing was skipped.
    complete: bool,
    buffer: Vec<u8>,
}

impl<'a> Reader<'a> {
    fn new(ctx: &'a mut OpContext) -> Self {
        Self {
            ctx,
            progress: Progress::default(),
            skip_all_errors: false,
            complete: true,
            buffer: vec![0; BUFFER],
        }
    }

    fn ask_error(&mut self, path: &Path, error: &io::Error) -> Result<bool, OpError> {
        ask_error(self.ctx, &mut self.skip_all_errors, path, "read", error)
    }

    fn total(&mut self, items: &[Item]) {
        self.progress.total_files += items.len() as u64;
        self.progress.total_bytes += items.iter().map(|item| item.size).sum::<u64>();
    }

    /// `CheckSumCalc`: the checksums of a file, or why there are none. Asks
    /// about errors; not about what is no regular file.
    fn hash(
        &mut self,
        item: &Item,
        algorithms: &[Algorithm],
    ) -> Result<Result<Vec<String>, String>, OpError> {
        self.ctx.check()?;
        let before = self.progress.done_bytes;
        self.progress.current_from = item.path.clone();
        self.progress.current_total_bytes = item.size;
        let hashes = loop {
            self.progress.done_bytes = before;
            self.progress.current_done_bytes = 0;
            match self.read(&item.path, algorithms)? {
                Ok(hashes) => break Ok(hashes),
                Err(err) => {
                    let special = fs::metadata(&item.path).is_ok_and(|m| !m.is_file());
                    if special || !self.ask_error(&item.path, &err)? {
                        self.complete = false;
                        break Err(err.to_string());
                    }
                }
            }
        };
        self.progress.done_files += 1;
        self.progress.done_bytes = before + item.size;
        self.ctx.progress(&self.progress);
        Ok(hashes)
    }

    fn read(
        &mut self,
        path: &Path,
        algorithms: &[Algorithm],
    ) -> Result<io::Result<Vec<String>>, OpError> {
        let mut file = match open_regular(path) {
            Ok(file) => file,
            Err(err) => return Ok(Err(err)),
        };
        let mut hashers: Vec<_> = algorithms.iter().map(|&a| Hasher::new(a)).collect();
        loop {
            self.ctx.progress(&self.progress);
            self.ctx.check()?;
            let n = match file.read(&mut self.buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Ok(Err(err)),
            };
            for hasher in &mut hashers {
                hasher.update(&self.buffer[..n]);
            }
            self.progress.current_done_bytes += n as u64;
            self.progress.done_bytes += n as u64;
        }
        Ok(Ok(hashers.into_iter().map(Hasher::finish).collect()))
    }

    /// The files in `sources` and below (`FillAndCount`): links to files
    /// count as files, links to directories are left out. What is no file
    /// goes to `skipped`.
    fn collect(
        &mut self,
        sources: &[PathBuf],
        skipped: &mut dyn FnMut(PathBuf, String),
    ) -> Result<Vec<Item>, OpError> {
        let mut items = Vec::new();
        // The next one is at the end.
        let mut left: Vec<PathBuf> = sources.iter().rev().cloned().collect();
        while let Some(path) = left.pop() {
            self.ctx.check()?;
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_symlink() => match fs::metadata(&path) {
                    Ok(target) if target.is_dir() => continue,
                    Ok(target) => target,
                    // Dangling: opening it asks.
                    Err(_) => metadata,
                },
                Ok(metadata) => metadata,
                Err(err) => {
                    if self.ask_error(&path, &err)? {
                        left.push(path);
                    } else {
                        self.complete = false;
                        skipped(path, err.to_string());
                    }
                    continue;
                }
            };
            if metadata.is_dir() {
                match names(&path) {
                    Ok(names) => left.extend(names.iter().rev().map(|name| path.join(name))),
                    Err(err) if self.ask_error(&path, &err)? => left.push(path),
                    Err(err) => {
                        self.complete = false;
                        skipped(path, err.to_string());
                    }
                }
            } else if metadata.is_file() || metadata.is_symlink() {
                let size = if metadata.is_file() {
                    metadata.len()
                } else {
                    0
                };
                items.push(Item { path, size });
            } else {
                self.complete = false;
                skipped(path, special_file().to_string());
            }
        }
        Ok(items)
    }

    fn outcome(self) -> OpOutcome {
        self.ctx.progress_now(&self.progress);
        OpOutcome {
            complete: self.complete,
        }
    }
}

fn names(dir: &Path) -> io::Result<Vec<std::ffi::OsString>> {
    let mut names = fs::read_dir(dir)?
        .map(|item| item.map(|item| item.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

/// Leaves out the files this operation writes: they change.
fn without(items: &mut Vec<Item>, targets: &HashSet<PathBuf>) {
    items.retain(|item| !targets.contains(&item.path));
}

/// Calculates checksums and hands them over, to show or compare them; writes
/// nothing.
pub struct CalculateChecksumsOperation {
    sources: Vec<PathBuf>,
    algorithms: Vec<Algorithm>,
    sink: Sink<ChecksumEvent>,
}

impl CalculateChecksumsOperation {
    /// All `algorithms` of the files in `sources` and below, each file read
    /// once.
    pub fn new(
        sources: Vec<PathBuf>,
        algorithms: Vec<Algorithm>,
        sink: Sink<ChecksumEvent>,
    ) -> Self {
        Self {
            sources,
            algorithms,
            sink,
        }
    }
}

impl Operation for CalculateChecksumsOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        let mut reader = Reader::new(ctx);
        let sink = &mut self.sink;
        let items = reader.collect(&self.sources, &mut |path, message| {
            sink(ChecksumEvent::Skipped { path, message });
        })?;
        reader.total(&items);
        for item in items {
            let hashes = reader.hash(&item, &self.algorithms)?;
            let path = item.path;
            sink(match hashes {
                Ok(hashes) => ChecksumEvent::Hashed {
                    path,
                    hashes: self.algorithms.iter().copied().zip(hashes).collect(),
                },
                Err(message) => ChecksumEvent::Skipped { path, message },
            });
        }
        Ok(reader.outcome())
    }
}

/// Reads a whole checksum file; nobody has one of this size.
fn read_small(path: &Path) -> io::Result<Vec<u8>> {
    const MOST: u64 = 256 << 20;
    let file: File = open_regular(path)?;
    let mut text = Vec::new();
    file.take(MOST + 1).read_to_end(&mut text)?;
    if text.len() as u64 > MOST {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "too large for a checksum file",
        ));
    }
    Ok(text)
}
