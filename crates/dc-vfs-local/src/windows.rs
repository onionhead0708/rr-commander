// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What the standard library does not offer on Windows: which file a path
//! leads to, attributes, free space, further data streams (upstream
//! `dcwindows.pas`, `dcosutils.pas`).

use std::{
    fs, io,
    os::windows::{
        ffi::OsStrExt as _,
        fs::{FileTimesExt as _, MetadataExt as _, OpenOptionsExt as _},
        io::AsRawHandle as _,
    },
    path::{Component, Path, PathBuf, Prefix},
};

use windows_sys::Win32::{
    Foundation::{ERROR_HANDLE_EOF, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ALLOCATION_INFO, FILE_ATTRIBUTE_ARCHIVE,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO,
        FILE_WRITE_ATTRIBUTES, FileAllocationInfo, FileIdInfo, FindClose, FindFirstStreamW,
        FindNextStreamW, FindStreamInfoStandard, GetDiskFreeSpaceExW, GetDriveTypeW,
        GetFileInformationByHandle, GetFileInformationByHandleEx, SetFileAttributesW,
        SetFileInformationByHandle, WIN32_FIND_STREAM_DATA,
    },
};

/// The attributes that can be set; the others describe the file.
pub(crate) const SETTABLE: u32 = FILE_ATTRIBUTE_READONLY
    | FILE_ATTRIBUTE_HIDDEN
    | FILE_ATTRIBUTE_SYSTEM
    | FILE_ATTRIBUTE_ARCHIVE
    | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;

/// `path` for a system call, ended by a zero; a long one in the form that has
/// no limit of 260 characters, as the standard library does it.
pub(crate) fn wide(path: &Path) -> Vec<u16> {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let long = absolute.as_os_str().encode_wide().count() >= 240;
    let mut out: Vec<u16> = Vec::new();
    let text = match absolute.components().next() {
        Some(Component::Prefix(prefix)) if long => match prefix.kind() {
            Prefix::Disk(_) => {
                out.extend(r"\\?\".encode_utf16());
                absolute.as_os_str().encode_wide().collect()
            }
            Prefix::UNC(..) => {
                out.extend(r"\\?\UNC\".encode_utf16());
                absolute.as_os_str().encode_wide().skip(2).collect()
            }
            _ => absolute.as_os_str().encode_wide().collect::<Vec<_>>(),
        },
        _ => absolute.as_os_str().encode_wide().collect(),
    };
    out.extend(text);
    out.push(0);
    out
}

/// Opens a file, folder or link itself, only to ask about it or to change its
/// attributes. Works on files another program has locked.
fn open(path: &Path, access: u32) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .access_mode(access)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// The volume and the number on it of the file, folder or link `path`: equal
/// for two names of one file. `None` if the file system has no such numbers.
fn identity(path: &Path) -> Option<(u64, u128)> {
    let file = open(path, 0).ok()?;
    let handle = file.as_raw_handle();
    let mut info = FILE_ID_INFO::default();
    // SAFETY: an open handle, and a structure of the size and type that the
    // call fills for `FileIdInfo`.
    let known = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    } != 0;
    let (volume, number) = if known {
        let number = u128::from_le_bytes(info.FileId.Identifier);
        (info.VolumeSerialNumber, number)
    } else {
        // FAT and network drives.
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: an open handle and a structure of the type it fills.
        if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
            return None;
        }
        let number = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
        (info.dwVolumeSerialNumber.into(), number.into())
    };
    (number != 0).then_some((volume, number))
}

/// Whether both names lead to one file, folder or link: `A.txt` and `a.txt`,
/// or two hard links.
pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    if let (Some(a), Some(b)) = (identity(a), identity(b)) {
        return a == b;
    }
    // Rather one question too many than a file written over itself.
    match (dunce::canonicalize(a), dunce::canonicalize(b)) {
        (Ok(a), Ok(b)) => a.as_os_str().eq_ignore_ascii_case(b.as_os_str()),
        _ => false,
    }
}

/// Whether both folders are on one volume, so that a rename moves files.
pub(crate) fn same_volume(a: &Path, b: &Path) -> bool {
    // Through links: the folder counts, not the link to it.
    let volume = |path: &Path| {
        let path = fs::canonicalize(path).ok()?;
        let (volume, _) = identity(&path)?;
        let prefix = match path.components().next()? {
            Component::Prefix(prefix) => prefix.as_os_str().to_ascii_lowercase(),
            _ => return None,
        };
        Some((prefix, volume))
    };
    volume(a).is_some_and(|a| volume(b) == Some(a))
}

/// Sets the [`SETTABLE`] ones of `attributes` and clears the others of them.
pub(crate) fn set_attributes(path: &Path, attributes: u32) -> io::Result<()> {
    let attributes = match attributes & SETTABLE {
        0 => FILE_ATTRIBUTE_NORMAL,
        some => some,
    };
    // SAFETY: a string that ends with a zero.
    match unsafe { SetFileAttributesW(wide(path).as_ptr(), attributes) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Deletes the file, link or empty folder `path`, read-only or not. A link to
/// a folder counts as a folder here.
pub(crate) fn remove(path: &Path) -> io::Result<()> {
    let attributes = fs::symlink_metadata(path)?.file_attributes();
    let read_only = attributes & FILE_ATTRIBUTE_READONLY != 0;
    if read_only {
        set_attributes(path, attributes & !FILE_ATTRIBUTE_READONLY)?;
    }
    let result = if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    };
    if result.is_err() && read_only {
        // It stays as it was.
        let _ = set_attributes(path, attributes);
    }
    result
}

/// Sets the times of a file, folder or the link itself.
pub(crate) fn set_times(
    path: &Path,
    mut times: fs::FileTimes,
    created: Option<std::time::SystemTime>,
) -> io::Result<()> {
    if let Some(created) = created {
        times = times.set_created(created);
    }
    open(path, FILE_WRITE_ATTRIBUTES)?.set_times(times)
}

/// Whether `path` is on another computer, by its name or that of its drive.
pub(crate) fn is_network(path: &Path) -> bool {
    const REMOTE: u32 = 4;
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    match absolute.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                let root = [letter.into(), u16::from(b':'), u16::from(b'\\'), 0];
                // SAFETY: a string that ends with a zero.
                unsafe { GetDriveTypeW(root.as_ptr()) == REMOTE }
            }
            _ => false,
        },
        _ => false,
    }
}

/// Free (for us) and total bytes of the volume `path` is on.
pub(crate) fn disk_space(path: &Path) -> Option<(u64, u64)> {
    let (mut free, mut total) = (0, 0);
    // SAFETY: a string that ends with a zero, two numbers to fill, and none
    // for the third.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide(path).as_ptr(),
            &mut free,
            &mut total,
            std::ptr::null_mut(),
        )
    };
    (ok != 0 && total != 0).then_some((free, total))
}

/// Reserves room for `size` bytes; the length of the file stays.
pub(crate) fn reserve_space(file: &fs::File, size: u64) -> io::Result<()> {
    let info = FILE_ALLOCATION_INFO {
        AllocationSize: i64::try_from(size).unwrap_or(i64::MAX),
    };
    // SAFETY: an open handle and a structure of the size and type that
    // belongs to `FileAllocationInfo`.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileAllocationInfo,
            (&raw const info).cast(),
            size_of::<FILE_ALLOCATION_INFO>() as u32,
        )
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        // Only a full disk counts: some file systems cannot do it.
        if err.kind() == io::ErrorKind::StorageFull {
            return Err(err);
        }
    }
    Ok(())
}

/// The names of the further data streams of `path`, as `:name:$DATA`.
fn streams(path: &Path) -> io::Result<Vec<String>> {
    let mut data = WIN32_FIND_STREAM_DATA::default();
    // SAFETY: a string that ends with a zero, and the structure that
    // `FindStreamInfoStandard` fills.
    let find = unsafe {
        FindFirstStreamW(
            wide(path).as_ptr(),
            FindStreamInfoStandard,
            (&raw mut data).cast(),
            0,
        )
    };
    if find == INVALID_HANDLE_VALUE {
        let err = io::Error::last_os_error();
        // A folder without any, or a file system without streams.
        return match err.raw_os_error() {
            Some(code) if code == ERROR_HANDLE_EOF as i32 => Ok(Vec::new()),
            _ if matches!(
                err.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
            ) =>
            {
                Ok(Vec::new())
            }
            _ => Err(err),
        };
    }
    let mut names = Vec::new();
    loop {
        let name = &data.cStreamName;
        let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        let name = String::from_utf16_lossy(&name[..end]);
        if name != "::$DATA" && name.ends_with(":$DATA") {
            names.push(name);
        }
        // SAFETY: the handle of the search, and the same structure.
        if unsafe { FindNextStreamW(find, (&raw mut data).cast()) } == 0 {
            break;
        }
    }
    // SAFETY: closed once.
    unsafe { FindClose(find) };
    Ok(names)
}

fn stream_path(path: &Path, stream: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(stream);
    name.into()
}

/// Gives `target` the further data streams of `source` (where a download came
/// from, for one) and no others.
pub(crate) fn copy_streams(source: &Path, target: &Path) -> io::Result<()> {
    let wanted = streams(source)?;
    for stream in streams(target).unwrap_or_default() {
        if !wanted.contains(&stream) {
            let _ = fs::remove_file(stream_path(target, &stream));
        }
    }
    for stream in &wanted {
        let mut from = fs::File::open(stream_path(source, stream))?;
        let mut to = fs::File::create(stream_path(target, stream))?;
        io::copy(&mut from, &mut to)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_file_with_several_names() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("Name.txt"), tmp.path().join("other"));
        fs::write(&a, "x").unwrap();
        fs::write(&b, "x").unwrap();
        assert!(same_file(&a, &tmp.path().join("name.TXT")));
        assert!(!same_file(&a, &b));
        assert!(!same_file(&a, &tmp.path().join("none")));
        fs::hard_link(&a, tmp.path().join("hard")).unwrap();
        assert!(same_file(&a, &tmp.path().join("hard")));
        assert!(same_volume(tmp.path(), &std::env::temp_dir()));
        assert!(!same_volume(tmp.path(), &tmp.path().join("none")));
    }

    #[test]
    fn attributes_and_deleting() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("f");
        fs::write(&file, "x").unwrap();
        set_attributes(&file, FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN).unwrap();
        let entry = crate::stat_entry(&file).unwrap();
        assert_eq!(entry.attributes.unwrap() & SETTABLE, 3);
        assert!(entry.is_hidden() && crate::is_read_only_or_hidden(&entry));
        remove(&file).unwrap();
        assert!(!file.exists());
        let dir = tmp.path().join("d");
        fs::create_dir(&dir).unwrap();
        set_attributes(&dir, FILE_ATTRIBUTE_READONLY).unwrap();
        remove(&dir).unwrap();
        assert!(!dir.exists());
    }

    fn tmp_dir() -> &'static Path {
        Path::new(r"C:\Windows")
    }

    #[test]
    fn space() {
        let (free, total) = disk_space(&std::env::temp_dir()).unwrap();
        assert!(free > 0 && free <= total);
        assert_eq!(disk_space(Path::new(r"C:\no\such\folder")), None);
        assert!(is_network(Path::new(r"\\server\share\x")) && !is_network(tmp_dir()));
        let tmp = tempfile::tempfile().unwrap();
        reserve_space(&tmp, 1 << 20).unwrap();
        assert_eq!(tmp.metadata().unwrap().len(), 0);
        assert!(reserve_space(&tmp, total + (1 << 30)).is_err());
    }

    #[test]
    fn further_streams() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        fs::write(&a, "main").unwrap();
        fs::write(&b, "other").unwrap();
        fs::write(stream_path(&a, ":Zone.Identifier"), "[ZoneTransfer]").unwrap();
        fs::write(stream_path(&b, ":old"), "gone").unwrap();
        copy_streams(&a, &b).unwrap();
        assert_eq!(streams(&b).unwrap(), [":Zone.Identifier:$DATA"]);
        let text = fs::read_to_string(stream_path(&b, ":Zone.Identifier")).unwrap();
        assert_eq!(text, "[ZoneTransfer]");
        assert_eq!(fs::read_to_string(&b).unwrap(), "other");
        assert_eq!(streams(tmp.path()).unwrap(), [""; 0]);
    }

    #[test]
    fn long_paths_and_shares() {
        let text = |path: &str| String::from_utf16(&wide(Path::new(path))).unwrap();
        assert_eq!(text(r"C:\a"), "C:\\a\0");
        let long = "x".repeat(250);
        assert_eq!(text(&format!(r"C:\{long}")), format!("\\\\?\\C:\\{long}\0"));
        assert_eq!(
            text(&format!(r"\\srv\share\{long}")),
            format!("\\\\?\\UNC\\srv\\share\\{long}\0")
        );
    }
}
