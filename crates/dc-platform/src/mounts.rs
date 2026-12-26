// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Mounted file systems for the drive bar (upstream `GetAllDrives`,
//! `doublecmd/src/platform/unix/uMyUnix.pas` / `udrive.pas`): the root,
//! removable and network mounts. System mounts
//! (`/proc`, `/sys`, snaps, `/boot`, …) are left out, as upstream does.

use std::path::{Path, PathBuf};

use dc_core::host::{self, Lifetime};

/// One entry of the drive bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    /// Short label (last path component, `/`, or the volume's name).
    pub label: String,
    /// Where it is mounted.
    pub path: PathBuf,
    /// File system type (`ext4`, `nfs`, …; empty when not known).
    pub fs_type: String,
    /// Device or remote source; on Windows the name of the disk or the share.
    pub source: String,
    /// Removable or network media (mounted under `/media`, `/run/media`,
    /// `/mnt`, or a network file system).
    pub removable: bool,
}

impl Drive {
    /// On another computer: asking it anything can take long.
    pub fn is_network(&self) -> bool {
        NETWORK_TYPES.contains(&self.fs_type.as_str())
    }

    /// The label for the list of drives: with the disk's name on Windows,
    /// where the label is only the letter.
    pub fn full_label(&self) -> String {
        if cfg!(windows) && !self.source.is_empty() {
            format!("{} {}", self.label, self.source)
        } else {
            self.label.clone()
        }
    }
}

const NETWORK_TYPES: &[&str] = &[
    "nfs",
    "nfs4",
    "cifs",
    "smb3",
    "smbfs",
    "fuse.sshfs",
    "9p",
    "afs",
    // macOS.
    "afpfs",
    "webdav",
    // Windows does not tell which.
    "network",
];

/// Undoes mountinfo's octal escapes (`\040` for a space).
fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && let Ok(value) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 4]).unwrap_or(""), 8)
        {
            out.push(value);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Drives from the text of `/proc/self/mountinfo`.
pub fn parse_mountinfo(text: &str) -> Vec<Drive> {
    let mut drives = Vec::new();
    for line in text.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let fields: Vec<&str> = left.split(' ').collect();
        let mut right = right.split(' ');
        let (Some(mount_point), Some(fs_type), Some(source)) =
            (fields.get(4), right.next(), right.next())
        else {
            continue;
        };
        let path = PathBuf::from(unescape(mount_point));
        let network = NETWORK_TYPES.contains(&fs_type);
        let removable_place = ["/media/", "/run/media/", "/mnt/"].iter().any(|prefix| {
            path.starts_with(prefix) && path != Path::new(prefix.trim_end_matches('/'))
        });
        // The same places a second time, as a Flatpak sees them.
        if path.starts_with("/run/host") {
            continue;
        }
        let wanted = path == Path::new("/") || removable_place || network;
        if !wanted || drives.iter().any(|d: &Drive| d.path == path) {
            continue;
        }
        drives.push(Drive {
            label: if path == Path::new("/") {
                "/".to_owned()
            } else {
                path.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string())
            },
            fs_type: fs_type.to_owned(),
            source: unescape(source),
            removable: removable_place || network,
            path,
        });
    }
    drives
}

/// Upstream `UDisksDeviceToDrive` (`doublecmd/src/platform/udrivewatcher.pas:589`):
/// a volume without a label is mounted under its UUID; show its device
/// name (`sdb1`) instead.
pub fn relabel_uuid_mounts(drives: &mut [Drive], uuids: &[String]) {
    for drive in drives {
        if uuids.contains(&drive.label)
            && let Some(device) = drive.source.strip_prefix("/dev/")
        {
            drive.label = device.rsplit('/').next().unwrap_or(device).to_owned();
        }
    }
}

/// The current drives: from `/proc/self/mountinfo` on Linux, the start
/// volume and `/Volumes` on macOS, the drive letters on Windows.
pub fn drives() -> Vec<Drive> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        let mut drives = parse_mountinfo(&text);
        if drives.is_empty() {
            drives = vec![root()];
        }
        let uuids: Vec<String> = std::fs::read_dir("/dev/disk/by-uuid")
            .map(|dir| {
                dir.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        relabel_uuid_mounts(&mut drives, &uuids);
        drives
    }
    #[cfg(target_os = "macos")]
    {
        let mut drives = volumes(Path::new("/Volumes"));
        for (path, fs_type, source) in mounted() {
            if let Some(drive) = drives.iter_mut().find(|drive| drive.path == path) {
                drive.fs_type = fs_type;
                drive.source = source;
            }
        }
        drives
    }
    #[cfg(target_os = "windows")]
    crate::mounts_windows::drives()
}

/// The root when nothing is known about it.
#[cfg_attr(windows, allow(dead_code))]
fn root() -> Drive {
    Drive {
        label: "/".to_owned(),
        path: PathBuf::from("/"),
        fs_type: String::new(),
        source: String::new(),
        removable: false,
    }
}

/// Mount point, type and device of every mounted file system, as the system
/// remembers them: no server is asked.
#[cfg(target_os = "macos")]
fn mounted() -> Vec<(PathBuf, String, String)> {
    use std::{ffi::CStr, os::unix::ffi::OsStrExt as _};
    // SAFETY: without a buffer the call only counts.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    // Some room for one mounted in between.
    let room = usize::try_from(count).unwrap_or(0) + 4;
    let mut list: Vec<libc::statfs> = Vec::with_capacity(room);
    let bytes = (room * std::mem::size_of::<libc::statfs>()) as libc::c_int;
    // SAFETY: the buffer has room for `bytes` bytes; the call returns how
    // many entries it filled, at most `room`.
    unsafe {
        let filled = libc::getfsstat(list.as_mut_ptr(), bytes, libc::MNT_NOWAIT);
        list.set_len(usize::try_from(filled).unwrap_or(0).min(room));
    }
    list.iter()
        .map(|entry| {
            // SAFETY: the kernel ends these arrays with a NUL.
            let [on, kind, from] = unsafe {
                [
                    CStr::from_ptr(entry.f_mntonname.as_ptr()),
                    CStr::from_ptr(entry.f_fstypename.as_ptr()),
                    CStr::from_ptr(entry.f_mntfromname.as_ptr()),
                ]
            };
            (
                PathBuf::from(std::ffi::OsStr::from_bytes(on.to_bytes())),
                kind.to_string_lossy().into_owned(),
                from.to_string_lossy().into_owned(),
            )
        })
        .collect()
}

/// The volumes of macOS: the start volume, whose name is that of the link
/// to `/` in `/Volumes`, then the folders there.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn volumes(dir: &Path) -> Vec<Drive> {
    let mut start = root();
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let label = entry.file_name().to_string_lossy().into_owned();
        // Not following links, and not asking a server that is gone.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            if std::fs::read_link(entry.path()).is_ok_and(|to| to == Path::new("/")) {
                start.label = label;
            }
        } else if kind.is_dir() && !label.starts_with('.') {
            found.push(Drive {
                label,
                path: entry.path(),
                fs_type: String::new(),
                source: String::new(),
                removable: true,
            });
        }
    }
    found.sort_by_key(|drive| drive.label.to_lowercase());
    found.insert(0, start);
    found
}

/// Unmounts a removable or network drive, and ejects it where the system does
/// that too (upstream `UnmountDrive`, `EjectDrive`,
/// `doublecmd/src/platform/uosutils.pas`). Waits for what is still written:
/// not for the UI thread. The error is what the system's program says.
pub fn unmount(drive: &Drive) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    if cfg!(windows) {
        return crate::mounts_windows::unmount(drive).map_err(|err| err.to_string());
    }
    let path = drive.path.as_os_str();
    let source = std::ffi::OsStr::new(&drive.source);
    let attempts: Vec<(&str, Vec<&std::ffi::OsStr>)> = if cfg!(target_os = "macos") {
        vec![("diskutil", vec!["eject".as_ref(), path])]
    } else {
        let mut attempts = vec![("gio", vec!["mount".as_ref(), "-u".as_ref(), path])];
        if drive.source.starts_with("/dev/") {
            let words = [
                "unmount".as_ref(),
                "--no-user-interaction".as_ref(),
                "-b".as_ref(),
                source,
            ];
            attempts.push(("udisksctl", words.to_vec()));
        }
        // What the user mounted by themselves (sshfs, `user` in fstab).
        if drive.fs_type.starts_with("fuse") {
            attempts.push(("fusermount3", vec!["-u".as_ref(), path]));
        }
        attempts.push(("umount", vec![path]));
        attempts
    };
    let mut error = None;
    for (program, args) in attempts {
        let mut command = std::process::Command::new(program);
        command.args(args);
        let output = host::command(command, Lifetime::Ours)
            .stdin(std::process::Stdio::null())
            .output();
        match output {
            Ok(output) if output.status.success() => return Ok(()),
            Ok(output) => {
                let text = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                tracing::debug!("{program}: {text}");
                if !text.is_empty() {
                    error.get_or_insert(text);
                }
            }
            Err(err) => tracing::debug!("{program}: {err}"),
        }
    }
    Err(error.unwrap_or_else(|| "it could not be unmounted".to_owned()))
}

/// Free (for unprivileged users) and total bytes of the file system that
/// holds `path` (upstream `GetDiskFreeSpace`). It can block for a long
/// time on a dead network mount: never call it on the UI thread.
#[cfg(unix)]
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt as _;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `c_path` is a valid NUL-terminated string and `stat` points
    // to writable memory of the right type; it is read only on success.
    let stat = unsafe {
        if libc::statvfs(c_path.as_ptr(), stat.as_mut_ptr()) != 0 {
            return None;
        }
        stat.assume_init()
    };
    #[allow(clippy::useless_conversion)] // the field types differ by platform
    let unit = u64::from(stat.f_frsize);
    #[allow(clippy::useless_conversion)]
    let (free, total) = (u64::from(stat.f_bavail), u64::from(stat.f_blocks));
    Some((free.saturating_mul(unit), total.saturating_mul(unit)))
}

/// Free (for us) and total bytes of the volume that holds `path`. Not for the
/// UI thread either.
#[cfg(windows)]
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    crate::mounts_windows::disk_space(path)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn disk_space_of_the_temp_dir() {
        let (free, total) = super::disk_space(&std::env::temp_dir()).unwrap();
        assert!(total > 0 && free <= total);
        assert_eq!(
            super::disk_space(std::path::Path::new("/no/such/dir")),
            None
        );
    }

    use super::*;

    const MOUNTINFO: &str = "\
22 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw
23 22 0:21 / /proc rw,nosuid shared:12 - proc proc rw
24 22 0:22 / /sys rw shared:2 - sysfs sysfs rw
30 22 259:1 / /boot/efi rw shared:3 - vfat /dev/nvme0n1p1 rw
31 22 7:0 / /snap/core/1 ro shared:4 - squashfs /dev/loop0 ro
40 22 8:17 / /media/me/USB\\040STICK rw,nosuid shared:5 - vfat /dev/sdb1 rw
41 22 0:50 / /mnt/nas rw shared:6 - nfs4 nas:/export rw
42 22 0:51 / /home/me/remote rw shared:7 - fuse.sshfs me@host: rw
43 22 0:52 / /mnt rw shared:8 - tmpfs tmpfs rw
";

    #[test]
    fn root_removable_and_network() {
        let drives = parse_mountinfo(MOUNTINFO);
        let labels: Vec<&str> = drives.iter().map(|d| d.label.as_str()).collect();
        assert_eq!(labels, ["/", "USB STICK", "nas", "remote"]);
        assert_eq!(drives[1].path, Path::new("/media/me/USB STICK"));
        assert!(drives[1].removable && drives[2].removable && !drives[0].removable);
        assert_eq!(drives[2].source, "nas:/export");
        assert!(drives[2].is_network() && drives[3].is_network() && !drives[1].is_network());
    }

    #[test]
    fn uuid_mounts_show_the_device() {
        let text = "40 22 8:17 / /media/me/D294-5282 rw - vfat /dev/sdb1 rw\n\
                    41 22 8:18 / /media/me/STICK rw - vfat /dev/sdc1 rw\n";
        let mut drives = parse_mountinfo(text);
        relabel_uuid_mounts(&mut drives, &["D294-5282".to_owned()]);
        let labels: Vec<&str> = drives.iter().map(|d| d.label.as_str()).collect();
        assert_eq!(labels, ["sdb1", "STICK"]);
    }

    #[cfg(unix)]
    #[test]
    fn volumes_of_macos() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["usb stick", "Backup", ".timemachine"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        std::os::unix::fs::symlink("/", dir.path().join("Macintosh HD")).unwrap();
        let found = volumes(dir.path());
        let labels: Vec<&str> = found.iter().map(|d| d.label.as_str()).collect();
        assert_eq!(labels, ["Macintosh HD", "Backup", "usb stick"]);
        assert_eq!(found[0].path, Path::new("/"));
        assert!(!found[0].removable && found[1].removable);
        // Without the link there is still a start volume.
        assert_eq!(volumes(Path::new("/no/such")), [root()]);
    }

    #[test]
    fn escapes() {
        assert_eq!(unescape("a\\040b\\011c"), "a b\tc");
        assert_eq!(unescape("plain\\"), "plain\\");
    }
}
