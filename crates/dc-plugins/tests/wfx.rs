// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! File system plugins in their helper process: loading, listing, turns,
//! callbacks, passwords, crashes.

mod common;
#[path = "../examples/mock_wfx/script.rs"]
mod script;
#[path = "common/wfx.rs"]
mod wfx_common;

use std::{
    fs, io,
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use common::named;
use dc_core::{
    Control, FileSource as _,
    entry::EntryKind,
    source::{Capabilities, SourceError},
};
use dc_plugins::{
    PluginPrompts, Secret,
    prompts::{Button, InputPrompt, MessagePrompt},
    wfx::{Executed, LogKind, PasswordError, PluginPasswords, WfxFileSource, abi::*},
};
use script::Act;
use wfx_common::*;

fn io_error(err: SourceError) -> io::Error {
    match err {
        SourceError::Io { source, .. } => source,
        other => panic!("{other}"),
    }
}

#[test]
fn info_does_not_start_the_plugin() {
    for (mock, all) in [(wide(), true), (ansi(), false)] {
        let info = mock.session.plugin().info(&Control::new()).unwrap();
        assert!(info.get && info.put && info.delete && info.make_dir && info.remove_dir);
        assert!(info.local_names && !info.links_to_local_files);
        assert_eq!(
            [
                info.rename_move,
                info.execute,
                info.set_time,
                info.disconnect
            ],
            [all; 4]
        );
        assert_eq!(info.root_name.as_deref(), Some("Mock_ files"));
        assert_eq!(mock.calls(), ["params"]);
        assert!(!mock.session.is_running());
        assert_eq!(mock.source().capabilities(), Capabilities::LIST);
    }
}

#[test]
fn other_libraries_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    for path in [common::ansi_plugin(), dir.path().join("missing.wfx")] {
        let plugin = dc_plugins::wfx::WfxPlugin::new(path, dir.path().into(), "x")
            .with_helper(common::helper());
        let err = plugin.info(&Control::new()).unwrap_err().to_string();
        assert!(err.contains("cannot be loaded"), "{err}");
    }
}

#[test]
fn starts_once_in_order() {
    for mock in [wide(), ansi()] {
        mock.list("/").unwrap();
        mock.list("/").unwrap();
        assert_eq!(
            mock.calls(),
            [
                "params",
                "init",
                "params",
                "crypt-flags 0",
                "start-1 /",
                "list /",
                "end-1 /",
                "start-1 /",
                "list /",
                "end-1 /",
            ]
        );
        assert!(mock.session.is_running());
        let caps = mock.source().capabilities();
        assert!(caps.contains(Capabilities::COPY_IN | Capabilities::COPY_OUT));
        mock.session.shutdown();
        assert!(!mock.session.is_running());
    }
}

#[test]
fn entries() {
    if !common::has_links() {
        return;
    }
    for mut mock in [wide(), ansi()] {
        fs::write(mock.there("file ä.txt"), "12345").unwrap();
        fs::create_dir(mock.there("dir")).unwrap();
        common::symlink("dir", mock.there("to-dir")).unwrap();
        common::symlink("file ä.txt", mock.there("to-file")).unwrap();
        let time = common::at(1_700_000_000) + Duration::from_nanos(123_456_700);
        common::set_time(mock.there("file ä.txt"), time);
        for pascal in [false, true] {
            for plain in [false, true] {
                (mock.script.pascal, mock.script.plain) = (pascal, plain);
                mock.write();
                let listing = mock.source().list(Path::new("/"), 100).unwrap();
                let entries: Vec<_> = listing.flat_map(|batch| batch.unwrap()).collect();
                assert_eq!(entries.len(), 4);
                assert_eq!(entries[0].kind, EntryKind::Dir);
                let file = &entries[1];
                assert_eq!(file.name, "file ä.txt");
                assert_eq!((&file.kind, file.size), (&EntryKind::File, 5));
                assert_eq!((file.modified, file.created), (Some(time), None));
                assert_eq!(file.mode.is_none(), plain);
                let is_link = |i: usize, dir| matches!(&entries[i].kind, EntryKind::Symlink { target_is_dir: Some(d), .. } if *d == dir);
                assert!(is_link(2, true) && is_link(3, false));
            }
        }
        let source = mock.source();
        let control = Control::new();
        let is_dir = |path: &str| source.is_dir(Path::new(path), &control).unwrap();
        assert!(is_dir("/") && is_dir("/dir") && is_dir("/to-dir/"));
        assert!(!is_dir("/to-file") && !is_dir("/missing"));
    }
}

#[test]
fn bad_names_are_dropped() {
    for mut mock in [wide(), ansi()] {
        fs::write(mock.there("good"), "").unwrap();
        let long = "n".repeat(255);
        for name in [".", "..", "", "/", "a/b", "../x", "good", "good", &long] {
            mock.script.names.push(name.to_owned());
        }
        mock.write();
        assert_eq!(mock.list("/").unwrap(), ["good", &long]);
    }
}

#[test]
fn empty_missing_and_broken_folders() {
    let mut mock = wide();
    fs::create_dir_all(mock.there("empty")).unwrap();
    fs::create_dir_all(mock.there("bad/sub")).unwrap();
    assert!(mock.list("/empty").unwrap().is_empty());
    let err = io_error(mock.list("/nowhere").unwrap_err());
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
    // It says why: at the start, or in the middle.
    let log = Act::Log(MSGTYPE_IMPORTANTERROR, "login failed".into());
    mock.act("list /bad", &[log.clone(), Act::Code(1)]);
    let err = mock.list("/bad").unwrap_err().to_string();
    assert!(
        err.contains(&named("login failed (libmock_wfx_wide.so)")),
        "{err}"
    );
    mock.act("list /bad", &[]);
    mock.act("list-end /bad", &[log]);
    let err = mock.list("/bad").unwrap_err().to_string();
    assert!(err.contains("login failed"), "{err}");
    // Other messages are no errors.
    mock.act("list-end /bad", &[Act::Log(MSGTYPE_DETAILS, "done".into())]);
    assert_eq!(mock.list("/bad").unwrap(), ["sub"]);
    // An error of an earlier call is not one of this.
    assert!(mock.list("/empty").unwrap().is_empty());
}

#[test]
fn many_entries() {
    let mut mock = wide();
    mock.script.many = 100_000;
    mock.write();
    let start = Instant::now();
    assert_eq!(mock.list("/").unwrap().len(), 100_000);
    // Debug build: a few seconds at most. Quadratic would be minutes.
    assert!(start.elapsed() < Duration::from_secs(30));
}

#[test]
fn logs_at_any_time() {
    let mut mock = wide();
    fs::write(mock.there("a"), "").unwrap();
    mock.act(
        "list /",
        &[
            Act::Log(MSGTYPE_CONNECT, "CONNECT /srv".into()),
            Act::Log(99, "strange".into()),
            Act::Foreign { after: true },
        ],
    );
    mock.list("/").unwrap();
    mock.act("list /", &[]);
    wait_for("the thread", || {
        mock.has_called("thread: stop true, asked 0, crypt 3")
    });
    // The conversation is still in order, and messages come before the next
    // reply.
    assert_eq!(mock.list("/").unwrap(), ["a"]);
    let logged = mock.logged.lock().unwrap().clone();
    assert_eq!(
        logged,
        [
            (LogKind::Connect, "CONNECT /srv".to_owned()),
            (LogKind::Other(99), "strange".to_owned()),
            (LogKind::Details, "from a thread".to_owned()),
        ]
    );
}

/// Keeps passwords and what was asked.
#[derive(Default)]
struct Store {
    passwords: Mutex<Vec<(String, String)>>,
    asked: Mutex<Vec<bool>>,
}

impl PluginPasswords for Store {
    fn load(&self, name: &str, may_ask: bool, _: &Control) -> Result<Secret, PasswordError> {
        self.asked.lock().unwrap().push(may_ask);
        let passwords = self.passwords.lock().unwrap();
        let found = passwords.iter().find(|(n, _)| n == name);
        found
            .map(|(_, password)| Secret::new(password))
            .ok_or(PasswordError::NotFound)
    }

    fn save(&self, name: &str, password: &Secret, _: &Control) -> Result<(), PasswordError> {
        let mut passwords = self.passwords.lock().unwrap();
        passwords.retain(|(n, _)| n != name);
        passwords.push((name.to_owned(), password.expose().to_owned()));
        Ok(())
    }

    fn delete(&self, name: &str, _: &Control) -> Result<(), PasswordError> {
        self.passwords.lock().unwrap().retain(|(n, _)| n != name);
        Ok(())
    }
}

fn crypt(mode: i32, name: &str, password: &str, max: i32) -> Act {
    Act::Crypt {
        mode,
        name: name.into(),
        password: password.into(),
        max,
    }
}

#[test]
fn passwords() {
    for mut mock in [wide(), ansi()] {
        let store = Arc::new(Store::default());
        mock.session.set_passwords(store.clone());
        mock.act(
            "list /",
            &[
                crypt(FS_CRYPT_SAVE_PASSWORD, "srv", "geheim", 100),
                crypt(FS_CRYPT_LOAD_PASSWORD_NO_UI, "srv", "", 100),
                crypt(FS_CRYPT_COPY_PASSWORD, "srv", "two", 100),
                crypt(FS_CRYPT_MOVE_PASSWORD, "srv", "three", 100),
                crypt(FS_CRYPT_LOAD_PASSWORD, "srv", "", 100),
                crypt(FS_CRYPT_LOAD_PASSWORD, "two", "", 4),
                crypt(FS_CRYPT_LOAD_PASSWORD, "three", "", 7),
                crypt(FS_CRYPT_DELETE_PASSWORD, "two", "", 100),
                crypt(77, "two", "", 100),
            ],
        );
        mock.list("/").unwrap();
        assert_eq!(
            mock.calls_of(&["crypt"]),
            [
                "crypt-flags 1",
                "crypt 0 geheim",
                "crypt 0 geheim",
                "crypt 0 two",
                "crypt 0 three",
                "crypt 2 ",
                // Does not fit.
                "crypt 3 geh",
                "crypt 0 geheim",
                "crypt 0 ",
                "crypt 6 ",
            ]
        );
        let kept = [("three".to_owned(), "geheim".to_owned())];
        assert_eq!(*store.passwords.lock().unwrap(), kept);
        assert!(!store.asked.lock().unwrap()[0], "without UI");
    }
}

/// Answers with fixed texts and keeps what was asked.
#[derive(Default)]
struct Prompts(Mutex<Vec<String>>);

impl PluginPrompts for Prompts {
    fn input(&self, prompt: InputPrompt, _: &Control) -> Option<String> {
        let line = format!("{}|{}|{}", prompt.prompt, prompt.masked, prompt.value);
        self.0.lock().unwrap().push(line);
        (prompt.value != "no").then(|| "a long answer ä".to_owned())
    }

    fn message(&self, prompt: MessagePrompt, _: &Control) -> Button {
        let line = format!("{}|{:?}", prompt.text, prompt.buttons);
        self.0.lock().unwrap().push(line);
        if prompt.buttons.contains(&Button::Yes) {
            Button::No
        } else {
            Button::Ok
        }
    }
}

#[test]
fn questions() {
    let request = |kind, text: &str, value: &str, max| Act::Request {
        kind,
        text: text.into(),
        value: value.into(),
        max,
    };
    for mut mock in [wide(), ansi()] {
        let prompts = Arc::new(Prompts::default());
        mock.act(
            "list /",
            &[
                request(RT_USER_NAME, "", "me", 100),
                request(RT_PASSWORD, "", "", 100),
                request(RT_OTHER, "Short?", "", 7),
                request(RT_URL, "", "no", 100),
                request(RT_MSG_OK, "Hello", "", 0),
                request(RT_MSG_YES_NO, "Sure?", "", 0),
                request(55, "What?", "v", 10),
            ],
        );
        // Another handle answers; the first one does not ask anybody.
        mock.list("/").unwrap();
        let nobody = mock.calls_of(&["answer"]);
        assert!(nobody[..4].iter().all(|a| a.starts_with("answer 0")));
        mock.session = mock.session.clone().with_prompts(prompts.clone());
        mock.list("/").unwrap();
        assert_eq!(
            mock.calls_of(&["answer"]),
            [
                "answer 1 a long answer ä",
                "answer 1 a long answer ä",
                "answer 1 a long",
                "answer 0 no",
                "answer 1 ",
                "answer 0 ",
                "answer 0 v",
            ]
        );
        let asked = prompts.0.lock().unwrap().clone();
        assert_eq!(
            asked[..4],
            [
                "User name:|false|me",
                "Password:|true|",
                "Short?|false|",
                "URL:|false|no",
            ]
        );
        assert_eq!(asked.len(), 6);
    }
}

#[test]
fn threads_of_the_plugin_cannot_ask() {
    let mut mock = wide();
    let prompts = Arc::new(Prompts::default());
    mock.session = mock.session.clone().with_prompts(prompts.clone());
    mock.act("list /", &[Act::Foreign { after: false }]);
    mock.list("/").unwrap();
    assert_eq!(
        mock.calls_of(&["thread"]),
        ["thread: stop false, asked 0, crypt 3"]
    );
    assert!(prompts.0.lock().unwrap().is_empty());
}

#[test]
fn a_crash_costs_one_call() {
    let mut mock = wide();
    fs::write(mock.there("a"), "").unwrap();
    mock.act("list /", &[Act::Crash]);
    let err = mock.list("/").unwrap_err().to_string();
    assert!(err.contains(&named("libmock_wfx_wide.so crashed")), "{err}");
    assert!(!mock.session.is_running());
    mock.act("list /", &[]);
    assert_eq!(mock.list("/").unwrap(), ["a"]);
    let inits = mock.calls_of(&["init"]);
    assert_eq!(inits.len(), 2);
}

#[test]
fn a_helper_that_died_while_idle_is_replaced() {
    let mut mock = wide();
    mock.act("list /", &[Act::CrashLater]);
    mock.list("/").unwrap();
    wait_for("the crash", || !mock.session.is_running());
    mock.act("list /", &[]);
    mock.list("/").unwrap();
    assert_eq!(mock.calls_of(&["init"]).len(), 2);
}

#[test]
fn cancel_while_the_plugin_works() {
    let mut mock = wide();
    fs::write(mock.there("a"), "").unwrap();
    for (act, survives) in [(Act::Hang, true), (Act::Endless, false)] {
        mock.act("list /", &[]);
        mock.list("/").unwrap();
        mock.calls();
        mock.act("list /", &[act]);
        let control = Control::new();
        let start = Instant::now();
        thread::scope(|scope| {
            let listing = scope.spawn(|| mock.list_with("/", &control));
            wait_for("the listing", || mock.has_called("list /"));
            control.cancel();
            let err = io_error(listing.join().unwrap().unwrap_err());
            assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        });
        assert!(start.elapsed() < Duration::from_secs(10));
        assert_eq!(mock.session.is_running(), survives);
        mock.act("list /", &[]);
        mock.calls();
        assert_eq!(mock.list("/").unwrap(), ["a"]);
        assert_eq!(mock.calls_of(&["init"]).is_empty(), survives);
    }
}

/// A cancel that arrives when its call has just returned, over and over.
#[test]
fn late_cancels_do_not_stop_the_next_call() {
    let mut mock = wide();
    fs::write(mock.there("a"), "").unwrap();
    mock.list("/").unwrap();
    mock.act("list /", &[Act::Busy(3)]);
    let mut cancelled = 0;
    for n in 0..60 {
        let control = Control::new();
        thread::scope(|scope| {
            let listing = scope.spawn(|| mock.list_with("/", &control));
            thread::sleep(Duration::from_micros(500 * (n % 20)));
            control.cancel();
            cancelled += usize::from(listing.join().unwrap().is_err());
        });
        assert_eq!(mock.list("/").unwrap(), ["a"], "{n}");
    }
    assert!(cancelled > 0);
    assert_eq!(mock.calls_of(&["init"]).len(), 1, "never restarted");
}

#[test]
fn calls_take_turns() {
    let mut mock = wide();
    for name in ["0", "1", "2", "3", "4"] {
        fs::create_dir_all(mock.there(name).join("x")).unwrap();
    }
    mock.act("list /0", &[Act::Busy(600)]);
    mock.list("/").unwrap();
    mock.calls();
    let gave_up = Control::new();
    thread::scope(|scope| {
        let mock = &mock;
        let mut waiting = vec![scope.spawn(move || mock.list("/0"))];
        wait_for("the first", || mock.has_called("list /0"));
        for name in ["/1", "/2", "/3"] {
            thread::sleep(Duration::from_millis(40));
            let control = if name == "/2" {
                gave_up.clone()
            } else {
                Control::new()
            };
            waiting.push(scope.spawn(move || mock.list_with(name, &control)));
        }
        thread::sleep(Duration::from_millis(40));
        // Gives up at once, long before the first is done.
        let start = Instant::now();
        gave_up.cancel();
        let second = waiting.remove(2).join().unwrap();
        assert!(start.elapsed() < Duration::from_millis(300));
        let err = io_error(second.unwrap_err());
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        for listing in waiting {
            assert_eq!(listing.join().unwrap().unwrap(), ["x"]);
        }
    });
    let calls = mock.calls_of(&["start", "list /", "end"]);
    assert_eq!(
        calls,
        [
            "start-1 /0/",
            "list /0",
            "end-1 /0/",
            "start-1 /1/",
            "list /1",
            "end-1 /1/",
            "start-1 /3/",
            "list /3",
            "end-1 /3/",
        ]
    );
}

#[test]
fn disconnect_and_shutdown() {
    let mut mock = wide();
    fs::create_dir(mock.there("srv")).unwrap();
    let control = Control::new();
    // Nothing to do, and nothing is started for it.
    mock.session
        .disconnect(Path::new("/srv"), &control)
        .unwrap();
    mock.session.shutdown();
    assert!(mock.calls().is_empty());
    mock.list("/srv").unwrap();
    mock.act(
        "disconnect /srv",
        &[Act::Log(MSGTYPE_DISCONNECT, "DISCONNECT /srv".into())],
    );
    mock.session
        .disconnect(Path::new("/srv"), &control)
        .unwrap();
    assert!(!mock.session.is_running());
    assert!(mock.has_called("disconnect /srv"));
    let logged = mock.logged.lock().unwrap().pop().unwrap();
    assert_eq!(logged, (LogKind::Disconnect, "DISCONNECT /srv".to_owned()));
    // Ends a call that hangs, and those that wait; later ones work.
    mock.act("list /srv", &[Act::Endless]);
    mock.calls();
    thread::scope(|scope| {
        let mock = &mock;
        let hanging = scope.spawn(|| mock.list("/srv"));
        wait_for("the call", || mock.has_called("list /srv"));
        let waiting = scope.spawn(|| mock.list("/"));
        thread::sleep(Duration::from_millis(100));
        mock.session.shutdown();
        assert!(!mock.session.is_running());
        for listing in [hanging, waiting] {
            let err = io_error(listing.join().unwrap().unwrap_err());
            assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        }
    });
    assert_eq!(mock.list("/").unwrap(), ["srv"]);
}

#[test]
fn execute_and_local_names() {
    let mut mock = wide();
    fs::write(mock.there("a"), "").unwrap();
    let control = Control::new();
    let run = |mock: &Mock, verb: &str| {
        mock.session
            .execute(Path::new("/d/../a"), verb, &control)
            .unwrap()
    };
    assert_eq!(run(&mock, "properties"), Executed::Done);
    assert_eq!(
        mock.calls_of(&["verb", "start", "execute", "end"]),
        ["start-11 /", "verb properties", "execute /a", "end-11 /"]
    );
    mock.act("execute /a", &[Act::Code(FS_EXEC_YOURSELF)]);
    assert_eq!(run(&mock, "open"), Executed::OpenYourself);
    mock.act("execute /a", &[Act::Code(FS_EXEC_ERROR)]);
    assert_eq!(run(&mock, "open"), Executed::Failed(None));
    let log = Act::Log(MSGTYPE_IMPORTANTERROR, "no right".into());
    mock.act("execute /a", &[log, Act::Code(FS_EXEC_ERROR)]);
    assert_eq!(
        run(&mock, "open"),
        Executed::Failed(Some("no right".into()))
    );
    mock.script.go_to = "/x/../somewhere/".repeat(20);
    mock.act("execute /a", &[Act::Code(FS_EXEC_SYMLINK)]);
    let Executed::GoTo(path) = run(&mock, "open") else {
        panic!()
    };
    assert_eq!(path.components().count(), 21);

    let local = |mock: &Mock| {
        WfxFileSource::new(mock.session.clone())
            .local_name(Path::new("/a"), &control)
            .unwrap()
    };
    assert_eq!(local(&mock), None);
    mock.script.local_names = true;
    mock.write();
    assert_eq!(local(&mock), Some(mock.there("a")));

    // Without the function the app opens files itself.
    let mock = ansi();
    assert_eq!(run(&mock, "open"), Executed::OpenYourself);
    let err = mock
        .session
        .execute(Path::new("/a"), "properties", &control)
        .unwrap_err();
    assert!(
        err.to_string().contains(&named("libmock_wfx_ansi.so")),
        "{err}"
    );
}

#[test]
fn long_paths_are_refused() {
    let mock = wide();
    let path = format!("/{}", "x".repeat(4096));
    let err = mock.list(&path).unwrap_err().to_string();
    assert!(err.contains("cannot use the path"), "{err}");
    assert!(mock.list("/").unwrap().is_empty());
}
