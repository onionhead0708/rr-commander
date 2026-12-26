// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Changing archives: packing files in (upstream `TWcxArchiveCopyInOperation`)
//! and deleting entries (`TWcxArchiveDeleteOperation`,
//! `doublecmd/src/filesources/wcxarchive/`).
//!
//! Both write a new archive into a temporary file next to the old one,
//! copying the entries that stay (zip entries without recompressing) and
//! adding the new ones, and replace the old archive only at the end.

use dc_core::journal::{Action, Area};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use dc_core::{
    entry::FileEntry,
    operation::{OpContext, OpError, OpOutcome, Operation, Progress},
    options::FileExists,
};

use crate::{
    backend::{ArchiveBackend, Packed, Packing, Removal},
    format::{Compression, Format},
    index::{Index, normalize},
    pack::{NewItem, PackPlan, Source},
    read::{decoder, other, read_index},
    replace::{Stamp, replace, resolve_link},
};

/// Marks a read cancelled by the operation inside an `io::Error`.
#[derive(Debug)]
struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

fn is_cancelled(err: &io::Error) -> bool {
    err.get_ref().is_some_and(|e| e.is::<Cancelled>())
}

/// A source file read for packing, reporting progress and stopping on
/// cancel.
struct Feed<'a> {
    file: BufReader<File>,
    ctx: &'a mut OpContext,
    progress: &'a mut Progress,
}

impl Read for Feed<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.ctx.check().is_err() {
            return Err(io::Error::other(Cancelled));
        }
        let n = self.file.read(buf)?;
        self.progress.current_done_bytes += n as u64;
        self.progress.done_bytes += n as u64;
        self.ctx.progress(self.progress);
        Ok(n)
    }
}

/// The temporary file of a rewrite; removed unless it replaced the archive.
struct Temp {
    path: PathBuf,
    keep: bool,
}

impl Temp {
    fn create(archive: &Path) -> io::Result<(Self, File)> {
        let dir = archive.parent().unwrap_or(Path::new("."));
        let name = archive.file_name().unwrap_or_default().to_string_lossy();
        for n in 0..1000u32 {
            let path = dir.join(format!(".{name}.dc{}-{n}.tmp", std::process::id()));
            match File::create_new(&path) {
                Ok(file) => return Ok((Self { path, keep: false }, file)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("no free temporary name"))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// The archive that `keep` and `add` of [`rewrite`] were made for.
struct Old {
    /// `None` if there is none yet.
    stamp: Option<Stamp>,
    index: Index,
}

impl Old {
    fn read(archive: &Path, format: Format) -> Result<Self, OpError> {
        let stamp = Stamp::of(archive).map_err(io_at(archive))?;
        let index = if stamp.is_some() {
            read_index(archive, format).map_err(io_at(archive))?
        } else {
            Index::default()
        };
        Ok(Self { stamp, index })
    }
}

/// Writes `archive` anew: the entries of `old` that `keep` accepts, then
/// `add`. A link stays a link. An error if the archive is not `old` any more.
fn rewrite(
    ctx: &mut OpContext,
    archive: &Path,
    format: Format,
    old: &Old,
    keep: &dyn Fn(&str) -> bool,
    add: &[NewItem],
    progress: &mut Progress,
) -> Result<(), OpError> {
    let target = resolve_link(archive).map_err(io_at(archive))?;
    let (mut temp, file) = Temp::create(&target).map_err(io_at(archive))?;
    // Nobody may read the new file who may not read the old one.
    if let Ok(metadata) = fs::metadata(&target) {
        let _ = fs::set_permissions(&temp.path, metadata.permissions());
    }
    let exists = old.stamp.is_some();
    match format {
        Format::Zip => rewrite_zip(ctx, archive, exists, file, keep, add, progress)?,
        Format::Tar(c) => {
            let heirs = heirs(&old.index, keep);
            rewrite_tar(ctx, archive, exists, c, file, &heirs, keep, add, progress)?;
        }
        Format::SevenZ => refuse_read_only(format)?,
    }
    ctx.check()?;
    replace(&temp.path, &target, &old.stamp).map_err(io_at(archive))?;
    temp.keep = true;
    Ok(())
}

/// Maps errors of one step: a cancel inside a `Feed`, else `path`.
fn io_at(path: &Path) -> impl Fn(io::Error) -> OpError + '_ {
    move |source| {
        if is_cancelled(&source) {
            OpError::Aborted
        } else {
            OpError::Io {
                path: path.to_owned(),
                source,
            }
        }
    }
}

fn zip_at(path: &Path) -> impl Fn(zip::result::ZipError) -> OpError + '_ {
    move |err| match err {
        zip::result::ZipError::Io(e) => io_at(path)(e),
        other => OpError::Io {
            path: path.to_owned(),
            source: io::Error::other(other.to_string()),
        },
    }
}

fn zip_options(entry: &FileEntry) -> zip::write::SimpleFileOptions {
    let mut options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(entry.size >= 0xFFFF_FFFF);
    if let Some(dt) = entry.modified.and_then(crate::time::to_dos) {
        options = options.last_modified_time(dt);
    }
    if let Some(mode) = entry.mode {
        options = options.unix_permissions(mode & 0o7777);
    }
    options
}

fn rewrite_zip(
    ctx: &mut OpContext,
    archive: &Path,
    exists: bool,
    out: File,
    keep: &dyn Fn(&str) -> bool,
    add: &[NewItem],
    progress: &mut Progress,
) -> Result<(), OpError> {
    let mut w = zip::ZipWriter::new(BufWriter::new(out));
    if exists {
        let file = File::open(archive).map_err(io_at(archive))?;
        let mut old = zip::ZipArchive::new(BufReader::new(file)).map_err(zip_at(archive))?;
        for i in 0..old.len() {
            ctx.check()?;
            let entry = old.by_index_raw(i).map_err(zip_at(archive))?;
            let name = entry.name().map_err(zip_at(archive))?.into_owned();
            // Names we would not show are kept as they are.
            if normalize(&name).is_none_or(|p| keep(&p)) {
                w.raw_copy_file(entry).map_err(zip_at(archive))?;
            }
        }
    }
    for item in add {
        ctx.check()?;
        let options = zip_options(&item.entry);
        match &item.source {
            Source::Dir => w
                .add_directory(format!("{}/", item.path), options)
                .map_err(zip_at(archive))?,
            Source::Symlink(target) => w
                .add_symlink(item.path.clone(), target.to_string_lossy(), options)
                .map_err(zip_at(archive))?,
            Source::File(path) => {
                begin_file(progress, path, &item.entry);
                w.start_file(item.path.clone(), options)
                    .map_err(zip_at(archive))?;
                let file = File::open(path).map_err(io_at(path))?;
                let mut feed = Feed {
                    file: BufReader::new(file),
                    ctx,
                    progress,
                };
                io::copy(&mut feed, &mut w).map_err(io_at(path))?;
                progress.done_files += 1;
            }
        }
    }
    let out = w.finish().map_err(zip_at(archive))?;
    let file = out
        .into_inner()
        .map_err(|e| io_at(archive)(e.into_error()))?;
    file.sync_all().map_err(io_at(archive))
}

fn begin_file(progress: &mut Progress, path: &Path, entry: &FileEntry) {
    progress.current_from = path.to_owned();
    progress.current_total_bytes = entry.size;
    progress.current_done_bytes = 0;
}

/// A compressing writer for a tar stream.
enum Encoder<W: Write> {
    Plain(W),
    Gzip(flate2::write::GzEncoder<W>),
    Bzip2(bzip2::write::BzEncoder<W>),
    Xz(lzma_rust2::XzWriter<W>),
    Zstd(zstd::Encoder<'static, W>),
}

impl<W: Write> Encoder<W> {
    fn new(w: W, compression: Compression) -> io::Result<Self> {
        Ok(match compression {
            Compression::None => Self::Plain(w),
            Compression::Gzip => Self::Gzip(flate2::write::GzEncoder::new(
                w,
                flate2::Compression::default(),
            )),
            Compression::Bzip2 => Self::Bzip2(bzip2::write::BzEncoder::new(
                w,
                bzip2::Compression::default(),
            )),
            Compression::Xz => Self::Xz(
                lzma_rust2::XzWriter::new(w, lzma_rust2::XzOptions::with_preset(6))
                    .map_err(other)?,
            ),
            Compression::Zstd => Self::Zstd(zstd::Encoder::new(w, 0)?),
        })
    }

    fn finish(self) -> io::Result<W> {
        match self {
            Self::Plain(w) => Ok(w),
            Self::Gzip(e) => e.finish(),
            Self::Bzip2(e) => e.finish(),
            Self::Xz(e) => e.finish().map_err(other),
            Self::Zstd(e) => e.finish(),
        }
    }
}

impl<W: Write> Write for Encoder<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(w) => w.write(buf),
            Self::Gzip(e) => e.write(buf),
            Self::Bzip2(e) => e.write(buf),
            Self::Xz(e) => e.write(buf),
            Self::Zstd(e) => e.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(w) => w.flush(),
            Self::Gzip(e) => e.flush(),
            Self::Bzip2(e) => e.flush(),
            Self::Xz(e) => e.flush(),
            Self::Zstd(e) => e.flush(),
        }
    }
}

fn tar_header(entry: &FileEntry, kind: tar::EntryType, size: u64) -> tar::Header {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(kind);
    header.set_size(size);
    header.set_mode(entry.mode.map_or(
        if kind == tar::EntryType::Directory {
            0o755
        } else {
            0o644
        },
        |m| m & 0o7777,
    ));
    let mtime = entry
        .modified
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    header.set_mtime(mtime);
    if let (Some(uid), Some(gid)) = (entry.uid, entry.gid) {
        header.set_uid(u64::from(uid));
        header.set_gid(u64::from(gid));
    }
    header
}

/// Tar hard links have no data of their own. If the entry they name goes,
/// its data goes to the first link that stays: who gets it, by the path of
/// the entry.
fn heirs(index: &Index, keep: &dyn Fn(&str) -> bool) -> HashMap<String, String> {
    let mut heirs = HashMap::new();
    for item in index.items() {
        if let Some(target) = &item.hard_link
            && keep(&item.path)
            && !keep(target)
        {
            heirs
                .entry(target.clone())
                .or_insert_with(|| item.path.clone());
        }
    }
    heirs
}

#[allow(clippy::too_many_arguments)]
fn rewrite_tar(
    ctx: &mut OpContext,
    archive: &Path,
    exists: bool,
    compression: Compression,
    out: File,
    heirs: &HashMap<String, String>,
    keep: &dyn Fn(&str) -> bool,
    add: &[NewItem],
    progress: &mut Progress,
) -> Result<(), OpError> {
    let encoder = Encoder::new(BufWriter::new(out), compression).map_err(io_at(archive))?;
    let mut b = tar::Builder::new(encoder);
    b.follow_symlinks(false);
    if exists {
        let input = decoder(File::open(archive).map_err(io_at(archive))?, compression)
            .map_err(io_at(archive))?;
        let mut old = tar::Archive::new(input);
        for entry in old.entries().map_err(io_at(archive))? {
            ctx.check()?;
            let mut entry = entry.map_err(io_at(archive))?;
            let raw = entry
                .path()
                .map_err(io_at(archive))?
                .to_string_lossy()
                .into_owned();
            let path = normalize(&raw);
            let mut header = entry.header().clone();
            use tar::EntryType as T;
            if !path.as_deref().is_none_or(keep) {
                if let Some(heir) = path.and_then(|p| heirs.get(&p))
                    && matches!(header.entry_type(), T::Regular | T::Continuous)
                {
                    b.append_data(&mut header, heir, &mut entry)
                        .map_err(io_at(archive))?;
                }
                continue;
            }
            match header.entry_type() {
                T::XGlobalHeader | T::XHeader | T::GNULongName | T::GNULongLink => {}
                T::Symlink | T::Link => {
                    let link = entry
                        .link_name()
                        .map_err(io_at(archive))?
                        .map(|p| p.into_owned())
                        .unwrap_or_default();
                    let heir = (header.entry_type() == T::Link)
                        .then(|| normalize(&link.to_string_lossy()))
                        .flatten()
                        .and_then(|target| heirs.get(&target));
                    let link = match heir {
                        // It has the data already.
                        Some(heir) if path.as_ref() == Some(heir) => continue,
                        Some(heir) => PathBuf::from(heir),
                        None => link,
                    };
                    b.append_link(&mut header, &raw, &link)
                        .map_err(io_at(archive))?;
                }
                _ => b
                    .append_data(&mut header, &raw, &mut entry)
                    .map_err(io_at(archive))?,
            }
        }
    }
    for item in add {
        ctx.check()?;
        match &item.source {
            Source::Dir => {
                let mut h = tar_header(&item.entry, tar::EntryType::Directory, 0);
                b.append_data(&mut h, format!("{}/", item.path), io::empty())
                    .map_err(io_at(archive))?;
            }
            Source::Symlink(target) => {
                let mut h = tar_header(&item.entry, tar::EntryType::Symlink, 0);
                b.append_link(&mut h, &item.path, target)
                    .map_err(io_at(archive))?;
            }
            Source::File(path) => {
                begin_file(progress, path, &item.entry);
                // The size as read now; the file may have changed since the
                // tree was built.
                let file = File::open(path).map_err(io_at(path))?;
                let size = file.metadata().map_err(io_at(path))?.len();
                let mut h = tar_header(&item.entry, tar::EntryType::Regular, size);
                let feed = Feed {
                    file: BufReader::new(file),
                    ctx,
                    progress,
                };
                b.append_data(&mut h, &item.path, feed.take(size))
                    .map_err(io_at(path))?;
                progress.done_files += 1;
            }
        }
    }
    let encoder = b.into_inner().map_err(io_at(archive))?;
    let out = encoder.finish().map_err(io_at(archive))?;
    let file = out
        .into_inner()
        .map_err(|e| io_at(archive)(e.into_error()))?;
    file.sync_all().map_err(io_at(archive))
}

// --- pack ---------------------------------------------------------------------

/// Options of [`PackOperation`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackOptions {
    /// What to do when an entry of the same name is in the archive
    /// (default: ask). The rename choices do not apply inside an archive.
    pub file_exists: FileExists,
    /// The name a single source gets in the archive instead of its own.
    pub rename: Option<String>,
}

impl Default for PackOptions {
    fn default() -> Self {
        Self {
            file_exists: FileExists::Ask,
            rename: None,
        }
    }
}

/// An error for formats we only read.
pub(crate) fn refuse_read_only(format: Format) -> Result<(), OpError> {
    if format.is_writable() {
        Ok(())
    } else {
        Err(OpError::Invalid("7z archives cannot be changed yet".into()))
    }
}

/// [`ArchiveBackend::pack`] for our own formats.
pub(crate) fn pack_own(
    ctx: &mut OpContext,
    format: Format,
    what: Packing<'_>,
) -> Result<Packed, OpError> {
    refuse_read_only(format)?;
    let archive = what.archive;
    let old = Old::read(archive, format)?;
    let plan = PackPlan::new(
        ctx,
        archive,
        &old.index,
        what.dest,
        what.sources,
        what.options,
    )?;
    let mut progress = plan.progress(archive);
    rewrite(
        ctx,
        archive,
        format,
        &old,
        &|p| !plan.replaced.contains(p),
        &plan.add,
        &mut progress,
    )?;
    ctx.progress_now(&progress);
    let (safe, changed): (Vec<_>, Vec<_>) = plan
        .add
        .into_iter()
        .filter(|item| !item.is_dir())
        .partition(|item| item.is_unchanged());
    Ok(Packed {
        complete: plan.complete,
        files: safe.into_iter().map(|item| item.local).collect(),
        unsure: !changed.is_empty(),
        dirs: plan.dirs,
    })
}

/// Packs local files and directories into an archive directory, creating
/// the archive if it does not exist. Links are stored as links.
pub struct PackOperation {
    archive: PathBuf,
    backend: Arc<dyn ArchiveBackend>,
    dest: String,
    sources: Vec<PathBuf>,
    options: PackOptions,
    packed: Packed,
}

impl PackOperation {
    /// Packs `sources` (absolute local paths) into directory `dest` of
    /// `archive` (`""` for its root).
    pub fn new(
        archive: PathBuf,
        format: Format,
        dest: &str,
        sources: Vec<PathBuf>,
        options: PackOptions,
    ) -> Self {
        Self::with_backend(archive, Arc::new(format), dest, sources, options)
    }

    /// [`Self::new`] with any backend, such as a plugin.
    pub fn with_backend(
        archive: PathBuf,
        backend: Arc<dyn ArchiveBackend>,
        dest: &str,
        sources: Vec<PathBuf>,
        options: PackOptions,
    ) -> Self {
        Self {
            archive,
            backend,
            dest: normalize(dest).unwrap_or_default(),
            sources,
            options,
            packed: Packed::default(),
        }
    }

    /// After a run: the local files and links that are safe in the archive
    /// now ([`Packed::files`]).
    pub fn packed(&self) -> &[PathBuf] {
        &self.packed.files
    }

    /// After a run: the local directories added to or merged into the
    /// archive, parents first (one in the way of a file is not).
    pub fn dirs(&self) -> &[PathBuf] {
        &self.packed.dirs
    }
}

impl Operation for PackOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.set_area(Area::Archives);
        self.packed = Packed::default();
        self.packed = self.backend.pack(
            ctx,
            Packing {
                archive: &self.archive,
                dest: &self.dest,
                sources: &self.sources,
                options: self.options.clone(),
            },
        )?;
        self.packed.log(ctx, &self.archive);
        Ok(OpOutcome {
            complete: self.packed.complete,
        })
    }
}

// --- delete -------------------------------------------------------------------

/// [`ArchiveBackend::delete`] for our own formats.
pub(crate) fn delete_own(
    ctx: &mut OpContext,
    format: Format,
    archive: &Path,
    removal: Removal<'_>,
) -> Result<bool, OpError> {
    refuse_read_only(format)?;
    let old = Old::read(archive, format)?;
    if old.stamp.is_none() {
        return Err(io_at(archive)(io::ErrorKind::NotFound.into()));
    }
    let (gone, complete) = removal.resolve(&old.index);
    let mut progress = Progress {
        total_files: gone.len() as u64,
        current_from: archive.to_owned(),
        ..Progress::default()
    };
    if !gone.is_empty() {
        rewrite(
            ctx,
            archive,
            format,
            &old,
            &|p| !gone.contains(p),
            &[],
            &mut progress,
        )?;
    }
    progress.done_files = progress.total_files;
    ctx.progress_now(&progress);
    Ok(complete)
}

/// Deletes entries (directories with their contents) from an archive.
pub struct DeleteInArchiveOperation {
    archive: PathBuf,
    backend: Arc<dyn ArchiveBackend>,
    paths: Vec<String>,
}

impl DeleteInArchiveOperation {
    /// Deletes `paths` (inside the archive) from `archive`.
    pub fn new(archive: PathBuf, format: Format, paths: Vec<String>) -> Self {
        Self::with_backend(archive, Arc::new(format), paths)
    }

    /// [`Self::new`] with any backend, such as a plugin.
    pub fn with_backend(
        archive: PathBuf,
        backend: Arc<dyn ArchiveBackend>,
        paths: Vec<String>,
    ) -> Self {
        Self {
            archive,
            backend,
            paths,
        }
    }
}

impl Operation for DeleteInArchiveOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.set_area(Area::Archives);
        let removal = Removal::Tree(&self.paths);
        let complete = self.backend.delete(ctx, &self.archive, removal)?;
        for path in &self.paths {
            ctx.done(Action::Delete, &self.archive.join(path), None);
        }
        Ok(OpOutcome { complete })
    }
}
