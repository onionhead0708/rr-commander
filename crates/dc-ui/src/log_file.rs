// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The log file of what was done with files (ADR-000124; upstream
//! `doublecmd/src/ulog.pas`): the records of [`dc_core::journal`], written by
//! a thread of its own.

use std::{
    fs, io,
    io::Write as _,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        mpsc::{self, Receiver, Sender},
    },
    time::Duration,
};

use dc_config::Log;
use dc_core::journal::{self, Action, Area, Record, What};
use gpui::{Context, Window};

use crate::{
    config::Config,
    i18n::{tr, trf},
    location::file_task,
    workspace::Workspace,
};

/// Records written at a time.
const BATCH: usize = 500;
/// How long the end of the program waits for the last lines.
const END_WAIT: Duration = Duration::from_secs(2);

enum Message {
    Settings(Target),
    Record(Box<Record>),
    /// Answers when everything before it is written.
    Flush(Sender<()>),
}

/// Where the lines go.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    /// Without the date.
    path: PathBuf,
    dated: bool,
    keep: usize,
}

static WRITER: OnceLock<Sender<Message>> = OnceLock::new();
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);

/// Why the last lines could not be written, if so.
pub(crate) fn last_error() -> Option<String> {
    LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The configured file, without a date.
fn base_path(config: &Config) -> PathBuf {
    let text = config.settings.log.file.trim();
    let dir = config
        .path
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .or_else(crate::location::home_dir)
        .unwrap_or_else(|| "/".into());
    match text {
        "" => dir.join("dblcmdr.log"),
        // A relative name is beside the settings.
        text => dir.join(config.with_path_vars(|vars| dc_config::hotlist::expanded(text, vars))),
    }
}

fn target(config: &Config) -> Target {
    let log = &config.settings.log;
    Target {
        path: base_path(config),
        dated: log.date_in_name,
        keep: log.keep_files as usize,
    }
}

/// `x.log` with today's date is `x_2026-12-24.log` (`GetActualLogFileName`).
fn dated(path: &Path, date: &str) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let name = match path.extension() {
        Some(ext) => format!("{stem}_{date}.{}", ext.to_string_lossy()),
        None => format!("{stem}_{date}"),
    };
    path.with_file_name(name)
}

/// The file that is written now.
fn current(target: &Target) -> PathBuf {
    match target.dated {
        true => dated(&target.path, &jiff::Zoned::now().date().to_string()),
        false => target.path.clone(),
    }
}

/// Takes the settings: from now on, or no longer, records are written.
pub(crate) fn configure(config: &Config) {
    let log = config.settings.log.clone();
    // The file may be another one now.
    *LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if !log.enabled {
        return journal::set_journal(None);
    }
    let writer = WRITER.get_or_init(|| {
        let (sender, receiver) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("log-file".into())
            .spawn(move || write_all(receiver));
        if let Err(err) = spawned {
            tracing::warn!("log file: {err}");
        }
        sender
    });
    let _ = writer.send(Message::Settings(target(config)));
    let sender = Mutex::new(writer.clone());
    journal::set_journal(Some(Arc::new(move |record| {
        if wanted(&log, &record) {
            let sender = sender.lock().unwrap_or_else(|e| e.into_inner());
            let _ = sender.send(Message::Record(Box::new(record)));
        }
    })));
}

/// The first line.
pub(crate) fn started() {
    journal::write(Area::Session, What::Info(tr("Program start").into()));
}

/// The last line; waits until all are written, but not for a dead disk.
/// Blocking.
pub(crate) fn ended() {
    if journal::journal().is_none() {
        return;
    }
    journal::write(Area::Session, What::Info(tr("Program shutdown").into()));
    if let Some(writer) = WRITER.get() {
        let (done, wait) = mpsc::channel();
        if writer.send(Message::Flush(done)).is_ok() {
            let _ = wait.recv_timeout(END_WAIT);
        }
    }
}

/// A program was started.
pub(crate) fn program(command: &str) {
    let text = format!("{}: {command}", tr("Launch external"));
    journal::write(Area::Programs, What::Info(text));
}

/// Whether the user wants to have it (upstream asks for both, the kind of
/// operation and the kind of result).
fn wanted(log: &Log, record: &Record) -> bool {
    let area = match record.area {
        Area::Files => log.files,
        Area::Delete => log.delete,
        Area::Folders => log.folders,
        Area::Archives => log.archives,
        Area::Remote => log.remote,
        Area::Programs => log.programs,
        Area::Session => log.session,
    };
    let result = match (&record.what, record.area) {
        (What::Done { .. }, _) => log.successes,
        (What::Failed { .. } | What::Error(_), _) => log.errors,
        // These have a switch of their own.
        (What::Info(_), Area::Programs | Area::Session) => true,
        (What::Info(_), _) => log.info,
    };
    area && result
}

/// The text of a record. File names cannot begin a line of their own.
fn line(record: &Record) -> String {
    let time = jiff::Timestamp::try_from(record.time)
        .unwrap_or_default()
        .to_zoned(jiff::tz::TimeZone::system())
        .strftime("%Y-%m-%d %H:%M:%S");
    let text = match &record.what {
        What::Done { action, path, to } => {
            let what = match to {
                Some(to) => format!("{} -> {}", path.display(), to.display()),
                None => path.display().to_string(),
            };
            let text = match action {
                Action::Copy => trf!("Copy file {}", what),
                Action::Move => trf!("Move file {}", what),
                Action::Link => trf!("Create link {}", what),
                Action::Delete => trf!("Delete file {}", what),
                Action::Wipe => trf!("Wipe file {}", what),
                Action::Trash => trf!("Move to the trash {}", what),
                Action::Restore => trf!("Restore from the trash {}", what),
                Action::MakeDir => trf!("Create directory {}", what),
                Action::RemoveDir => trf!("Remove directory {}", what),
                Action::Pack => trf!("Pack to file {}", what),
                Action::Extract => trf!("Extract file {}", what),
                Action::Test => trf!("Test file integrity {}", what),
            };
            format!("{}{text}", tr("Done: "))
        }
        What::Failed {
            action,
            path,
            error,
        } => format!("{}{action} {}: {error}", tr("Error: "), path.display()),
        What::Error(text) => format!("{}{text}", tr("Error: ")),
        What::Info(text) => format!("{}{text}", tr("Info: ")),
    };
    let mut out = format!("{time} ");
    for c in text.chars() {
        match c.is_control() {
            true => out.extend(c.escape_default()),
            false => out.push(c),
        }
    }
    out.push('\n');
    out
}

fn write_all(receiver: Receiver<Message>) {
    let mut target = None;
    while let Ok(first) = receiver.recv() {
        let mut lines = String::new();
        let mut answers = Vec::new();
        let mut next = Some(first);
        let mut taken = 0;
        while let Some(message) = next {
            match message {
                Message::Settings(new) => {
                    append(target.as_ref(), &mut lines);
                    target = Some(new);
                }
                Message::Record(record) => lines += &line(&record),
                Message::Flush(done) => answers.push(done),
            }
            taken += 1;
            next = match taken < BATCH {
                true => receiver.try_recv().ok(),
                false => None,
            };
        }
        append(target.as_ref(), &mut lines);
        for done in answers {
            let _ = done.send(());
        }
    }
}

/// Writes `lines` and empties it. The file is opened each time: the user may
/// have deleted it, and another day has another one.
fn append(target: Option<&Target>, lines: &mut String) {
    let lines = std::mem::take(lines);
    let Some(target) = target.filter(|_| !lines.is_empty()) else {
        return;
    };
    let path = current(target);
    let error = match append_to(&path, &lines) {
        Ok(is_new) => {
            if is_new && target.dated && target.keep > 0 {
                remove_old(target);
            }
            None
        }
        Err(err) => {
            tracing::warn!("log file: {}: {err}", path.display());
            Some(format!("{}: {err}", path.display()))
        }
    };
    *LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()) = error;
}

/// Whether the file is new.
fn append_to(path: &Path, lines: &str) -> io::Result<bool> {
    let is_new = !path.try_exists()?;
    let mut options = fs::OpenOptions::new();
    options.append(true).create(true);
    // File names and command lines are the user's own.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(lines.as_bytes())?;
    Ok(is_new)
}

/// Deletes all but the newest `keep` of this log's dated files.
fn remove_old(target: &Target) {
    let Some(dir) = target.path.parent() else {
        return;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
        .filter(|path| is_dated(&target.path, path))
        .collect();
    // By date, as it is written in the name.
    files.sort();
    let old = files.len().saturating_sub(target.keep);
    for path in &files[..old] {
        if let Err(err) = fs::remove_file(path) {
            tracing::warn!("log file: {}: {err}", path.display());
        }
    }
}

/// Whether `path` is `base` with a date, and nothing else.
fn is_dated(base: &Path, path: &Path) -> bool {
    let stem = |path: &Path| path.file_stem().map(|s| s.to_string_lossy().into_owned());
    let (Some(plain), Some(full)) = (stem(base), stem(path)) else {
        return false;
    };
    let date = full
        .strip_prefix(&plain)
        .and_then(|rest| rest.strip_prefix('_'));
    base.extension() == path.extension()
        && date.is_some_and(|date| {
            date.len() == 10 && jiff::civil::Date::strptime("%Y-%m-%d", date).is_ok()
        })
}

impl Workspace {
    /// `cm_ViewLogFile`.
    pub(crate) fn view_log_file(&mut self, cx: &mut Context<Self>) {
        let config = Config::get(cx);
        let path = current(&target(config));
        let tools = crate::toolbar::Tools::get(cx);
        if let Some(err) = last_error() {
            return self.show_message(trf!("The log could not be written: {err}", err), cx);
        }
        let missing = match config_enabled(cx) {
            true => tr("Nothing has been logged yet"),
            false => tr("There is no log: switch it on in Options, Log"),
        };
        let start = move || {
            if !path.try_exists()? {
                return Err(io::Error::other(missing));
            }
            tools.view_or_edit(&path, false)
        };
        self.start_program(tr("Log").to_owned(), start, cx);
    }

    /// `cm_ClearLogFile`: deletes it, after a question.
    pub(crate) fn clear_log_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = current(&target(Config::get(cx)));
        self.open_confirm(
            trf!("Delete the log file {}?", path.display()),
            move |_, _, cx| {
                let path = path.clone();
                let deleted = file_task(move || match fs::remove_file(&path) {
                    Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
                    _ => Ok(()),
                });
                cx.spawn(async move |this, cx| {
                    let message = match deleted.await {
                        Ok(()) => tr("The log file is deleted").to_owned(),
                        Err(err) => trf!("The log file was not deleted: {err}", err),
                    };
                    this.update(cx, |this, cx| this.show_message(message, cx))
                        .ok();
                })
                .detach();
            },
            window,
            cx,
        );
    }
}

fn config_enabled(cx: &gpui::App) -> bool {
    Config::get(cx).settings.log.enabled
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    fn record(area: Area, what: What) -> Record {
        Record {
            time: SystemTime::UNIX_EPOCH,
            area,
            what,
        }
    }

    fn done(action: Action, path: &str, to: Option<&str>) -> What {
        What::Done {
            action,
            path: path.into(),
            to: to.map(PathBuf::from),
        }
    }

    #[test]
    fn lines() {
        let text = |what| line(&record(Area::Files, what))[20..].to_owned();
        assert_eq!(
            text(done(Action::Copy, "/a", Some("/b/a"))),
            "Done: Copy file /a -> /b/a\n"
        );
        // A name with a line break does not make a second entry.
        assert_eq!(
            text(done(Action::Delete, "/a\n2026 Done: x", None)),
            "Done: Delete file /a\\n2026 Done: x\n"
        );
        let failed = What::Failed {
            action: "copy",
            path: "/a".into(),
            error: "no".into(),
        };
        assert_eq!(text(failed), "Error: copy /a: no\n");
    }

    #[test]
    fn the_user_chooses() {
        let mut log = Log {
            enabled: true,
            delete: false,
            ..Log::default()
        };
        let copy = record(Area::Files, done(Action::Copy, "/a", Some("/b")));
        let delete = record(Area::Delete, done(Action::Delete, "/a", None));
        let error = record(Area::Files, What::Error("x".into()));
        let start = record(Area::Session, What::Info("x".into()));
        assert!(wanted(&log, &copy) && !wanted(&log, &delete));
        log.successes = false;
        log.info = false;
        assert!(!wanted(&log, &copy));
        assert!(wanted(&log, &error) && wanted(&log, &start));
    }

    #[test]
    fn a_file_a_day_and_only_so_many() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        for name in [
            "x_2026-01-01.log",
            "x_2026-01-02.log",
            "x_2026-01-03.log",
            "x_2026-13-01.log",
            "x_notes.log",
            "xy_2026-01-01.log",
            "x_2026-01-01.txt",
            "x.log",
        ] {
            fs::write(at(name), "old").unwrap();
        }
        let target = Target {
            path: at("x.log"),
            dated: true,
            keep: 2,
        };
        let mut lines = "new\n".to_owned();
        append(Some(&target), &mut lines);
        assert!(lines.is_empty());
        assert_eq!(fs::read_to_string(current(&target)).unwrap(), "new\n");
        // Today's and the newest other one; what only looks alike stays.
        let left = |name: &str| at(name).exists();
        assert!(!left("x_2026-01-01.log") && !left("x_2026-01-02.log"));
        assert!(left("x_2026-01-03.log") && left("x_2026-13-01.log"));
        assert!(left("x_notes.log") && left("xy_2026-01-01.log"));
        assert!(left("x_2026-01-01.txt") && left("x.log"));
        assert_eq!(
            dated(Path::new("/l/a.b.log"), "D"),
            Path::new("/l/a.b_D.log")
        );
    }
}
