// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Starting programs: open a file with its default application, run an
//! executable, a shell command or a terminal (upstream `ShellExecute`,
//! `ExecCmdFork`, `doublecmd/src/platform/uosutils.pas`, and
//! `udefaultterminal.pas` for the terminal).
//!
//! Programs are started detached: we don't wait for them, and they keep
//! running when dblcmdr exits.

use std::{
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use dc_core::host::{self, Lifetime};

/// Starts `command` detached, with no stdin and output discarded.
pub fn spawn(command: Command) -> io::Result<()> {
    let mut command = host::command(command, Lifetime::Detached);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // Own session: no signals from our terminal, survives our exit.
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    // Reap it in the background so it doesn't stay a zombie.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Starts `program` and waits for its end: whether it was successful. It goes
/// on if we end.
pub fn run_and_wait(program: &Path, args: &[String], dir: &Path) -> io::Result<bool> {
    let mut command = Command::new(program);
    command.args(args).current_dir(dir);
    let mut command = host::command(command, Lifetime::Detached);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    Ok(command.status()?.success())
}

/// Whether `path` is a regular file the user may execute.
pub fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        let is_program = |ext: &std::ffi::OsStr| {
            ["exe", "com", "bat", "cmd"]
                .iter()
                .any(|own| ext.eq_ignore_ascii_case(own))
        };
        path.extension().is_some_and(is_program) && path.is_file()
    }
}

/// Opens `path` with the desktop's default application. Programs are not run:
/// Windows would, so there they are an error, and scripts are edited.
pub fn open(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let mut command = if which("gio").is_some() {
            let mut c = Command::new("gio");
            c.arg("open");
            c
        } else {
            Command::new("xdg-open")
        };
        command.arg(path);
        spawn(command)
    }
    #[cfg(target_os = "macos")]
    {
        let mut command = Command::new("open");
        command.arg(path);
        spawn(command)
    }
    #[cfg(target_os = "windows")]
    {
        use crate::shell_windows as shell;
        let verb = match (shell::runs(path), shell::has_editor(path)) {
            (false, _) => None,
            (true, true) => Some("edit"),
            (true, false) => {
                return Err(io::Error::other("a program, which Enter in a folder runs"));
            }
        };
        shell::execute(verb, path.as_os_str(), "", path.parent())
    }
}

/// What Enter on a file does (upstream `ShellExecute` on Unix): an
/// executable runs in its own directory, anything else is opened with its
/// application.
pub fn execute(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "windows")]
    return crate::shell_windows::execute(None, path.as_os_str(), "", path.parent());
    #[cfg(not(target_os = "windows"))]
    if is_executable(path) {
        let mut command = Command::new(path);
        if let Some(dir) = path.parent() {
            command.current_dir(dir);
        }
        spawn(command)
    } else {
        open(path)
    }
}

/// Runs a command line through the shell in `dir` (the command line under
/// the panels). On Windows a program for the console gets one.
pub fn run_shell(command_line: &str, dir: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        let args = dc_core::params::split_args(command_line).unwrap_or_default();
        // As `cmd` looks for it: in the folder first.
        let program = args.first().and_then(|name| {
            host::which(dir.join(name).as_os_str()).or_else(|| host::which(name.as_ref()))
        });
        if program.is_some_and(|program| crate::shell_windows::is_console_program(&program)) {
            return console("/C", command_line, dir);
        }
    }
    let mut command = host::shell(command_line);
    command.current_dir(dir);
    spawn(command)
}

/// `cmd` in a console window of its own, with nothing redirected. Windows 11
/// shows it in its terminal, if that is set as the default one.
#[cfg(windows)]
fn console(option: &str, command_line: &str, dir: &Path) -> io::Result<()> {
    use std::os::windows::process::CommandExt as _;
    let mut command = Command::new("cmd");
    if !command_line.is_empty() {
        command.raw_arg(format!("/S {option} \"{command_line}\""));
    }
    in_new_console(command, dir)
}

#[cfg(windows)]
fn in_new_console(mut command: Command, dir: &Path) -> io::Result<()> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NEW_CONSOLE: u32 = 0x10;
    command.current_dir(dir).creation_flags(CREATE_NEW_CONSOLE);
    command.spawn().map(drop)
}

/// The terminal program: `$TERMINAL` first, then the usual terminals of
/// the desktops.
#[cfg(target_os = "linux")]
fn find_terminal() -> io::Result<PathBuf> {
    let from_env = std::env::var_os("TERMINAL").filter(|t| !t.is_empty());
    let candidates = [
        "xdg-terminal-exec",
        "x-terminal-emulator",
        "ptyxis",
        "kgx",
        "gnome-terminal",
        "konsole",
        "xfce4-terminal",
        "foot",
        "alacritty",
        "kitty",
        "xterm",
    ];
    from_env
        .map(PathBuf::from)
        .or_else(|| candidates.iter().find_map(|name| which(name)))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no terminal found; set $TERMINAL"))
}

/// Opens a terminal in `dir` (`cm_RunTerm`).
pub fn terminal(dir: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let mut command = Command::new(find_terminal()?);
        command.current_dir(dir);
        spawn(command)
    }
    #[cfg(target_os = "macos")]
    {
        let mut command = Command::new("open");
        command.args(["-a", "Terminal"]).arg(dir);
        spawn(command)
    }
    #[cfg(target_os = "windows")]
    {
        console("", "", dir)
    }
}

/// How a terminal takes the command to run: the option before it (`-e`,
/// `--`), or none.
#[cfg(target_os = "linux")]
fn exec_option(terminal: &Path) -> Option<&'static str> {
    let name = terminal.file_name().and_then(|n| n.to_str()).unwrap_or("");
    match name {
        "xdg-terminal-exec" | "kitty" | "foot" => None,
        "gnome-terminal" | "kgx" | "ptyxis" | "mate-terminal" => Some("--"),
        _ => Some("-e"),
    }
}

/// A terminal command chosen by the user (upstream `gRunTermCmd`,
/// `gRunInTermCloseCmd`, `gRunInTermStayOpenCmd` with their `…Params`).
/// An empty `command` means the terminal found on the system.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalCommand {
    /// The program; environment variables (`$HOME`, `%HOME%`) are expanded.
    pub command: String,
    /// Its parameters; `{command}` stands for the command line to run, which
    /// otherwise goes at the end.
    pub parameters: String,
}

/// The terminal commands of the settings (`dc_config::Terminal`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Terminals {
    /// Opening a terminal (`cm_RunTerm`).
    pub just_run: TerminalCommand,
    /// Running a command in a terminal that closes afterwards.
    pub run_and_close: TerminalCommand,
    /// Running a command in a terminal that stays open.
    pub run_and_stay_open: TerminalCommand,
}

/// Upstream `FormatTerminal` (Unix branch,
/// `doublecmd/src/platform/uOSUtils.pas`): the program and arguments that
/// run `command_line` in the `configured` terminal. The first `{command}`
/// (any case) of the parameters is replaced by the command line, else it
/// is appended; the result is split with shell quoting (upstream
/// `SplitCommandArgs`). `None` when a quote is not closed.
pub fn format_terminal(
    command_line: &str,
    configured: &TerminalCommand,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<(String, Vec<String>)> {
    const MARKER: &str = "{command}";
    let program = dc_core::params::replace_env_vars(&configured.command, env);
    let template = &configured.parameters;
    // ASCII lower case keeps the byte positions.
    let parameters = match template.to_ascii_lowercase().find(MARKER) {
        Some(at) => format!(
            "{}{command_line}{}",
            &template[..at],
            &template[at + MARKER.len()..]
        ),
        None if template.is_empty() => command_line.to_owned(),
        None if command_line.is_empty() => template.clone(),
        None => format!("{template} {command_line}"),
    };
    let args = dc_core::params::split_args(&parameters)?;
    Some((program, args))
}

/// Runs `command_line` (shell syntax) in a terminal in `dir`; with
/// `keep_open` the terminal stays open at the end. A configured terminal
/// command of `terminals` is used through [`format_terminal`]; without one,
/// a terminal of the system gets upstream's default `RunInTerminal*Params`
/// (`doublecmd/src/platform/uOSUtils.pas:81`).
pub fn run_in_terminal(
    command_line: &str,
    dir: &Path,
    keep_open: bool,
    terminals: &Terminals,
) -> io::Result<()> {
    let configured = if keep_open {
        &terminals.run_and_stay_open
    } else {
        &terminals.run_and_close
    };
    if !configured.command.trim().is_empty() {
        let env = |name: &str| std::env::var(name).ok();
        let (program, args) = format_terminal(command_line, configured, &env).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "terminal parameters: a quote is not closed",
            )
        })?;
        tracing::debug!(%program, ?args, "run in the configured terminal");
        let mut command = Command::new(program);
        command.args(args).current_dir(dir);
        #[cfg(windows)]
        return in_new_console(command, dir);
        #[cfg(not(windows))]
        return spawn(command);
    }
    #[cfg(target_os = "linux")]
    {
        let terminal = find_terminal()?;
        let script = if keep_open {
            format!("{command_line}; echo -n Press ENTER to exit... ; read a")
        } else {
            command_line.to_owned()
        };
        let mut command = Command::new(&terminal);
        if let Some(option) = exec_option(&terminal) {
            command.arg(option);
        }
        command.args(["sh", "-c", &script]).current_dir(dir);
        spawn(command)
    }
    #[cfg(target_os = "macos")]
    {
        // Terminal.app takes a script file; the command runs in the
        // user's shell there.
        let _ = keep_open;
        let mut command = Command::new("osascript");
        command.args([
            "-e",
            &format!(
                "tell application \"Terminal\" to do script \"cd {} && {}\"",
                dir.display().to_string().replace('"', "\\\""),
                command_line.replace('"', "\\\"")
            ),
        ]);
        spawn(command)
    }
    #[cfg(target_os = "windows")]
    {
        console(if keep_open { "/K" } else { "/C" }, command_line, dir)
    }
}

/// Starts `program` with `args` in `dir` (upstream `ExecuteCommand`).
pub fn run(program: &str, args: &[String], dir: &Path) -> io::Result<()> {
    #[cfg(windows)]
    return run_with(program, &dc_core::params::join_args(args), dir);
    #[cfg(not(windows))]
    {
        let mut command = Command::new(program);
        command.args(args).current_dir(dir);
        spawn(command)
    }
}

/// The same with the arguments in one text. Windows leaves it to each program
/// to take them apart, and some have rules of their own.
pub fn run_with(program: &str, parameters: &str, dir: &Path) -> io::Result<()> {
    #[cfg(windows)]
    return crate::shell_windows::execute(None, program.as_ref(), parameters, Some(dir));
    #[cfg(not(windows))]
    {
        let args = dc_core::params::split_args(parameters)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid quoting"))?;
        run(program, &args, dir)
    }
}

/// Finds an installed program: the first of `programs` in `$PATH`, else
/// (macOS) `app` inside `/Applications` or `~/Applications`, or (Windows)
/// where its installer says it is.
pub fn find_program(programs: &[&str], app: Option<&str>) -> Option<PathBuf> {
    if let Some(found) = programs.iter().find_map(|p| which(p)) {
        return Some(found);
    }
    #[cfg(target_os = "macos")]
    if let Some(app) = app {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let roots = [
            Some(PathBuf::from("/Applications")),
            home.map(|h| h.join("Applications")),
        ];
        if let Some(found) = roots
            .into_iter()
            .flatten()
            .map(|root| root.join(app))
            .find(|path| is_executable(path))
        {
            return Some(found);
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
    #[cfg(target_os = "windows")]
    if let Some(found) = (programs.iter()).find_map(|p| crate::shell_windows::app_path(p)) {
        return Some(found);
    }
    None
}

/// Finds `program` in `$PATH`.
pub fn which(program: &str) -> Option<PathBuf> {
    host::which(program.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executables_and_path_lookup() {
        assert!(which(if cfg!(windows) { "cmd" } else { "sh" }).is_some());
        assert!(which("surely-not-a-program-dblcmdr").is_none());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, b"").unwrap();
        assert!(!is_executable(&file));
        assert!(!is_executable(dir.path()));
    }

    fn configured(command: &str, parameters: &str) -> TerminalCommand {
        TerminalCommand {
            command: command.into(),
            parameters: parameters.into(),
        }
    }

    #[test]
    fn configured_terminal_command_lines() {
        // Windows has other rules (`dc_core::params`).
        if cfg!(windows) {
            return;
        }
        let env = |name: &str| (name == "HOME").then(|| "/home/u".to_owned());
        let format = |c: &TerminalCommand, line: &str| format_terminal(line, c, &env).unwrap();
        let strings = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();

        // Upstream's xterm defaults.
        let close = configured("xterm", "-e sh -c '{command}'");
        assert_eq!(
            format(&close, "meld a\\ b c"),
            ("xterm".into(), strings(&["-e", "sh", "-c", "meld a\\ b c"]))
        );
        let stay = configured(
            "xterm",
            "-e sh -c '{command}; echo -n Press ENTER to exit... ; read a'",
        );
        assert_eq!(
            format(&stay, "ls -l").1,
            strings(&[
                "-e",
                "sh",
                "-c",
                "ls -l; echo -n Press ENTER to exit... ; read a"
            ])
        );
        // The marker in any case, once; without it the line is appended.
        assert_eq!(
            format(&configured("kitty", "--hold {COMMAND} {command}"), "top").1,
            strings(&["--hold", "top", "{command}"])
        );
        assert_eq!(
            format(&configured("%HOME%/bin/term", "-x"), "vim f"),
            ("/home/u/bin/term".into(), strings(&["-x", "vim", "f"]))
        );
        assert_eq!(
            format(&configured("foot", ""), "htop").1,
            strings(&["htop"])
        );
        assert_eq!(format(&configured("foot", "-H"), "").1, strings(&["-H"]));
        // A file name with a quote breaks single quotes, as upstream.
        assert!(format_terminal("vi it\\'s", &close, &env).is_none());
    }

    #[test]
    fn shell_runs_in_the_directory() {
        let dir = tempfile::tempdir().unwrap();
        let line = match cfg!(windows) {
            true => "type nul > \"made here\"",
            false => "touch \"made here\"",
        };
        run_shell(line, dir.path()).unwrap();
        let made = dir.path().join("made here");
        for _ in 0..100 {
            if made.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("command did not run in {}", dir.path().display());
    }
}
