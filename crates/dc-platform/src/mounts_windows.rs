// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Drive letters (upstream `TDriveWatcher.GetDrivesList`,
//! `doublecmd/src/platform/udrivewatcher.pas`), free space, ejecting.

use std::{
    ffi::OsStr,
    fs, io,
    os::windows::{ffi::OsStrExt as _, io::AsRawHandle as _},
    path::Path,
};

use windows_sys::Win32::{
    NetworkManagement::WNet::{CONNECT_UPDATE_PROFILE, WNetCancelConnection2W, WNetGetConnectionW},
    Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    },
    System::{
        Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetThreadErrorMode},
        IO::DeviceIoControl,
        Ioctl::{FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, IOCTL_STORAGE_EJECT_MEDIA},
    },
};

use crate::mounts::Drive;

// `GetDriveTypeW`; with the constants of `System::WindowsProgramming`.
const NO_ROOT_DIR: u32 = 1;
const REMOVABLE: u32 = 2;
const REMOTE: u32 = 4;
const CDROM: u32 = 5;

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn text(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

/// Every drive letter in use. Servers are not asked anything.
pub(super) fn drives() -> Vec<Drive> {
    // No question to insert a disk where a card reader is empty.
    // SAFETY: only changes this thread's mode; the old one is not wanted.
    unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, std::ptr::null_mut()) };
    // SAFETY: no arguments.
    let letters = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|at| letters >> at & 1 != 0)
        .filter_map(|at| drive(char::from(b'A' + at)))
        .collect()
}

fn drive(letter: char) -> Option<Drive> {
    let label = format!("{letter}:");
    let root = format!("{label}\\");
    let wide_root = wide(&root);
    // SAFETY: a string that ends with a zero.
    let kind = unsafe { GetDriveTypeW(wide_root.as_ptr()) };
    if kind == NO_ROOT_DIR {
        return None;
    }
    let (source, fs_type) = if kind == REMOTE {
        (connection(&label), "network".to_owned())
    } else {
        volume(&wide_root)
    };
    Some(Drive {
        label,
        path: root.into(),
        fs_type,
        source,
        removable: matches!(kind, REMOVABLE | CDROM | REMOTE),
    })
}

/// Name and file system of a volume; empty without a disk in the drive.
fn volume(root: &[u16]) -> (String, String) {
    let (mut name, mut fs_type) = ([0u16; 261], [0u16; 261]);
    // SAFETY: a string that ends with a zero, two buffers with their lengths,
    // and nothing for what is not wanted.
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            name.as_mut_ptr(),
            name.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_type.as_mut_ptr(),
            fs_type.len() as u32,
        )
    };
    match ok {
        0 => Default::default(),
        _ => (text(&name), text(&fs_type)),
    }
}

/// `\\server\share` behind a drive letter (`Z:`).
fn connection(label: &str) -> String {
    let mut buffer = [0u16; 1024];
    let mut length = buffer.len() as u32;
    // SAFETY: a string that ends with a zero, a buffer and its length.
    let error =
        unsafe { WNetGetConnectionW(wide(label).as_ptr(), buffer.as_mut_ptr(), &mut length) };
    match error {
        0 => text(&buffer),
        _ => String::new(),
    }
}

/// Free (for us) and total bytes of the volume that holds `path`.
pub(super) fn disk_space(path: &Path) -> Option<(u64, u64)> {
    let (mut free, mut total) = (0, 0);
    // SAFETY: a string that ends with a zero, and two numbers to fill.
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

/// Ejects a disk or stick; disconnects a network drive.
pub(super) fn unmount(drive: &Drive) -> io::Result<()> {
    if drive.is_network() {
        let name = wide(&drive.label);
        // Not by force: files that are open would lose what is not written.
        // SAFETY: a string that ends with a zero.
        let error = unsafe { WNetCancelConnection2W(name.as_ptr(), CONNECT_UPDATE_PROFILE, 0) };
        return match error {
            0 => Ok(()),
            error => Err(io::Error::from_raw_os_error(error as i32)),
        };
    }
    let volume = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(format!(r"\\.\{}", drive.label))
        // A CD takes no writing.
        .or_else(|_| fs::File::open(format!(r"\\.\{}", drive.label)))?;
    let control = |code: u32| {
        let mut returned = 0;
        // SAFETY: an open handle and a code that takes and gives no data.
        let ok = unsafe {
            DeviceIoControl(
                volume.as_raw_handle(),
                code,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        match ok {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    };
    // The panel that showed it may only just have let go.
    let mut tries = 0;
    while let Err(err) = control(FSCTL_LOCK_VOLUME) {
        tries += 1;
        if tries == 10 {
            tracing::debug!("{}: {err}", drive.label);
            return Err(io::Error::other("a program is still using it"));
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    control(FSCTL_DISMOUNT_VOLUME)?;
    control(IOCTL_STORAGE_EJECT_MEDIA)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_drive() {
        let drives = drives();
        let c = drives.iter().find(|d| d.label == "C:").unwrap();
        assert_eq!(c.path, Path::new(r"C:\"));
        assert_eq!(c.fs_type, "NTFS");
        assert!(!c.removable && !c.is_network());
        let (free, total) = disk_space(&c.path).unwrap();
        assert!(free > 0 && free <= total);
        assert_eq!(disk_space(Path::new(r"C:\no\such\folder")), None);
    }
}
