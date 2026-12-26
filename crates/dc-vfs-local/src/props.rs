// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Carrying file properties over to a copy (upstream `mbFileCopyAttr`,
//! `doublecmd/components/doublecmd/dcosutils.pas`, and `mbFileCopyXattr`,
//! `doublecmd/components/doublecmd/dclinux.pas`, `dcdarwin.pas`).

use std::{fs, io, path::Path};

use dc_core::{
    entry::FileEntry,
    options::{CopyAttributes, Property},
};

/// Sets the properties chosen in `attributes` from `source` (described by
/// `entry`, its `lstat` data) on `target`, in upstream's order: times,
/// owner, mode, extended attributes. Links get only owner and times, as
/// upstream. Returns the properties that failed, with their errors; the
/// others are set even when one fails.
pub fn copy_properties(
    source: &Path,
    entry: &FileEntry,
    target: &Path,
    attributes: CopyAttributes,
) -> Vec<(Property, io::Error)> {
    let is_link = entry.is_symlink();
    let mut failed = Vec::new();
    let mut run = |property: Property, f: &dyn Fn() -> io::Result<()>| {
        if attributes.get(property)
            && let Err(err) = f()
        {
            failed.push((property, err));
        }
    };
    // Writing them changes the time, and a read-only file takes none.
    if cfg!(windows) && !is_link {
        run(Property::Xattrs, &|| copy_xattrs(source, target));
    }
    run(Property::Times, &|| set_times(entry, target, is_link));
    run(Property::Ownership, &|| set_owner(entry, target, is_link));
    if !is_link {
        run(Property::Mode, &|| set_mode(entry, target));
        if !cfg!(windows) {
            run(Property::Xattrs, &|| copy_xattrs(source, target));
        }
    }
    failed
}

fn set_times(entry: &FileEntry, target: &Path, is_link: bool) -> io::Result<()> {
    let Some(modified) = entry.modified else {
        return Ok(());
    };
    let times = fs::FileTimes::new()
        .set_modified(modified)
        .set_accessed(entry.accessed.unwrap_or(modified));
    #[cfg(windows)]
    {
        let _ = is_link;
        crate::windows::set_times(target, times, entry.created)
    }
    #[cfg(not(windows))]
    if is_link {
        fs::set_times_nofollow(target, times)
    } else {
        fs::set_times(target, times)
    }
}

#[cfg(unix)]
fn set_owner(entry: &FileEntry, target: &Path, is_link: bool) -> io::Result<()> {
    if entry.uid.is_none() && entry.gid.is_none() {
        return Ok(());
    }
    if is_link {
        std::os::unix::fs::lchown(target, entry.uid, entry.gid)
    } else {
        std::os::unix::fs::chown(target, entry.uid, entry.gid)
    }
}

#[cfg(not(unix))]
fn set_owner(_: &FileEntry, _: &Path, _: bool) -> io::Result<()> {
    // Windows owners come with the security descriptor (upstream
    // `CopyNtfsPermissions`); not done yet.
    Ok(())
}

#[cfg(unix)]
fn set_mode(entry: &FileEntry, target: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    match entry.mode {
        Some(mode) => fs::set_permissions(target, fs::Permissions::from_mode(mode & 0o7777)),
        None => Ok(()),
    }
}

#[cfg(windows)]
fn set_mode(entry: &FileEntry, target: &Path) -> io::Result<()> {
    match entry.attributes {
        Some(attributes) => crate::windows::set_attributes(target, attributes),
        None => Ok(()),
    }
}

/// Makes `target`'s extended attributes equal to `source`'s: the target's
/// own are removed first (an overwritten file keeps them), then the
/// source's are copied. Neither path's link is followed.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
pub fn copy_xattrs(source: &Path, target: &Path) -> io::Result<()> {
    let skip = skipped_on(target);
    if let Ok(names) = xattr::list(target) {
        for name in names.filter(|n| !skip(n)) {
            // Best effort, as upstream: what cannot be removed stays.
            let _ = xattr::remove(target, &name);
        }
    }
    for name in xattr::list(source)?.filter(|n| !skip(n)) {
        if let Some(value) = xattr::get(source, &name)? {
            xattr::set(target, &name, &value)?;
        }
    }
    Ok(())
}

/// The further data streams of a file, which are the same thing on Windows.
#[cfg(windows)]
pub fn copy_xattrs(source: &Path, target: &Path) -> io::Result<()> {
    crate::windows::copy_streams(source, target)
}

/// Attributes not to touch on the target's file system: the ntfs3 driver
/// keeps Unix owner and mode in reserved `$LX*` attributes (`dclinux.pas`).
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
fn skipped_on(target: &Path) -> fn(&std::ffi::OsStr) -> bool {
    fn none(_: &std::ffi::OsStr) -> bool {
        false
    }
    fn lx(name: &std::ffi::OsStr) -> bool {
        matches!(
            name.to_str(),
            Some("$LXUID" | "$LXGID" | "$LXMOD" | "$LXDEV")
        )
    }
    if is_ntfs3(target) { lx } else { none }
}

#[cfg(target_os = "linux")]
fn is_ntfs3(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    const NTFS3_SUPER_MAGIC: i64 = 0x7366_746e;
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut buf = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: `c_path` is a valid NUL-terminated string and `buf` points to
    // writable memory for one `statfs`, which the call fills on success.
    let rc = unsafe { libc::statfs(c_path.as_ptr(), buf.as_mut_ptr()) };
    if rc != 0 {
        return false;
    }
    // SAFETY: `statfs` returned 0, so `buf` was initialised.
    let stat = unsafe { buf.assume_init() };
    #[allow(clippy::unnecessary_cast)]
    let fs_type = stat.f_type as i64;
    fs_type == NTFS3_SUPER_MAGIC
}

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
fn is_ntfs3(_: &Path) -> bool {
    false
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::stat_entry;

    /// Whether the temp file system takes `user.*` attributes (tmpfs does
    /// since Linux 6.6; some CI file systems do not).
    fn xattrs_supported(dir: &Path) -> bool {
        let probe = dir.join("probe");
        fs::write(&probe, b"").unwrap();
        let ok = xattr::set(&probe, "user.dc.probe", b"1").is_ok();
        fs::remove_file(probe).unwrap();
        ok
    }

    #[test]
    fn xattrs_are_copied_and_old_ones_removed() {
        let tmp = tempfile::tempdir().unwrap();
        if !xattrs_supported(tmp.path()) {
            eprintln!("skipped: no user xattrs on {}", tmp.path().display());
            return;
        }
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        fs::write(&src, b"x").unwrap();
        fs::write(&dst, b"y").unwrap();
        xattr::set(&src, "user.dc.kept", b"value").unwrap();
        xattr::set(&dst, "user.dc.stale", b"old").unwrap();
        let failed = copy_properties(
            &src,
            &stat_entry(&src).unwrap(),
            &dst,
            CopyAttributes::default(),
        );
        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(
            xattr::get(&dst, "user.dc.kept").unwrap().as_deref(),
            Some(&b"value"[..])
        );
        assert_eq!(xattr::get(&dst, "user.dc.stale").unwrap(), None);
    }

    #[test]
    fn xattrs_are_left_alone_when_off() {
        let tmp = tempfile::tempdir().unwrap();
        if !xattrs_supported(tmp.path()) {
            return;
        }
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        fs::write(&src, b"x").unwrap();
        fs::write(&dst, b"y").unwrap();
        xattr::set(&src, "user.dc.a", b"1").unwrap();
        let attributes = CopyAttributes {
            xattrs: false,
            ..CopyAttributes::default()
        };
        copy_properties(&src, &stat_entry(&src).unwrap(), &dst, attributes);
        assert_eq!(xattr::get(&dst, "user.dc.a").unwrap(), None);
    }

    #[test]
    fn own_ownership_can_always_be_set() {
        // chown to the ids we already have needs no privilege.
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        fs::write(&src, b"x").unwrap();
        fs::write(&dst, b"y").unwrap();
        let attributes = CopyAttributes {
            ownership: true,
            ..CopyAttributes::default()
        };
        let failed = copy_properties(&src, &stat_entry(&src).unwrap(), &dst, attributes);
        assert!(failed.is_empty(), "{failed:?}");
    }

    #[test]
    fn giving_a_file_away_fails_as_ownership_only() {
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return; // root may give files away
        }
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        fs::write(&src, b"x").unwrap();
        fs::write(&dst, b"y").unwrap();
        let mut entry = stat_entry(&src).unwrap();
        entry.uid = Some(0);
        let attributes = CopyAttributes {
            ownership: true,
            ..CopyAttributes::default()
        };
        let failed = copy_properties(&src, &entry, &dst, attributes);
        let failed: Vec<_> = failed.iter().map(|(p, _)| *p).collect();
        assert_eq!(failed, vec![Property::Ownership]);
    }
}
/// The bytes free for us on the disk that holds `dir`.
#[cfg(unix)]
pub(crate) fn free_space(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt as _;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is a terminated string and `stat` is writable memory of
    // the right type, read only on success.
    let stat = unsafe {
        if libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) != 0 {
            return None;
        }
        stat.assume_init()
    };
    // Some network file systems know no sizes and say 0 of 0.
    if stat.f_blocks == 0 {
        return None;
    }
    #[allow(clippy::useless_conversion)] // the field types differ by platform
    Some(u64::from(stat.f_bavail).saturating_mul(u64::from(stat.f_frsize)))
}

/// The bytes free for us on the disk that holds `dir`.
#[cfg(windows)]
pub(crate) fn free_space(dir: &Path) -> Option<u64> {
    crate::windows::disk_space(dir).map(|(free, _)| free)
}

#[cfg(windows)]
pub(crate) use crate::windows::reserve_space;

/// Reserves room for the first `size` bytes of the new `file`, whose length
/// stays as it is (upstream `FileAllocate`, which also sets the length).
/// Only a full disk is an error: not every file system can do this, and FAT
/// only slowly.
#[cfg(target_os = "linux")]
pub(crate) fn reserve_space(file: &std::fs::File, size: u64) -> io::Result<()> {
    use std::os::fd::AsRawFd as _;
    let fd = file.as_raw_fd();
    let Ok(size) = libc::off64_t::try_from(size) else {
        return Ok(());
    };
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: `fd` is open, and `stat` is writable memory of the right type,
    // read only on success.
    let fat = unsafe {
        libc::fstatfs(fd, stat.as_mut_ptr()) == 0
            && stat.assume_init().f_type == libc::MSDOS_SUPER_MAGIC
    };
    if fat {
        return Ok(());
    }
    loop {
        // SAFETY: a plain system call on an open file.
        if unsafe { libc::fallocate64(fd, libc::FALLOC_FL_KEEP_SIZE, 0, size) } == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        match err.kind() {
            io::ErrorKind::Interrupted => {}
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => return Err(err),
            _ => return Ok(()),
        }
    }
}

/// Upstream reserves nothing on macOS either.
#[cfg(not(any(target_os = "linux", windows)))]
pub(crate) fn reserve_space(_: &std::fs::File, _: u64) -> std::io::Result<()> {
    Ok(())
}

/// Has the next reads of `file` come from the disk, where the system can be
/// told so; what is not written yet stays cached.
pub(crate) fn forget_cached(file: &std::fs::File) {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd as _;
        // SAFETY: a plain system call on an open file.
        unsafe {
            libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd as _;
        // SAFETY: a plain system call on an open file.
        unsafe {
            libc::fcntl(file.as_raw_fd(), libc::F_NOCACHE, 1);
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = file;
}
