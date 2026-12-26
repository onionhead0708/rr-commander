// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The name and version of the operating system.

/// "Ubuntu 26.04 LTS", "macOS 27.3.0"; the bare name of the system if it
/// does not tell. Reads a file on Linux.
pub fn version() -> String {
    imp::version().unwrap_or_else(|| std::env::consts::OS.to_owned())
}

#[cfg(target_os = "macos")]
mod imp {
    pub fn version() -> Option<String> {
        let v = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion();
        Some(format!(
            "macOS {}.{}.{}",
            v.majorVersion, v.minorVersion, v.patchVersion
        ))
    }
}

#[cfg(target_os = "linux")]
mod imp {
    pub fn version() -> Option<String> {
        // In a Flatpak `/etc/os-release` is the runtime's.
        [
            "/run/host/os-release",
            "/etc/os-release",
            "/usr/lib/os-release",
        ]
        .iter()
        .find_map(|path| super::pretty_name(&std::fs::read_to_string(path).ok()?))
    }
}

#[cfg(target_os = "windows")]
mod imp {
    pub fn version() -> Option<String> {
        let version = windows_version::OsVersion::current();
        let (major, build) = (version.major, version.build);
        Some(match (windows_version::is_server(), build) {
            (true, _) => format!("Windows Server (build {build})"),
            // It still calls itself 10.
            (false, 22000..) => format!("Windows 11 (build {build})"),
            (false, _) => format!("Windows {major} (build {build})"),
        })
    }
}

/// `PRETTY_NAME` of an `os-release` file.
#[cfg(any(target_os = "linux", test))]
fn pretty_name(text: &str) -> Option<String> {
    let value = text.lines().find_map(|l| l.strip_prefix("PRETTY_NAME="))?;
    let value = value.trim().trim_matches(['"', '\'']);
    (!value.is_empty()).then(|| value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_in_os_release() {
        let name = |text| pretty_name(text);
        assert_eq!(
            name("NAME=\"Ubuntu\"\nPRETTY_NAME=\"Ubuntu 26.04 LTS\"\n").as_deref(),
            Some("Ubuntu 26.04 LTS")
        );
        assert_eq!(name("PRETTY_NAME=Alpine\n").as_deref(), Some("Alpine"));
        assert_eq!(name("PRETTY_NAME=\"\"\n"), None);
        assert_eq!(name("NAME=x\n"), None);
        assert!(!version().is_empty());
    }
}
