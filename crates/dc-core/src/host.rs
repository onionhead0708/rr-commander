// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Programs of the system, also from inside a Flatpak (ADR-000127).
//!
//! In the sandbox the user's home, `/media`, `/mnt` … are the real ones, but
//! `/usr` and `/etc` are the runtime's; the system's are under `/run/host`.
//! Programs run outside, through `flatpak-spawn --host`. Everywhere else the
//! functions here change nothing.

use std::{
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

const HOST: &str = "/run/host";

/// Whether we run inside a Flatpak.
pub fn in_flatpak() -> bool {
    static INSIDE: OnceLock<bool> = OnceLock::new();
    *INSIDE.get_or_init(|| cfg!(target_os = "linux") && Path::new("/.flatpak-info").exists())
}

/// Whether the program goes on when we stop waiting for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifetime {
    /// It runs by itself (an editor, a terminal).
    Detached,
    /// It ends when we kill it, or end ourselves (an archiver).
    Ours,
}

/// `command`, to be run on the system. Call this before setting input,
/// output or a process group: only program, arguments, folder and variables
/// are taken over. A program the system does not have is left as it is, so
/// starting it fails with "not found" as usual.
pub fn command(command: Command, lifetime: Lifetime) -> Command {
    if in_flatpak() {
        let found = which(command.get_program());
        return wrap(command, found, lifetime);
    }
    #[cfg(windows)]
    let command = {
        use std::os::windows::process::CommandExt as _;
        // Else a program for the console opens one, which flashes up.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut command = command;
        command.creation_flags(CREATE_NO_WINDOW);
        command
    };
    command
}

/// `line` run by the system's shell. Goes through [`command`] like every
/// other.
pub fn shell(line: &str) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        let mut shell = Command::new("cmd");
        // With /S it takes off the outer quotes and nothing else; `arg` would
        // change the inner ones.
        shell.raw_arg(format!("/S /C \"{line}\""));
        shell
    }
    #[cfg(not(windows))]
    {
        let mut shell = Command::new("/bin/sh");
        shell.arg("-c").arg(line);
        shell
    }
}

/// The program `name`: a path that is an executable file, or the first
/// executable of that name on the `PATH` (in a Flatpak, on the system's).
pub fn which(name: &OsStr) -> Option<PathBuf> {
    if in_flatpak() {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        return which_in(name, &host_path(home.as_deref()), Path::new(HOST));
    }
    if name.to_string_lossy().contains('/') || Path::new(name).components().count() > 1 {
        let path = with_ending(Path::new(name).to_owned())?;
        return Some(std::path::absolute(&path).unwrap_or(path));
    }
    let dirs = std::env::var_os("PATH")?;
    std::env::split_paths(&dirs).find_map(|dir| with_ending(dir.join(name)))
}

/// `path` if it is a program. On Windows also with an ending of `PATHEXT`,
/// and never without one: `code` beside `code.cmd` is a script for Unix.
fn with_ending(path: PathBuf) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let endings = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        let endings = endings.split(';').filter(|e| e.len() > 1);
        let has_one = path.extension().is_some_and(|own| {
            let own = own.to_string_lossy();
            endings.clone().any(|e| e[1..].eq_ignore_ascii_case(&own))
        });
        if has_one && is_executable(&path) {
            return Some(path);
        }
        endings
            .map(|ending| {
                let mut name = path.clone().into_os_string();
                name.push(ending);
                PathBuf::from(name)
            })
            .find(|path| is_executable(path))
    }
    #[cfg(not(windows))]
    is_executable(&path).then_some(path)
}

/// Whether `path` is a regular file the user may execute.
pub fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

/// The usual `PATH` of a desktop session; the sandbox does not know the
/// user's own.
fn host_path(home: Option<&Path>) -> Vec<PathBuf> {
    let own = home
        .into_iter()
        .flat_map(|home| [home.join(".local/bin"), home.join("bin")]);
    let system = [
        "/usr/local/sbin",
        "/usr/local/bin",
        "/usr/sbin",
        "/usr/bin",
        "/usr/games",
        "/snap/bin",
        "/var/lib/flatpak/exports/bin",
    ];
    own.chain(system.into_iter().map(PathBuf::from)).collect()
}

/// Where the sandbox sees the system's `path`.
fn seen_as(path: &Path, host: &Path) -> PathBuf {
    let Ok(rest) = path.strip_prefix("/") else {
        return path.to_owned();
    };
    match rest.iter().next().and_then(OsStr::to_str) {
        Some("usr" | "etc") => host.join(rest),
        // Links into /usr on every system Flatpak runs on today.
        Some("bin" | "sbin" | "lib" | "lib32" | "lib64") => host.join("usr").join(rest),
        _ => path.to_owned(),
    }
}

/// The system's own name for a path of the sandbox (`/run/host/etc/fstab`
/// is `/etc/fstab`).
fn on_host(path: &Path) -> PathBuf {
    match path.strip_prefix(HOST) {
        Ok(rest) if rest.starts_with("usr") || rest.starts_with("etc") => Path::new("/").join(rest),
        _ => path.to_owned(),
    }
}

fn which_in(name: &OsStr, dirs: &[PathBuf], host: &Path) -> Option<PathBuf> {
    let runs = |path: &Path| {
        let seen = seen_as(path, host);
        // A link such as /etc/alternatives/… points nowhere in here.
        is_executable(&seen) || (fs::metadata(&seen).is_err() && seen.is_symlink())
    };
    if name.to_string_lossy().contains('/') {
        let path = on_host(Path::new(name));
        return runs(&path).then_some(path);
    }
    dirs.iter().map(|dir| dir.join(name)).find(|p| runs(p))
}

fn wrap(command: Command, found: Option<PathBuf>, lifetime: Lifetime) -> Command {
    let Some(program) = found else {
        return command;
    };
    let mut outer = Command::new("flatpak-spawn");
    outer.arg("--host");
    if lifetime == Lifetime::Ours {
        outer.arg("--watch-bus");
    }
    if let Some(dir) = command.get_current_dir() {
        let mut option = OsString::from("--directory=");
        option.push(on_host(dir));
        outer.arg(option);
    }
    for (name, value) in command.get_envs() {
        let mut option = OsString::from(if value.is_some() {
            "--env="
        } else {
            "--unset-env="
        });
        option.push(name);
        if let Some(value) = value {
            option.push("=");
            option.push(value);
        }
        outer.arg(option);
    }
    outer.arg(program);
    outer.args(command.get_args().map(|arg| on_host(Path::new(arg))));
    outer
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    fn program(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn the_systems_programs_are_found_under_run_host() {
        let dir = tempfile::tempdir().unwrap();
        let (host, home) = (dir.path().join("host"), dir.path().join("home"));
        program(&host.join("usr/bin/7z"));
        program(&host.join("usr/bin/tool"));
        program(&home.join(".local/bin/tool"));
        fs::write(host.join("usr/bin/notes"), b"").unwrap();
        symlink("/etc/alternatives/none", host.join("usr/bin/x-terminal")).unwrap();

        let dirs = host_path(Some(&home));
        let find = |name: &str| which_in(OsStr::new(name), &dirs, &host);
        assert_eq!(find("7z").unwrap(), Path::new("/usr/bin/7z"));
        assert_eq!(find("tool").unwrap(), home.join(".local/bin/tool"));
        assert_eq!(
            find("x-terminal").unwrap(),
            Path::new("/usr/bin/x-terminal")
        );
        assert_eq!(find("notes"), None);
        assert_eq!(find("surely-not-a-program-dblcmdr"), None);
        assert_eq!(find("/usr/bin/7z").unwrap(), Path::new("/usr/bin/7z"));
        assert_eq!(find("/bin/7z").unwrap(), Path::new("/bin/7z"));
        assert_eq!(find("/usr/bin/none"), None);
    }

    #[test]
    fn a_command_goes_out_with_folder_variables_and_real_paths() {
        let mut inner = Command::new("7z");
        inner
            .args(["l", "-x", "/run/host/etc/fstab", "/run/hosts/a b"])
            .current_dir("/run/host/usr/share")
            .env("LANG", "C")
            .env_remove("A");
        let outer = wrap(inner, Some("/usr/bin/7z".into()), Lifetime::Ours);
        assert_eq!(outer.get_program(), "flatpak-spawn");
        let args: Vec<_> = outer.get_args().map(|a| a.to_str().unwrap()).collect();
        assert_eq!(
            args,
            [
                "--host",
                "--watch-bus",
                "--directory=/usr/share",
                "--unset-env=A",
                "--env=LANG=C",
                "/usr/bin/7z",
                "l",
                "-x",
                "/etc/fstab",
                "/run/hosts/a b"
            ]
        );
        assert_eq!(outer.get_current_dir(), None);
    }

    #[test]
    fn an_unknown_program_stays_so_that_starting_it_fails() {
        let outer = wrap(Command::new("none"), None, Lifetime::Detached);
        assert_eq!(outer.get_program(), "none");
        let outer = wrap(
            Command::new("gio"),
            Some("/usr/bin/gio".into()),
            Lifetime::Detached,
        );
        assert_eq!(
            outer.get_args().collect::<Vec<_>>(),
            ["--host", "/usr/bin/gio"]
        );
    }
}
