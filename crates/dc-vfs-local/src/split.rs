// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Splitting a file into parts and combining them (upstream
//! `TFileSystemSplitOperation` and `TFileSystemCombineOperation`,
//! `doublecmd/src/filesources/filesystem/ufilesystem{split,combine}operation.pas`,
//! and the forms `doublecmd/src/fsplitter.pas` and `flinker.pas`, for
//! `cm_FileSpliter` and `cm_FileLinker`).
//!
//! What is written goes to temporary files beside the targets, which get
//! their names when all of it is there. So a cancelled or failed operation
//! leaves nothing behind and what was there before as it was.

use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
};

use dc_core::{
    ask::{Choice, FileFacts, Question, QuestionKind},
    operation::{OpContext, OpError, OpOutcome, Operation, Progress},
};

use crate::{checksum::decode, conflict::exists, props};

const BUFFER: usize = 1 << 20;

// --- files ------------------------------------------------------------------

/// What reading a FIFO, socket or device gets.
pub(crate) fn special_file() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "not a regular file")
}

/// Opens a file for reading and nothing else: never waits for the other end
/// of a FIFO.
pub(crate) fn open_regular(path: &Path) -> io::Result<File> {
    let check = |metadata: fs::Metadata| {
        if metadata.is_dir() {
            Err(io::ErrorKind::IsADirectory.into())
        } else if !metadata.is_file() {
            Err(special_file())
        } else {
            Ok(())
        }
    };
    check(fs::metadata(path)?)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        // It may have been replaced in between.
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    check(file.metadata()?)?;
    Ok(file)
}

/// A file in the making, under a temporary name beside its target. Dropped
/// without [`PartialFile::commit`], it goes away.
pub(crate) struct PartialFile {
    path: PathBuf,
    file: Option<File>,
    done: bool,
}

impl PartialFile {
    pub(crate) fn create(target: &Path) -> io::Result<Self> {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        loop {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = target.with_file_name(format!(".dblcmdr-{}-{n}.tmp", std::process::id()));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    return Ok(Self {
                        path,
                        file: Some(file),
                        done: false,
                    });
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            }
        }
    }

    /// The open file; an error after [`PartialFile::close`].
    pub(crate) fn file(&mut self) -> io::Result<&mut File> {
        self.file
            .as_mut()
            .ok_or_else(|| io::Error::other("already closed"))
    }

    fn close(&mut self) {
        self.file = None;
    }

    /// Gives it its name, in place of what is there. Can be tried again.
    pub(crate) fn commit(&mut self, target: &Path) -> io::Result<()> {
        self.close();
        fs::rename(&self.path, target)?;
        self.done = true;
        Ok(())
    }
}

impl Drop for PartialFile {
    fn drop(&mut self) {
        if !self.done {
            self.close();
            if let Err(err) = fs::remove_file(&self.path) {
                tracing::warn!(path = %self.path.display(), "cannot remove: {err}");
            }
        }
    }
}

/// Whether both lead to the same place, links followed.
fn same_place(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (fs::canonicalize(a), fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> OpError {
    let path = path.to_owned();
    move |source| OpError::Io { path, source }
}

fn facts(path: &Path) -> FileFacts {
    let metadata = fs::metadata(path).ok();
    FileFacts {
        path: path.to_owned(),
        size: metadata.as_ref().map_or(0, fs::Metadata::len),
        modified: metadata.and_then(|m| m.modified().ok()),
    }
}

fn question(
    path: &Path,
    action: &'static str,
    message: impl Into<String>,
    choices: [Choice; 2],
    default: Choice,
) -> Question {
    Question {
        kind: QuestionKind::Error {
            path: path.to_owned(),
            action,
            message: message.into(),
        },
        on_close: choices[1],
        choices: choices.into(),
        default,
    }
}

/// Asks to try again; `Err` to give up. A part cannot be left out, so there
/// is no Skip (upstream's gives up as well).
fn retry(
    ctx: &mut OpContext,
    path: &Path,
    action: &'static str,
    error: &io::Error,
) -> Result<(), OpError> {
    use Choice::*;
    let answer = ctx.ask(question(
        path,
        action,
        error.to_string(),
        [Retry, Abort],
        Retry,
    ));
    ctx.check()?;
    match answer.choice {
        Retry => Ok(()),
        _ => Err(OpError::Aborted),
    }
}

/// Runs `f` until it works or the user gives up.
fn with_retry<T>(
    ctx: &mut OpContext,
    path: &Path,
    action: &'static str,
    mut f: impl FnMut() -> io::Result<T>,
) -> Result<T, OpError> {
    loop {
        match f() {
            Ok(value) => return Ok(value),
            Err(err) => retry(ctx, path, action, &err)?,
        }
    }
}

fn check_space(ctx: &mut OpContext, target: &Path, needed: u64) -> Result<(), OpError> {
    let free = match target.parent().and_then(props::free_space) {
        Some(free) if free < needed => free,
        _ => return Ok(()),
    };
    let answer = ctx.ask(Question {
        choices: vec![Choice::Yes, Choice::Abort],
        default: Choice::Abort,
        ..Question::no_free_space(target.to_owned(), needed, free)
    });
    ctx.check()?;
    match answer.choice {
        Choice::Yes => Ok(()),
        _ => Err(OpError::Aborted),
    }
}

/// Moves bytes from file to file, counting and hashing them.
struct Transfer {
    progress: Progress,
    crc: crc32fast::Hasher,
    buffer: Vec<u8>,
}

impl Transfer {
    fn new(total_files: u64, total_bytes: u64) -> Self {
        Self {
            progress: Progress {
                total_files,
                total_bytes,
                ..Progress::default()
            },
            crc: crc32fast::Hasher::new(),
            buffer: vec![0; BUFFER],
        }
    }

    /// `Split` and `Combine`: copies `size` bytes. The names are for
    /// questions and the progress.
    fn copy(
        &mut self,
        ctx: &mut OpContext,
        (source, input): (&Path, &mut File),
        (target, output): (&Path, &mut File),
        size: u64,
    ) -> Result<(), OpError> {
        self.progress.current_from = source.to_owned();
        self.progress.current_to = target.to_owned();
        self.progress.current_total_bytes = size;
        self.progress.current_done_bytes = 0;
        let mut left = size;
        while left > 0 {
            ctx.progress(&self.progress);
            ctx.check()?;
            let most = left.min(self.buffer.len() as u64) as usize;
            let n = match input.read(&mut self.buffer[..most]) {
                Ok(0) => {
                    return Err(OpError::Io {
                        path: source.to_owned(),
                        source: io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "the file got shorter while it was read",
                        ),
                    });
                }
                Ok(n) => n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    retry(ctx, source, "read", &err)?;
                    continue;
                }
            };
            self.crc.update(&self.buffer[..n]);
            let mut written = 0;
            while written < n {
                match output.write(&self.buffer[written..n]) {
                    Ok(0) => retry(ctx, target, "write", &io::ErrorKind::WriteZero.into())?,
                    Ok(more) => written += more,
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    Err(err) => retry(ctx, target, "write", &err)?,
                }
            }
            left -= n as u64;
            self.progress.current_done_bytes += n as u64;
            self.progress.done_bytes += n as u64;
        }
        self.progress.done_files += 1;
        ctx.progress(&self.progress);
        Ok(())
    }
}

// --- sizes ------------------------------------------------------------------

/// How large the parts are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartSize {
    /// This many bytes; the last part has the rest.
    Bytes(u64),
    /// As large as it takes for this many parts.
    Parts(u64),
}

/// What a split makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SplitPlan {
    /// The size of all parts but the last.
    pub part_size: u64,
    /// How many parts. Fewer than asked for when the bytes do not suffice.
    pub parts: u64,
}

/// More parts than this, and upstream asks whether that is meant
/// (`rsSplitMsgManyParts`).
pub const MANY_PARTS: u64 = 100;

/// More parts than this are a mistake: no directory is fit for them.
const MOST_PARTS: u64 = 1_000_000;

/// Calculates part size and number for a file of `len` bytes
/// (`TfrmSplitter.SetNumberOfPart` and `SetSizeOfPart`). `None` when there is
/// nothing to split or no size.
pub fn split_plan(len: u64, size: PartSize) -> Option<SplitPlan> {
    let part_size = match size {
        PartSize::Bytes(bytes) => bytes,
        PartSize::Parts(0) => 0,
        PartSize::Parts(parts) => len.div_ceil(parts),
    };
    (len > 0 && part_size > 0).then(|| SplitPlan {
        part_size,
        parts: len.div_ceil(part_size),
    })
}

/// The part sizes upstream offers (`rsSplitPreDefinedSizes`), as
/// [`parse_part_size`] reads them; without "Automatic", which fills one disk
/// after the other.
pub const PART_SIZE_PRESETS: [&str; 8] = [
    "1457664B - 3.5\" High Density 1.44M",
    "1213952B - 5.25\" High Density 1.2M",
    "730112B - 3.5\" Double Density 720K",
    "362496B - 5.25\" Double Density 360K",
    "98078KB - ZIP 100MB",
    "650MB - CD 650MB",
    "700MB - CD 700MB",
    "4482MB - DVD+R",
];

/// Reads a part size: a whole number and maybe a unit B, K, M, G or T
/// (powers of 1024), whatever follows (`TfrmSplitter.StrConvert`). Without a
/// unit the number counts `unit` bytes.
pub fn parse_part_size(text: &str, unit: u64) -> Option<u64> {
    let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let end = text.find(|c: char| !c.is_ascii_digit());
    let (number, rest) = text.split_at(end.unwrap_or(text.len()));
    let unit = match rest.chars().next().map(|c| c.to_ascii_lowercase()) {
        None => unit,
        Some('b') => 1,
        Some('k') => 1 << 10,
        Some('m') => 1 << 20,
        Some('g') => 1 << 30,
        Some('t') => 1 << 40,
        Some(_) => return None,
    };
    let size = number.parse::<u64>().ok()?.checked_mul(unit)?;
    (size > 0).then_some(size)
}

// --- summary ----------------------------------------------------------------

/// The contents of the verification file Total Commander and upstream write
/// beside the parts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SplitSummary {
    /// The name of the whole file, never a path.
    pub name: Option<OsString>,
    /// Its size.
    pub size: Option<u64>,
    /// Its CRC32.
    pub crc32: Option<u32>,
}

impl SplitSummary {
    /// Reads one (`TryToGetInfoFromTheCRC32VerificationFile`).
    pub fn parse(text: &[u8]) -> Self {
        let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(text);
        let mut summary = Self::default();
        let mut has_utf8 = false;
        for line in text.split(|&b| b == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let Some(at) = memchr::memchr(b'=', line) else {
                continue;
            };
            let value = &line[at + 1..];
            let word = std::str::from_utf8(value).unwrap_or_default().trim();
            match line[..at].trim_ascii().to_ascii_lowercase().as_slice() {
                b"filenameutf8" => {
                    if let Some(name) = file_name(value) {
                        summary.name = Some(name);
                        has_utf8 = true;
                    }
                }
                b"filename" if !has_utf8 => {
                    summary.name = file_name(decode(value).as_bytes()).or(summary.name);
                }
                b"size" => summary.size = word.parse().ok(),
                b"crc32" => summary.crc32 = u32::from_str_radix(word, 16).ok(),
                _ => {}
            }
        }
        summary
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The text of the file (`TFileSystemSplitOperation.MainExecute`): the
    /// name twice, once for old programs with `_` for what they may not
    /// know.
    fn to_text(name: &OsStr, size: u64, crc32: u32) -> Vec<u8> {
        let end = if cfg!(windows) { "\r\n" } else { "\n" };
        let plain: String = name
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii() { c } else { '_' })
            .collect();
        let mut text = format!("filename={plain}{end}filenameutf8=").into_bytes();
        text.extend(name.as_encoded_bytes());
        text.extend(format!("{end}size={size}{end}crc32={crc32:08X}{end}").bytes());
        text
    }
}

/// A name from outside: only the last part, so it stays in the target
/// directory.
fn file_name(name: &[u8]) -> Option<OsString> {
    #[cfg(unix)]
    let name = {
        use std::os::unix::ffi::OsStrExt as _;
        OsStr::from_bytes(name).to_owned()
    };
    #[cfg(not(unix))]
    let name = OsString::from(&*decode(name));
    if name.as_encoded_bytes().contains(&0) {
        return None;
    }
    Path::new(&name).file_name().map(Into::into)
}

/// `CRC` in capitals after a name in capitals, as Total Commander does.
fn summary_extension(stem: &OsStr) -> &'static str {
    let stem = stem.to_string_lossy();
    if stem == stem.to_uppercase() {
        "CRC"
    } else {
        "crc"
    }
}

// --- split ------------------------------------------------------------------

/// How to split.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SplitOptions {
    /// The size of the parts.
    pub size: PartSize,
    /// Write `name.crc`, with which combining checks the result
    /// (`RequireACRC32VerificationFile`; on in upstream's form). The parts
    /// are then `name.001` instead of `name.ext.001`.
    pub summary: bool,
}

/// Digits of the part numbers: three, or as many as the count needs.
fn number_width(parts: u64) -> usize {
    parts.to_string().len().max(3)
}

fn with_suffix(name: &OsStr, suffix: &str) -> OsString {
    let mut name = name.to_owned();
    name.push(".");
    name.push(suffix);
    name
}

/// The path of part `number` (from 1) of `parts`.
pub fn part_path(source: &Path, dir: &Path, number: u64, parts: u64, summary: bool) -> PathBuf {
    let name = if summary {
        // Like Total Commander.
        source.file_stem()
    } else {
        source.file_name()
    };
    let width = number_width(parts);
    dir.join(with_suffix(
        name.unwrap_or_default(),
        &format!("{number:0width$}"),
    ))
}

/// The path of the verification file.
pub fn summary_path(source: &Path, dir: &Path) -> PathBuf {
    let stem = source.file_stem().unwrap_or_default();
    dir.join(with_suffix(stem, summary_extension(stem)))
}

/// Splits a file into parts.
#[derive(Clone, Debug)]
pub struct SplitOperation {
    source: PathBuf,
    target_dir: PathBuf,
    options: SplitOptions,
}

impl SplitOperation {
    /// Splits `source` into parts in `target_dir`, which is created.
    pub fn new(source: PathBuf, target_dir: PathBuf, options: SplitOptions) -> Self {
        Self {
            source,
            target_dir,
            options,
        }
    }

    /// Asks about targets that exist.
    fn check_targets(&self, ctx: &mut OpContext, targets: &[PathBuf]) -> Result<(), OpError> {
        use Choice::*;
        let mut overwrite_all = false;
        for target in targets {
            ctx.check()?;
            if !exists(target) {
                continue;
            }
            if same_place(target, &self.source) {
                return Err(OpError::Invalid(format!(
                    "a part would replace the file itself: {}",
                    target.display()
                )));
            }
            if target.is_dir() {
                return Err(io_error(target)(io::ErrorKind::IsADirectory.into()));
            }
            if overwrite_all {
                continue;
            }
            let answer = ctx.ask(Question {
                kind: QuestionKind::FileExists {
                    source: facts(&self.source),
                    target: facts(target),
                },
                choices: vec![Overwrite, OverwriteAll, Abort],
                default: Overwrite,
                on_close: Abort,
            });
            ctx.check()?;
            match answer.choice {
                Overwrite => {}
                OverwriteAll => overwrite_all = true,
                _ => return Err(OpError::Aborted),
            }
        }
        Ok(())
    }
}

impl Operation for SplitOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.check()?;
        let source = self.source.as_path();
        let summary = self.options.summary;
        let mut input = open_regular(source).map_err(io_error(source))?;
        let len = input.metadata().map_err(io_error(source))?.len();
        let Some(plan) = split_plan(len, self.options.size) else {
            return Err(OpError::Invalid(if len == 0 {
                format!("the file is empty: {}", source.display())
            } else {
                "no part size".into()
            }));
        };
        if plan.parts > MOST_PARTS {
            return Err(OpError::Invalid(format!(
                "{} parts are too many",
                plan.parts
            )));
        }
        let dir = self.target_dir.as_path();
        with_retry(ctx, dir, "create directory", || fs::create_dir_all(dir))?;

        let path = |number| part_path(source, dir, number, plan.parts, summary);
        let mut targets: Vec<_> = (1..=plan.parts).map(path).collect();
        if summary {
            targets.push(summary_path(source, dir));
        }
        self.check_targets(ctx, &targets)?;
        // Without the size in a summary, combining takes all there are.
        let next = path(plan.parts + 1);
        if !summary && exists(&next) {
            let message = "it is left from another split, and combining would \
                           take it for a part of this one";
            let choices = [Choice::Ignore, Choice::Abort];
            let answer = ctx.ask(question(&next, "go with", message, choices, Choice::Abort));
            ctx.check()?;
            if answer.choice != Choice::Ignore {
                return Err(OpError::Aborted);
            }
        }
        check_space(ctx, &targets[0], len)?;

        let mut transfer = Transfer::new(plan.parts, len);
        let mut files = Vec::new();
        for (number, target) in (1..=plan.parts).zip(&targets) {
            let mut file = with_retry(ctx, target, "create", || PartialFile::create(target))?;
            let size = plan.part_size.min(len - (number - 1) * plan.part_size);
            let output = file.file().map_err(io_error(target))?;
            transfer.copy(ctx, (source, &mut input), (target, output), size)?;
            file.close();
            files.push(file);
        }
        if input.metadata().map_err(io_error(source))?.len() != len {
            return Err(OpError::Invalid(format!(
                "the file changed while it was read: {}",
                source.display()
            )));
        }
        if summary {
            let target = &targets[targets.len() - 1];
            let name = source.file_name().unwrap_or_default();
            let text = SplitSummary::to_text(name, len, transfer.crc.clone().finalize());
            files.push(with_retry(ctx, target, "write", || {
                let mut file = PartialFile::create(target)?;
                file.file()?.write_all(&text)?;
                file.close();
                Ok(file)
            })?);
        }

        ctx.check()?;
        for (at, (file, target)) in files.iter_mut().zip(&targets).enumerate() {
            if let Err(err) = with_retry(ctx, target, "write", || file.commit(target)) {
                for target in &targets[..at] {
                    let _ = fs::remove_file(target);
                }
                return Err(err);
            }
        }
        ctx.progress_now(&transfer.progress);
        Ok(OpOutcome { complete: true })
    }
}

// --- combine ----------------------------------------------------------------

/// What combining the selected files would do, to show before it starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CombineProposal {
    /// The parts, in order.
    pub parts: Vec<PathBuf>,
    /// Their size together.
    pub total: u64,
    /// The file they make.
    pub target: PathBuf,
    /// What the verification file says, if there is one.
    pub summary: Option<SplitSummary>,
    /// The first part that is not there.
    pub missing: Option<PathBuf>,
}

/// The number of a part, by its extension: only digits, not 0.
fn part_number(path: &Path) -> Option<u64> {
    let extension = path.extension()?.to_str()?;
    let digits = extension.bytes().all(|b| b.is_ascii_digit());
    extension.parse().ok().filter(|&n| digits && n > 0)
}

fn is_summary(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("crc"))
}

/// Finds out what to combine (`cm_FileLinker`). One selected file is one of
/// the parts or the verification file, and the others are looked for beside
/// it. Several are the parts: by number if they are a series, else as they
/// are; a verification file among a series is not a part. Reads the disk.
pub fn propose_combine(selected: &[PathBuf], target_dir: &Path) -> io::Result<CombineProposal> {
    if let [one] = selected {
        return find_series(one, target_dir);
    }
    let Some(first) = selected.iter().find(|path| !is_summary(path)) else {
        return Err(not_a_part());
    };
    let stem = first.file_stem().unwrap_or_default();
    let mut parts: Vec<PathBuf> = selected.to_vec();
    let mut summary = None;
    let of_series = |path: &PathBuf| {
        path.file_stem() == Some(stem) && (part_number(path).is_some() || is_summary(path))
    };
    if selected.iter().all(of_series) {
        parts.retain(|path| !is_summary(path));
        parts.sort_by_key(|path| part_number(path));
        summary = read_summary(first.parent().unwrap_or(Path::new("")), stem);
    }
    let mut total = 0;
    for part in &parts {
        total += open_regular(part)?.metadata()?.len();
    }
    Ok(CombineProposal {
        target: target_dir.join(target_name(stem, summary.as_ref())),
        parts,
        total,
        summary,
        missing: None,
    })
}

fn target_name(stem: &OsStr, summary: Option<&SplitSummary>) -> OsString {
    summary
        .and_then(|summary| summary.name.clone())
        .unwrap_or_else(|| stem.to_owned())
}

fn not_a_part() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "not a part of a split file (name.001, name.002, …)",
    )
}

/// Reads `stem.crc`, in either case of its extension.
fn read_summary(dir: &Path, stem: &OsStr) -> Option<SplitSummary> {
    ["crc", "CRC"].into_iter().find_map(|extension| {
        let file = open_regular(&dir.join(with_suffix(stem, extension))).ok()?;
        let mut text = Vec::new();
        file.take(1 << 16).read_to_end(&mut text).ok()?;
        Some(SplitSummary::parse(&text)).filter(|summary| !summary.is_empty())
    })
}

/// Looks for the series `part` is of (upstream's `RequireDynamicMode`).
fn find_series(part: &Path, target_dir: &Path) -> io::Result<CombineProposal> {
    let (Some(dir), Some(stem)) = (part.parent(), part.file_stem()) else {
        return Err(not_a_part());
    };
    let wanted = match part_number(part) {
        Some(_) => part.extension().map(OsStr::len),
        None if is_summary(part) => None,
        None => return Err(not_a_part()),
    };
    // Digits of the number → number → file.
    let mut series: BTreeMap<usize, BTreeMap<u64, (PathBuf, u64)>> = BTreeMap::new();
    let listed = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    for item in fs::read_dir(listed)? {
        let path = dir.join(item?.file_name());
        if path.file_stem() != Some(stem) {
            continue;
        }
        let Some(number) = part_number(&path) else {
            continue;
        };
        let width = path.extension().map_or(0, OsStr::len);
        if let Ok(metadata) = fs::metadata(&path)
            && metadata.is_file()
        {
            let numbers = series.entry(width).or_default();
            numbers.insert(number, (path, metadata.len()));
        }
    }
    let width = wanted.unwrap_or_else(|| {
        let most = series.iter().max_by_key(|(_, numbers)| numbers.len());
        most.map_or(3, |(&width, _)| width)
    });
    let numbers = series.remove(&width).unwrap_or_default();
    let last = numbers.keys().next_back().copied().unwrap_or(0);
    let summary = read_summary(dir, stem);
    let size = summary.as_ref().and_then(|summary| summary.size);

    let (mut parts, mut total) = (Vec::new(), 0);
    let mut missing = None;
    for number in 1.. {
        // All there is, or all there has to be.
        let done = match size {
            Some(size) => number > 1 && total >= size,
            None => number > 1 && number > last,
        };
        if done {
            break;
        }
        match numbers.get(&number) {
            Some((path, len)) => {
                parts.push(path.clone());
                total += len;
            }
            None => {
                missing = Some(dir.join(with_suffix(stem, &format!("{number:0width$}"))));
                break;
            }
        }
    }
    Ok(CombineProposal {
        target: target_dir.join(target_name(stem, summary.as_ref())),
        parts,
        total,
        summary,
        missing,
    })
}

#[derive(Clone, Debug)]
enum Parts {
    Series {
        part: PathBuf,
        target_dir: PathBuf,
    },
    Files {
        parts: Vec<PathBuf>,
        target: PathBuf,
        summary: Option<SplitSummary>,
    },
}

/// Puts parts together to one file.
#[derive(Clone, Debug)]
pub struct CombineOperation {
    parts: Parts,
}

impl CombineOperation {
    /// Combines the series that `part` is of (any part, or the `.crc` file)
    /// into `target_dir`; asks for parts that are missing.
    pub fn series(part: PathBuf, target_dir: PathBuf) -> Self {
        Self {
            parts: Parts::Series { part, target_dir },
        }
    }

    /// Combines `parts` in this order into `target`; with a `summary` the
    /// result is checked.
    pub fn files(parts: Vec<PathBuf>, target: PathBuf, summary: Option<SplitSummary>) -> Self {
        Self {
            parts: Parts::Files {
                parts,
                target,
                summary,
            },
        }
    }

    fn find(
        &self,
        ctx: &mut OpContext,
    ) -> Result<(Vec<PathBuf>, PathBuf, Option<SplitSummary>), OpError> {
        let (part, target_dir) = match &self.parts {
            Parts::Files {
                parts,
                target,
                summary,
            } => return Ok((parts.clone(), target.clone(), summary.clone())),
            Parts::Series { part, target_dir } => (part, target_dir),
        };
        loop {
            ctx.check()?;
            let found = find_series(part, target_dir).map_err(io_error(part))?;
            let Some(missing) = found.missing else {
                return Ok((found.parts, found.target, found.summary));
            };
            // `BegForPresenceOfThisFile`.
            let err = io::Error::new(
                io::ErrorKind::NotFound,
                "this part is missing. Make it available and try again",
            );
            retry(ctx, &missing, "find", &err)?;
        }
    }
}

impl Operation for CombineOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        use Choice::*;
        ctx.check()?;
        let (parts, target, summary) = self.find(ctx)?;
        let summary = summary.unwrap_or_default();
        if parts.is_empty() {
            return Err(OpError::Invalid("no parts".into()));
        }
        // All of them, before anything is written.
        let mut sizes = Vec::new();
        for part in &parts {
            if same_place(part, &target) {
                return Err(OpError::Invalid(format!(
                    "the result would replace one of its parts: {}",
                    target.display()
                )));
            }
            let len = with_retry(ctx, part, "read", || open_regular(part)?.metadata())?.len();
            sizes.push(len);
        }
        let total: u64 = sizes.iter().sum();
        if let Some(size) = summary.size
            && size != total
        {
            return Err(OpError::Invalid(format!(
                "the parts have {total} bytes together, but {} has to have {size}",
                target.display()
            )));
        }

        if let Some(dir) = target.parent() {
            with_retry(ctx, dir, "create directory", || fs::create_dir_all(dir))?;
        }
        if exists(&target) {
            if target.is_dir() {
                return Err(io_error(&target)(io::ErrorKind::IsADirectory.into()));
            }
            let answer = ctx.ask(Question {
                kind: QuestionKind::FileExists {
                    source: FileFacts {
                        size: total,
                        ..facts(&parts[0])
                    },
                    target: facts(&target),
                },
                choices: vec![Overwrite, Abort],
                default: Overwrite,
                on_close: Abort,
            });
            ctx.check()?;
            if answer.choice != Overwrite {
                return Err(OpError::Aborted);
            }
        }
        check_space(ctx, &target, total)?;

        let mut transfer = Transfer::new(parts.len() as u64, total);
        let mut file = with_retry(ctx, &target, "create", || PartialFile::create(&target))?;
        for (part, size) in parts.iter().zip(sizes) {
            let mut input = with_retry(ctx, part, "read", || open_regular(part))?;
            let output = file.file().map_err(io_error(&target))?;
            transfer.copy(ctx, (part, &mut input), (&target, output), size)?;
        }

        let crc32 = transfer.crc.clone().finalize();
        let mut complete = true;
        if let Some(expected) = summary.crc32
            && expected != crc32
        {
            // `rsMsgBadCRC32`.
            let message = format!(
                "its CRC32 is {crc32:08X} and has to be {expected:08X}. \
                 Keep the damaged file anyway?"
            );
            let answer = ctx.ask(question(&target, "verify", message, [Yes, No], No));
            ctx.check()?;
            if answer.choice != Yes {
                return Err(OpError::Aborted);
            }
            complete = false;
        }
        ctx.check()?;
        with_retry(ctx, &target, "write", || file.commit(&target))?;
        ctx.progress_now(&transfer.progress);
        Ok(OpOutcome { complete })
    }
}

#[cfg(test)]
mod tests;
