// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Writing checksum files (`cm_CheckSumCalc`; upstream
//! `CalcChecksumProcessFile`, `ProcessNode` and `SaveHashFile`).

use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use dc_core::{
    ask::{Choice, FileFacts, Question, QuestionKind},
    operation::{OpContext, OpError, OpOutcome, Operation},
};

use super::{Algorithm, ChecksumEvent, Item, LineStyle, Reader, Sink, format::Writer, without};
use crate::{conflict::ask_error, split::PartialFile};

/// Which checksum files are made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Layout {
    /// This one for all files, with names relative to the base directory.
    OneFile(PathBuf),
    /// `name.ext` next to each file (`SeparateFile`).
    PerFile,
    /// `folder/folder.ext` for the files right in each folder
    /// (`SeparateFolder`).
    PerFolder,
}

/// What to write.
#[derive(Clone, Debug)]
pub struct CreateOptions {
    /// The algorithm.
    pub algorithm: Algorithm,
    /// Which files.
    pub layout: Layout,
    /// Their line ends.
    pub line_style: LineStyle,
}

/// The name upstream proposes for one checksum file (`cm_CheckSumCalc`): in
/// `dir`, named after the only item or else the directory.
pub fn default_checksum_file(dir: &Path, sources: &[PathBuf], algorithm: Algorithm) -> PathBuf {
    let only = match sources {
        [only] => only.file_name().map(OsString::from),
        _ => None,
    };
    let name = only.unwrap_or_else(|| folder_name(dir));
    dir.join(with_extension(name, algorithm))
}

/// `MakeFileName(path, 'checksum')`.
fn folder_name(dir: &Path) -> OsString {
    dir.file_name().unwrap_or("checksum".as_ref()).to_owned()
}

fn with_extension(mut name: OsString, algorithm: Algorithm) -> OsString {
    name.push(".");
    name.push(algorithm.extension());
    name
}

/// Calculates the checksums of files and writes checksum files.
pub struct CreateChecksumsOperation {
    base: PathBuf,
    sources: Vec<PathBuf>,
    options: CreateOptions,
    sink: Sink<ChecksumEvent>,
}

impl CreateChecksumsOperation {
    /// For the files in `sources` and below; `base` is the directory of the
    /// panel they were selected in.
    pub fn new(
        base: PathBuf,
        sources: Vec<PathBuf>,
        options: CreateOptions,
        sink: Sink<ChecksumEvent>,
    ) -> Self {
        Self {
            base,
            sources,
            options,
            sink,
        }
    }
}

struct Creator<'a> {
    reader: Reader<'a>,
    options: &'a CreateOptions,
    sink: &'a mut Sink<ChecksumEvent>,
    /// The answer for all: overwrite or skip.
    overwrite_all: Option<bool>,
}

impl Creator<'_> {
    /// Hashes `items` into a checksum file at `target`, names relative to
    /// `base`.
    fn write(&mut self, target: &Path, base: &Path, items: &[Item]) -> Result<(), OpError> {
        let algorithm = self.options.algorithm;
        let mut text = Writer::new(algorithm, self.options.line_style);
        for item in items {
            let path = item.path.clone();
            let mut hashes = match self.reader.hash(item, &[algorithm])? {
                Ok(hashes) => hashes,
                Err(message) => {
                    (self.sink)(ChecksumEvent::Skipped { path, message });
                    continue;
                }
            };
            let hash = hashes.remove(0);
            if text.add(path.strip_prefix(base).unwrap_or(&path), &hash) {
                (self.sink)(ChecksumEvent::Hashed {
                    path,
                    hashes: vec![(algorithm, hash)],
                });
            } else {
                self.reader.complete = false;
                (self.sink)(ChecksumEvent::Skipped {
                    path,
                    message: "an sfv file cannot hold a name with a line end".into(),
                });
            }
        }
        if text.is_empty() {
            return Ok(());
        }
        let text = text.finish();
        // `SaveHash`; under a temporary name, so there is no half a file.
        loop {
            let saved = PartialFile::create(target).and_then(|mut file| {
                file.file()?.write_all(&text)?;
                file.commit(target)
            });
            let Err(err) = saved else { break };
            let Reader {
                ctx,
                skip_all_errors,
                ..
            } = &mut self.reader;
            if !ask_error(ctx, skip_all_errors, target, "write", &err)? {
                self.reader.complete = false;
                return Ok(());
            }
        }
        (self.sink)(ChecksumEvent::Written(target.to_owned()));
        Ok(())
    }

    /// `FileExists`: the name to write to, or `None` to skip it. `source` is
    /// what the checksums are of.
    fn target(&mut self, mut target: PathBuf, source: &Path) -> Result<Option<PathBuf>, OpError> {
        use Choice::*;
        loop {
            let Ok(metadata) = fs::symlink_metadata(&target) else {
                return Ok(Some(target));
            };
            if metadata.is_dir() {
                let err = io::Error::from(io::ErrorKind::IsADirectory);
                let Reader {
                    ctx,
                    skip_all_errors,
                    ..
                } = &mut self.reader;
                if ask_error(ctx, skip_all_errors, &target, "write", &err)? {
                    continue;
                }
                self.reader.complete = false;
                return Ok(None);
            }
            let overwrite = match self.overwrite_all {
                Some(overwrite) => overwrite,
                None => {
                    let question = Question {
                        kind: QuestionKind::FileExists {
                            source: facts(source, fs::metadata(source).ok()),
                            target: facts(&target, Some(metadata)),
                        },
                        choices: vec![Overwrite, Skip, RenameSource, OverwriteAll, SkipAll, Cancel],
                        default: Overwrite,
                        on_close: Skip,
                    };
                    let answer = self.reader.ctx.ask(question);
                    self.reader.ctx.check()?;
                    match answer.choice {
                        Overwrite => true,
                        OverwriteAll => *self.overwrite_all.insert(true),
                        SkipAll => *self.overwrite_all.insert(false),
                        Cancel => return Err(OpError::Aborted),
                        RenameSource => {
                            // A plain name; anything else asks again.
                            if let Some(name) = answer.new_name
                                && Path::new(&name).file_name() == Some(name.as_ref())
                            {
                                target.set_file_name(name);
                            }
                            continue;
                        }
                        _ => false,
                    }
                }
            };
            if !overwrite {
                self.reader.complete = false;
            }
            return Ok(overwrite.then_some(target));
        }
    }

    /// Counts files as done that are not read.
    fn skip(&mut self, items: &[Item]) {
        self.reader.progress.done_files += items.len() as u64;
        self.reader.progress.done_bytes += items.iter().map(|item| item.size).sum::<u64>();
    }
}

fn facts(path: &Path, metadata: Option<fs::Metadata>) -> FileFacts {
    FileFacts {
        path: path.to_owned(),
        size: metadata.as_ref().map_or(0, fs::Metadata::len),
        modified: metadata.and_then(|m| m.modified().ok()),
    }
}

impl Operation for CreateChecksumsOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        if self.sources.is_empty() {
            return Err(OpError::Invalid("no files".into()));
        }
        let mut creator = Creator {
            reader: Reader::new(ctx),
            options: &self.options,
            sink: &mut self.sink,
            overwrite_all: None,
        };
        // Before the long part, as upstream.
        let one = match &self.options.layout {
            Layout::OneFile(target) => {
                match creator.target(self.base.join(target), &self.sources[0])? {
                    Some(target) => Some(target),
                    None => return Ok(creator.reader.outcome()),
                }
            }
            _ => None,
        };
        let sink = &mut *creator.sink;
        let mut items = creator
            .reader
            .collect(&self.sources, &mut |path, message| {
                sink(ChecksumEvent::Skipped { path, message });
            })?;
        let extension = self.options.algorithm;
        match &self.options.layout {
            Layout::OneFile(_) => {
                let target = one.expect("chosen above");
                without(&mut items, &HashSet::from([target.clone()]));
                creator.reader.total(&items);
                creator.write(&target, &self.base, &items)?;
            }
            Layout::PerFile => {
                let target =
                    |path: &Path| PathBuf::from(with_extension(path.as_os_str().into(), extension));
                let targets = items.iter().map(|item| target(&item.path)).collect();
                without(&mut items, &targets);
                creator.reader.total(&items);
                for item in &items {
                    let dir = item.path.parent().unwrap_or(&self.base);
                    let item = std::slice::from_ref(item);
                    match creator.target(target(&item[0].path), &item[0].path)? {
                        Some(target) => creator.write(&target, dir, item)?,
                        None => creator.skip(item),
                    }
                }
            }
            Layout::PerFolder => {
                let target =
                    |dir: &Path| dir.join(with_extension(folder_name(dir), self.options.algorithm));
                // The folders in the order they came up.
                let mut folders: Vec<(PathBuf, Vec<Item>)> = Vec::new();
                let mut index = HashMap::new();
                for item in items {
                    let dir = item.path.parent().unwrap_or(&self.base).to_owned();
                    if item.path == target(&dir) {
                        continue;
                    }
                    let at = *index.entry(dir.clone()).or_insert_with(|| {
                        folders.push((dir, Vec::new()));
                        folders.len() - 1
                    });
                    folders[at].1.push(item);
                }
                for (_, items) in &folders {
                    creator.reader.total(items);
                }
                for (dir, items) in &folders {
                    match creator.target(target(dir), dir)? {
                        Some(target) => creator.write(&target, dir, items)?,
                        None => creator.skip(items),
                    }
                }
            }
        }
        Ok(creator.reader.outcome())
    }
}
