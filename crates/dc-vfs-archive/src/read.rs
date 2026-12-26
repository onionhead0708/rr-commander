// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Reading archives: the list of entries, and the entries' data in archive
//! order.

use std::{
    fs::File,
    io::{self, BufReader, Read},
    path::Path,
    time::{Duration, SystemTime},
};

use dc_core::entry::{EntryKind, FileEntry};

use crate::{
    format::{Compression, Format},
    index::{Index, Item, name, normalize},
};

/// The decompressing reader for a tar stream.
pub(crate) fn decoder(file: File, compression: Compression) -> io::Result<Box<dyn Read>> {
    let file = BufReader::new(file);
    Ok(match compression {
        Compression::None => Box::new(file),
        Compression::Gzip => Box::new(flate2::read::MultiGzDecoder::new(file)),
        Compression::Bzip2 => Box::new(bzip2::read::MultiBzDecoder::new(file)),
        Compression::Xz => Box::new(lzma_rust2::XzReader::new(file, true)),
        Compression::Zstd => Box::new(zstd::Decoder::new(file)?),
    })
}

pub(crate) fn other(err: impl std::fmt::Display) -> io::Error {
    io::Error::other(err.to_string())
}

/// A tar or zip unix mode's file type bits.
const S_IFMT: u32 = 0o170_000;
const S_IFLNK: u32 = 0o120_000;

fn entry(path: &str, kind: EntryKind, size: u64) -> FileEntry {
    FileEntry {
        name: name(path).into(),
        kind,
        size,
        modified: None,
        accessed: None,
        created: None,
        mode: None,
        uid: None,
        gid: None,
        attributes: None,
    }
}

/// The callback of [`for_each`]: an entry and, for files and links, its
/// data; returns `false` to stop.
pub type EntryFn<'a> = dyn FnMut(&Item, Option<&mut dyn Read>) -> io::Result<bool> + 'a;

/// Lists `archive`.
pub fn read_index(archive: &Path, format: Format) -> io::Result<Index> {
    let mut items = Vec::new();
    for_each(archive, format, true, &mut |item, data| {
        let mut item = item.clone();
        // Zip and 7z keep a link's target as its data.
        if let (EntryKind::Symlink { target, .. }, Some(data)) = (&mut item.entry.kind, data)
            && target.as_os_str().is_empty()
        {
            let mut text = String::new();
            data.take(64 * 1024).read_to_string(&mut text)?;
            *target = text.into();
        }
        items.push(item);
        Ok(true)
    })?;
    Ok(Index::from_items(items))
}

/// Calls `f` for every entry of `archive`, in archive order, with a reader
/// of its data for files and links (`None` for directories, and for all
/// entries when `headers_only` and the data would cost a decompression).
/// `f` returns `false` to stop. Entries whose names climb out of the
/// archive are left out.
pub fn for_each(
    archive: &Path,
    format: Format,
    headers_only: bool,
    f: &mut EntryFn<'_>,
) -> io::Result<()> {
    match format {
        Format::Zip => zip_each(archive, headers_only, f),
        Format::Tar(compression) => tar_each(archive, compression, f),
        Format::SevenZ => sevenz_each(archive, headers_only, f),
    }
}

// --- zip --------------------------------------------------------------------

fn zip_each(archive: &Path, headers_only: bool, f: &mut EntryFn<'_>) -> io::Result<()> {
    let mut zip = zip::ZipArchive::new(BufReader::new(File::open(archive)?)).map_err(other)?;
    for i in 0..zip.len() {
        let mut file = zip.by_index(i).map_err(other)?;
        let raw_name = file.name().map_err(other)?.into_owned();
        let Some(path) = normalize(&raw_name) else {
            tracing::warn!(archive = %archive.display(), name = raw_name, "unsafe name left out");
            continue;
        };
        let mode = file.unix_mode();
        let kind = if file.is_dir() {
            EntryKind::Dir
        } else if file.is_symlink() || mode.is_some_and(|m| m & S_IFMT == S_IFLNK) {
            EntryKind::Symlink {
                target: Default::default(),
                target_is_dir: None,
            }
        } else {
            EntryKind::File
        };
        let is_dir = kind == EntryKind::Dir;
        let is_link = matches!(kind, EntryKind::Symlink { .. });
        let mut e = entry(&path, kind, if is_dir { 0 } else { file.size() });
        e.modified = zip_mtime(&file);
        e.mode = mode;
        let item = Item {
            path,
            entry: e,
            hard_link: None,
        };
        // Link targets are tiny: always read them.
        let go = if is_dir || (headers_only && !is_link) {
            f(&item, None)?
        } else {
            f(&item, Some(&mut file))?
        };
        if !go {
            break;
        }
    }
    Ok(())
}

/// The Unix time of the extended timestamp field (Info-ZIP `UT`), else the
/// DOS time read as local time, as zip tools write it.
fn zip_mtime<R: Read>(file: &zip::read::ZipFile<'_, R>) -> Option<SystemTime> {
    for field in file.extra_data_fields() {
        if let zip::ExtraField::ExtendedTimestamp(ts) = field
            && let Some(secs) = ts.mod_time()
        {
            return Some(SystemTime::UNIX_EPOCH + Duration::from_secs(u64::from(secs)));
        }
    }
    file.last_modified().and_then(crate::time::from_dos)
}

// --- tar --------------------------------------------------------------------

fn tar_each(archive: &Path, compression: Compression, f: &mut EntryFn<'_>) -> io::Result<()> {
    let mut tar = tar::Archive::new(decoder(File::open(archive)?, compression)?);
    for entry in tar.entries()? {
        let mut entry = entry?;
        let raw_name = entry.path()?.to_string_lossy().into_owned();
        let header = entry.header();
        use tar::EntryType as T;
        let link = || -> io::Result<String> {
            Ok(entry
                .link_name()?
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default())
        };
        let kind = match header.entry_type() {
            T::Directory => EntryKind::Dir,
            T::Regular | T::Continuous | T::GNUSparse => EntryKind::File,
            T::Symlink => EntryKind::Symlink {
                target: link()?.into(),
                target_is_dir: None,
            },
            // A hard link: shown as a file; extraction links it to the
            // entry it names when that one was extracted too.
            T::Link => EntryKind::File,
            T::Char | T::Block | T::Fifo => EntryKind::Special,
            _ => continue,
        };
        let hard_link = if header.entry_type() == T::Link {
            normalize(&link()?)
        } else {
            None
        };
        let Some(path) = normalize(&raw_name) else {
            tracing::warn!(archive = %archive.display(), name = raw_name, "unsafe name left out");
            continue;
        };
        let is_dir = kind == EntryKind::Dir;
        let mut e = entry_for_tar(&path, kind, header, entry.size());
        if is_dir {
            e.size = 0;
        }
        let item = Item {
            path,
            entry: e,
            hard_link,
        };
        let go = if is_dir {
            f(&item, None)?
        } else {
            f(&item, Some(&mut entry))?
        };
        if !go {
            break;
        }
    }
    Ok(())
}

fn entry_for_tar(path: &str, kind: EntryKind, header: &tar::Header, size: u64) -> FileEntry {
    let mut e = entry(path, kind, size);
    e.modified = header
        .mtime()
        .ok()
        .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs));
    e.mode = header.mode().ok();
    e.uid = header.uid().ok().and_then(|v| u32::try_from(v).ok());
    e.gid = header.gid().ok().and_then(|v| u32::try_from(v).ok());
    e
}

// --- 7z ---------------------------------------------------------------------

/// 7-Zip keeps a Unix mode in the high half of the Windows attributes when
/// this bit is set (`FILE_ATTRIBUTE_UNIX_EXTENSION`).
const UNIX_EXTENSION: u32 = 0x8000;

fn sevenz_each(archive: &Path, headers_only: bool, f: &mut EntryFn<'_>) -> io::Result<()> {
    let to_item = |e: &sevenz_rust2::ArchiveEntry| -> Option<(Item, bool)> {
        if e.is_anti_item {
            return None;
        }
        let Some(path) = normalize(&e.name) else {
            tracing::warn!(archive = %archive.display(), name = e.name, "unsafe name left out");
            return None;
        };
        let mode = (e.has_windows_attributes && e.windows_attributes & UNIX_EXTENSION != 0)
            .then_some(e.windows_attributes >> 16);
        let kind = if e.is_directory {
            EntryKind::Dir
        } else if mode.is_some_and(|m| m & S_IFMT == S_IFLNK) {
            EntryKind::Symlink {
                target: Default::default(),
                target_is_dir: None,
            }
        } else {
            EntryKind::File
        };
        let is_link = matches!(kind, EntryKind::Symlink { .. });
        let mut fe = entry(&path, kind, if e.is_directory { 0 } else { e.size });
        fe.mode = mode;
        if e.has_last_modified_date {
            fe.modified = Some(SystemTime::from(e.last_modified_date));
        }
        Some((
            Item {
                path,
                entry: fe,
                hard_link: None,
            },
            is_link,
        ))
    };
    if headers_only {
        // The header block lists everything without decompressing data;
        // link targets are left empty (shown as links, read on extract).
        let archive_info = sevenz_rust2::Archive::open(archive).map_err(other)?;
        for e in &archive_info.files {
            if let Some((item, _)) = to_item(e)
                && !f(&item, None)?
            {
                break;
            }
        }
        return Ok(());
    }
    let mut reader = sevenz_rust2::ArchiveReader::open(archive, sevenz_rust2::Password::empty())
        .map_err(other)?;
    let mut failure: Option<io::Error> = None;
    let result = reader.for_each_entries(|e, data| {
        let Some((item, _)) = to_item(e) else {
            return Ok(true);
        };
        let go = if e.is_directory || !e.has_stream {
            f(&item, None)
        } else {
            f(&item, Some(data))
        };
        match go {
            Ok(go) => Ok(go),
            Err(err) => {
                failure = Some(err);
                Ok(false)
            }
        }
    });
    if let Some(err) = failure {
        return Err(err);
    }
    result.map_err(other)
}
