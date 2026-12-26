// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Testing archives (upstream `cm_TestArchive`, `fsoTestArchive` in
//! `doublecmd/src/filesources/uarchivefilesourceutil.pas`): every entry is
//! read to its end, so the formats' own checks run: zip CRCs, the
//! gzip/bzip2/xz/zstd checksums, tar header checksums. Nothing is written.

use dc_core::journal::{Action, Area};
use std::{fs::File, io, path::PathBuf};

use dc_core::operation::{OpContext, OpError, OpOutcome, Operation, Progress};

use crate::{
    format::{Compression, Format},
    read::{decoder, for_each, read_index},
};

/// Tests archives one after the other; the first damaged one ends the
/// operation with an error naming the entry.
pub struct TestArchiveOperation {
    archives: Vec<PathBuf>,
}

impl TestArchiveOperation {
    /// Tests `archives` (local paths); their formats are detected.
    pub fn new(archives: Vec<PathBuf>) -> Self {
        Self { archives }
    }
}

const CHUNK: usize = 256 * 1024;

impl Operation for TestArchiveOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.set_area(Area::Archives);
        let mut progress = Progress::default();
        let mut formats = Vec::new();
        for archive in &self.archives {
            let at = |source| OpError::Io {
                path: archive.clone(),
                source,
            };
            let format = Format::detect(archive).map_err(at)?.ok_or_else(|| {
                OpError::Invalid(format!("{}: not an archive", archive.display()))
            })?;
            let index = read_index(archive, format).map_err(at)?;
            for item in index.items() {
                if item.entry.kind == dc_core::EntryKind::File {
                    progress.total_files += 1;
                    progress.total_bytes += item.entry.size;
                }
            }
            formats.push(format);
        }
        let mut buffer = vec![0u8; CHUNK];
        for (archive, format) in self.archives.iter().zip(formats) {
            progress.current_from = archive.clone();
            let mut aborted = false;
            let mut failed_entry = String::new();
            let result = for_each(archive, format, false, &mut |item, data| {
                if ctx.check().is_err() {
                    aborted = true;
                    return Ok(false);
                }
                let Some(data) = data else {
                    return Ok(true);
                };
                failed_entry.clone_from(&item.path);
                progress.current_total_bytes = item.entry.size;
                progress.current_done_bytes = 0;
                loop {
                    let n = match data.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(err) => return Err(err),
                    };
                    progress.current_done_bytes += n as u64;
                    progress.done_bytes += n as u64;
                    ctx.progress(&progress);
                    if ctx.check().is_err() {
                        aborted = true;
                        return Ok(false);
                    }
                }
                if item.entry.kind == dc_core::EntryKind::File {
                    progress.done_files += 1;
                }
                failed_entry.clear();
                Ok(true)
            });
            if aborted {
                return Err(OpError::Aborted);
            }
            let at = |err: io::Error| {
                let what = if failed_entry.is_empty() {
                    err.to_string()
                } else {
                    format!("{failed_entry}: {err}")
                };
                OpError::Io {
                    path: archive.clone(),
                    source: io::Error::new(err.kind(), what),
                }
            };
            result.map_err(at)?;
            // A compressed tar's checksum sits after the tar's end marker,
            // which the tar reader stops at.
            if let Format::Tar(compression) = format
                && compression != Compression::None
            {
                let file = File::open(archive).map_err(at)?;
                io::copy(
                    &mut decoder(file, compression).map_err(at)?,
                    &mut io::sink(),
                )
                .map_err(at)?;
            }
            ctx.done(Action::Test, archive, None);
        }
        progress.done_files = progress.total_files;
        ctx.progress_now(&progress);
        Ok(OpOutcome { complete: true })
    }
}
