// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Copying, moving, deleting with a file system plugin, above all: nothing
//! is lost, whatever the plugin does.

mod common;
#[path = "../examples/mock_wfx/script.rs"]
mod script;
#[path = "common/wfx.rs"]
mod wfx_common;

use std::{
    collections::VecDeque,
    fs, io,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use common::{at, mode, named, recorder, run, run_with, set_mode, set_time, symlink};
use dc_core::{
    Control, OpOutcome,
    ask::{Answer, Asker, Choice, Question, QuestionKind},
    operation::{OpError, Operation},
    options::{DirExists, FileExists, Symlinks},
};
use dc_plugins::Secret;
use dc_plugins::wfx::{
    PasswordError, PluginPasswords, WfxCopyMoveOperation, WfxDeleteOperation, WfxDownloadOperation,
    WfxMakeDirOperation, WfxUploadOperation, abi::*, download_file,
};
use dc_vfs_local::CopyOptions;
use script::{Act, Script};
use wfx_common::*;

const DONE: OpOutcome = OpOutcome { complete: true };
const PARTLY: OpOutcome = OpOutcome { complete: false };

fn down(mock: &Mock, what: &[&str], move_: bool, options: CopyOptions) -> WfxDownloadOperation {
    let session = mock.session.clone();
    let root = Path::new("/");
    WfxDownloadOperation::new(
        session,
        root,
        names(what),
        mock.here(""),
        None,
        move_,
        options,
    )
}

fn up(mock: &Mock, what: &[&str], move_: bool, options: CopyOptions) -> WfxUploadOperation {
    let session = mock.session.clone();
    let root = Path::new("/");
    WfxUploadOperation::new(
        session,
        mock.here(""),
        names(what),
        root,
        None,
        move_,
        options,
    )
}

fn within(
    mock: &Mock,
    from: &str,
    what: &[&str],
    to: &str,
    new_name: Option<&str>,
    move_: bool,
    options: CopyOptions,
) -> WfxCopyMoveOperation {
    WfxCopyMoveOperation::new(
        mock.session.clone(),
        Path::new(from),
        names(what),
        Path::new(to),
        new_name.map(Into::into),
        move_,
        options,
    )
}

fn plain() -> CopyOptions {
    CopyOptions::default()
}

fn exists(rule: FileExists) -> CopyOptions {
    CopyOptions {
        file_exists: rule,
        dir_exists: DirExists::CopyInto,
        ..CopyOptions::default()
    }
}

/// Runs `op` with the same answer to everything; also gives the questions.
fn answered(op: &mut dyn Operation, answer: Choice) -> (Result<OpOutcome, OpError>, Vec<Question>) {
    let (asker, asked) = recorder(answer);
    let (result, _) = run_with(op, &Control::new(), asker);
    let asked = asked.lock().unwrap().clone();
    (result, asked)
}

fn message(question: &Question) -> &str {
    match &question.kind {
        QuestionKind::Error { message, .. } => message,
        other => panic!("{other:?}"),
    }
}

/// Starts and ends of operations match.
fn check_status(calls: &[String]) {
    let mut open = Vec::new();
    for call in calls {
        if let Some(start) = call.strip_prefix("start-") {
            open.push(start);
        } else if let Some(end) = call.strip_prefix("end-") {
            let at = open.iter().rposition(|start| *start == end);
            open.remove(at.unwrap_or_else(|| panic!("{call} without a start: {calls:?}")));
        }
    }
    assert!(open.is_empty(), "{open:?} did not end: {calls:?}");
}

#[test]
fn download() {
    for mock in [wide(), ansi()] {
        fs::create_dir_all(mock.there("d/sub")).unwrap();
        fs::write(mock.there("a ä"), "one").unwrap();
        fs::write(mock.there("d/b"), "two").unwrap();
        fs::write(mock.there("d/empty"), "").unwrap();
        set_mode(mock.there("a ä"), 0o4640);
        for path in ["a ä", "d/b", "d/sub", "d"] {
            set_time(mock.there(path), at(1_600_000_000));
        }
        let mut op = down(&mock, &["a ä", "d"], false, plain());
        assert_eq!(run(&mut op).unwrap(), DONE);
        let all = ["a ä=one", "d/", "d/b=two", "d/empty=", "d/sub/"];
        assert_eq!(mock.local(), all);
        assert_eq!(mock.remote(), all);
        for path in ["a ä", "d/b", "d/sub", "d"] {
            let modified = fs::metadata(mock.here(path)).unwrap().modified().unwrap();
            assert_eq!(modified, at(1_600_000_000), "{path}");
        }
        assert_eq!(mode(mock.here("a ä"), 0o640), 0o640, "no set-user-id");
        let calls = mock.calls();
        check_status(&calls);
        assert!(calls.contains(&"start-3 /".to_owned()), "{calls:?}");
        assert!(calls.contains(&"get-dir 700".to_owned()), "{calls:?}");
        let info = calls.iter().find(|c| c.starts_with("get-info")).unwrap();
        let mode = if cfg!(windows) { 0o100644 } else { 0o104640 };
        assert_eq!(*info, format!("get-info 0 3 {mode}"));

        // One file under a new name.
        let mut op = WfxDownloadOperation::new(
            mock.session.clone(),
            Path::new("/d"),
            names(&["b"]),
            mock.here(""),
            Some("c".into()),
            false,
            plain(),
        );
        assert_eq!(run(&mut op).unwrap(), DONE);
        assert_eq!(fs::read_to_string(mock.here("c")).unwrap(), "two");
        let status = mock.calls_of(&["start", "end"]);
        assert_eq!(status, ["start-2 /d/", "end-2 /d/"]);
    }
}

#[test]
fn download_move() {
    for mock in [wide(), ansi()] {
        fs::create_dir_all(mock.there("d/sub")).unwrap();
        fs::write(mock.there("a"), "one").unwrap();
        fs::write(mock.there("d/b"), "two").unwrap();
        let mut op = down(&mock, &["a", "d"], true, plain());
        assert_eq!(run(&mut op).unwrap(), DONE);
        assert_eq!(mock.local(), ["a=one", "d/", "d/b=two", "d/sub/"]);
        assert!(mock.remote().is_empty());
        // The plugin was never told to delete on its own.
        let info = mock.calls_of(&["get-info"]);
        assert!(info.iter().all(|info| info.starts_with("get-info 0 ")));
    }
}

/// Whatever goes wrong with a download: the file that was there stays, no
/// partial one is left, and a move keeps the source.
#[test]
fn failed_downloads_change_nothing() {
    let log = Act::Log(MSGTYPE_IMPORTANTERROR, "connection lost".into());
    let cases: [(&[Act], &str); 8] = [
        (&[Act::Code(FS_FILE_NOTFOUND)], "not found"),
        (&[Act::Code(FS_FILE_READERROR)], "read error"),
        (&[Act::Code(FS_FILE_WRITEERROR)], "write error"),
        (&[Act::Code(FS_FILE_NOTSUPPORTED)], "does not support"),
        (&[log, Act::Code(FS_FILE_READERROR)], "connection lost"),
        (&[Act::Nothing], "there is no file"),
        (&[Act::Short], "2 bytes instead of 4"),
        (&[Act::Crash], "crashed"),
    ];
    for (acts, expected) in cases {
        for move_ in [false, true] {
            let mut mock = wide();
            fs::write(mock.there("a"), "four").unwrap();
            fs::write(mock.there("b"), "fine").unwrap();
            fs::write(mock.here("a"), "old").unwrap();
            mock.act("get /a", acts);
            let mut op = down(&mock, &["a", "b"], move_, exists(FileExists::Overwrite));
            let (result, asked) = answered(&mut op, Choice::Skip);
            assert_eq!(result.unwrap(), PARTLY, "{acts:?}");
            assert_eq!(asked.len(), 1);
            let text = message(&asked[0]);
            assert!(text.contains(expected), "{text}");
            assert!(text.contains(&named("libmock_wfx_wide.so")), "{text}");
            assert_eq!(mock.local(), ["a=old", "b=fine"], "{acts:?}");
            let rest: &[&str] = if move_ {
                &["a=four"]
            } else {
                &["a=four", "b=fine"]
            };
            assert_eq!(mock.remote(), rest);
            if acts != [Act::Crash] {
                check_status(&mock.calls());
            }
        }
    }
}

#[test]
fn cancelled_downloads_change_nothing() {
    for act in [Act::Hang, Act::Endless] {
        let mut mock = wide();
        fs::write(mock.there("a"), "four").unwrap();
        fs::write(mock.here("a"), "old").unwrap();
        mock.act("get /a", std::slice::from_ref(&act));
        let control = Control::new();
        thread::scope(|scope| {
            let mock = &mock;
            let running = scope.spawn(|| {
                let mut op = down(mock, &["a"], true, exists(FileExists::Overwrite));
                run_with(&mut op, &control, recorder(Choice::Abort).0).0
            });
            wait_for("the call", || mock.has_called("get /a"));
            control.cancel();
            assert!(matches!(running.join().unwrap(), Err(OpError::Aborted)));
        });
        assert_eq!(mock.local(), ["a=old"], "{act:?}");
        assert_eq!(mock.remote(), ["a=four"]);
        // A plugin that stopped is told that the operation is over.
        if act == Act::Hang {
            check_status(&mock.calls());
            assert!(mock.session.is_running());
        } else {
            assert!(!mock.session.is_running());
        }
    }
    // The user cancelled in the plugin's dialog.
    let mut mock = wide();
    fs::write(mock.there("a"), "four").unwrap();
    mock.act("get /a", &[Act::Code(FS_FILE_USERABORT)]);
    let result = run(&mut down(&mock, &["a"], false, plain()));
    assert!(matches!(result, Err(OpError::Aborted)));
    assert!(mock.local().is_empty());
    check_status(&mock.calls());
}

#[test]
fn retry_after_a_crash() {
    let mut mock = wide();
    fs::write(mock.there("a"), "four").unwrap();
    mock.act("get /a", &[Act::Crash]);
    let dir = mock.dir.path().to_owned();
    let asker = move |_: &Question| {
        write_script(&dir, &Script::default());
        Answer::from(Choice::Retry)
    };
    let mut op = down(&mock, &["a"], true, plain());
    let (result, _) = run_with(&mut op, &Control::new(), Box::new(asker));
    assert_eq!(result.unwrap(), DONE);
    assert_eq!(mock.local(), ["a=four"]);
    assert!(mock.remote().is_empty());
    // The new helper was told of the operation as well.
    let status = mock.calls_of(&["start", "end", "init"]);
    assert_eq!(
        status,
        ["init", "start-2 /", "init", "start-2 /", "end-2 /"]
    );
}

#[test]
fn downloads_of_unknown_size() {
    let mut mock = wide();
    for (name, listed) in [("a", -1), ("b", 0), ("c", 3)] {
        fs::write(mock.there(name), "four").unwrap();
        mock.script.sizes.insert(name.into(), listed);
    }
    mock.write();
    // Copied, but a move does not trust them.
    let mut op = down(&mock, &["a", "b", "c"], true, plain());
    let (result, asked) = answered(&mut op, Choice::Skip);
    assert_eq!(result.unwrap(), PARTLY);
    assert_eq!(asked.len(), 1);
    assert!(message(&asked[0]).contains("4 bytes instead of 3"));
    assert_eq!(mock.local(), ["a=four", "b=four"]);
    assert_eq!(mock.remote().len(), 3);
}

#[test]
fn links_to_local_files_are_never_deleted() {
    let mut mock = wide();
    fs::create_dir(mock.there("d")).unwrap();
    fs::write(mock.there("d/a"), "x").unwrap();
    fs::create_dir(mock.here("e")).unwrap();
    fs::write(mock.here("e/b"), "y").unwrap();
    fs::create_dir(mock.here("empty")).unwrap();
    mock.script.links_to_local = true;
    mock.write();
    let mut op = down(&mock, &["d"], true, plain());
    assert_eq!(run(&mut op).unwrap(), PARTLY);
    let mut op = up(&mock, &["e", "empty"], true, plain());
    assert_eq!(run(&mut op).unwrap(), PARTLY);
    assert_eq!(mock.local(), ["d/", "d/a=x", "e/", "e/b=y", "empty/"]);
    assert_eq!(mock.remote(), ["d/", "d/a=x", "e/", "e/b=y", "empty/"]);
    assert!(mock.calls_of(&["delete", "rmdir"]).is_empty());
}

/// A plugin that shows the local files themselves, without saying so.
#[test]
fn moving_a_file_onto_itself_through_the_plugin() {
    let mut mock = wide();
    fs::write(mock.there("a"), "only").unwrap();
    mock.script.local_names = true;
    mock.write();
    let mut op = WfxDownloadOperation::new(
        mock.session.clone(),
        Path::new("/"),
        names(&["a"]),
        mock.there(""),
        None,
        true,
        exists(FileExists::Overwrite),
    );
    assert_eq!(run(&mut op).unwrap(), PARTLY);
    assert_eq!(mock.remote(), ["a=only"]);
    let mut op = WfxUploadOperation::new(
        mock.session.clone(),
        mock.there(""),
        names(&["a"]),
        Path::new("/"),
        None,
        true,
        exists(FileExists::Overwrite),
    );
    assert_eq!(run(&mut op).unwrap(), PARTLY);
    assert_eq!(mock.remote(), ["a=only"]);
}

#[test]
fn download_conflicts() {
    let mock = wide();
    let reset = || {
        for name in ["a", "Copy (1) a"] {
            let _ = fs::remove_file(mock.here(name));
        }
        fs::write(mock.there("a"), "new!").unwrap();
        fs::write(mock.here("a"), "old").unwrap();
    };
    let cases: [(FileExists, OpOutcome, &[&str]); 5] = [
        (FileExists::Skip, PARTLY, &["a=old"]),
        (FileExists::Overwrite, DONE, &["a=new!"]),
        (FileExists::OverwriteLarger, PARTLY, &["a=old"]),
        (
            FileExists::AutoRenameSource,
            DONE,
            &["Copy (1) a=new!", "a=old"],
        ),
        (
            FileExists::AutoRenameTarget,
            DONE,
            &["Copy (1) a=old", "a=new!"],
        ),
    ];
    for (rule, outcome, local) in cases {
        reset();
        let result = run(&mut down(&mock, &["a"], false, exists(rule)));
        assert_eq!(result.unwrap(), outcome, "{rule:?}");
        assert_eq!(mock.local(), local, "{rule:?}");
    }
    // The existing one gets its new name only when the new one is there.
    let mut mock = wide();
    fs::write(mock.there("a"), "new!").unwrap();
    fs::write(mock.here("a"), "old").unwrap();
    mock.act("get /a", &[Act::Code(FS_FILE_READERROR)]);
    let mut op = down(&mock, &["a"], false, exists(FileExists::AutoRenameTarget));
    assert_eq!(answered(&mut op, Choice::Skip).0.unwrap(), PARTLY);
    assert_eq!(mock.local(), ["a=old"]);
}

#[test]
fn a_link_at_the_target_is_replaced() {
    if !common::has_links() {
        return;
    }
    let mock = wide();
    fs::write(mock.there("a"), "new").unwrap();
    fs::write(mock.here("precious"), "old").unwrap();
    symlink("precious", mock.here("a")).unwrap();
    let mut op = down(&mock, &["a"], false, exists(FileExists::Overwrite));
    assert_eq!(run(&mut op).unwrap(), DONE);
    assert_eq!(mock.local(), ["a=new", "precious=old"]);
}

/// Someone puts a file there while the plugin works.
#[test]
fn a_target_that_appears_meanwhile() {
    let mut mock = wide();
    fs::write(mock.there("a"), "new").unwrap();
    mock.act("get /a", &[Act::Busy(400)]);
    thread::scope(|scope| {
        let mock = &mock;
        let running =
            scope.spawn(|| answered(&mut down(mock, &["a"], true, plain()), Choice::Skip));
        wait_for("the call", || mock.has_called("get /a"));
        fs::write(mock.here("a"), "someone else's").unwrap();
        let (result, asked) = running.join().unwrap();
        assert_eq!(result.unwrap(), PARTLY);
        assert!(matches!(
            asked[..],
            [Question {
                kind: QuestionKind::FileExists { .. },
                ..
            }]
        ));
    });
    assert_eq!(mock.local(), ["a=someone else's"]);
    assert_eq!(mock.remote(), ["a=new"]);
}

/// Two files of a flat view with the same name.
#[test]
fn one_name_for_two_sources() {
    let mock = wide();
    for (base, dirs) in [(mock.there(""), ["x", "y"]), (mock.here(""), ["v", "w"])] {
        for dir in dirs {
            fs::create_dir(base.join(dir)).unwrap();
            fs::write(base.join(dir).join("a"), dir).unwrap();
        }
    }
    let mut op = down(&mock, &["x/a", "y/a"], true, exists(FileExists::Overwrite));
    let (result, asked) = answered(&mut op, Choice::Skip);
    assert_eq!(result.unwrap(), PARTLY);
    assert_eq!(asked.len(), 1);
    assert_eq!(fs::read_to_string(mock.here("a")).unwrap(), "x");
    assert!(mock.there("y/a").exists() && !mock.there("x/a").exists());

    let mut op = up(&mock, &["v/a", "w/a"], true, exists(FileExists::Overwrite));
    let (result, asked) = answered(&mut op, Choice::Skip);
    assert_eq!(result.unwrap(), PARTLY);
    assert_eq!(asked.len(), 1);
    assert_eq!(fs::read_to_string(mock.there("a")).unwrap(), "v");
    assert!(mock.here("w/a").exists() && !mock.here("v/a").exists());
    // Even if told to overwrite: only what is there is deleted.
    let mut op = up(&mock, &["w/a"], false, exists(FileExists::Overwrite));
    assert_eq!(run(&mut op).unwrap(), DONE);

    let mut op = within(&mock, "/", &["x", "y/a"], "/z", None, true, plain());
    run(&mut WfxMakeDirOperation::new(
        mock.session.clone(),
        Path::new("/z"),
    ))
    .unwrap();
    assert_eq!(run(&mut op).unwrap(), DONE);
}

#[test]
fn links_in_a_plugin() {
    if !common::has_links() {
        return;
    }
    let mock = wide();
    fs::create_dir(mock.there("d")).unwrap();
    fs::write(mock.there("d/f"), "text").unwrap();
    symlink("d", mock.there("to-d")).unwrap();
    symlink("d/f", mock.there("to-f")).unwrap();
    let options = |symlinks| CopyOptions {
        symlinks,
        ..plain()
    };
    let links = ["to-d", "to-f"];
    let mut op = down(&mock, &links, false, options(Symlinks::DontFollow));
    assert_eq!(run(&mut op).unwrap(), PARTLY);
    assert!(mock.local().is_empty());
    let mut op = down(&mock, &links, false, options(Symlinks::Follow));
    assert_eq!(run(&mut op).unwrap(), DONE);
    assert_eq!(mock.local(), ["to-d/", "to-d/f=text", "to-f=text"]);
    // A move asks, and leaves them.
    let (result, asked) = answered(&mut down(&mock, &links, true, plain()), Choice::SkipAll);
    assert_eq!(result.unwrap(), PARTLY);
    assert_eq!(asked.len(), 1);
    // Deleting deletes the links only.
    let mut op = WfxDeleteOperation::new(mock.session.clone(), Path::new("/"), names(&links));
    assert_eq!(run(&mut op).unwrap(), DONE);
    assert_eq!(mock.remote(), ["d/", "d/f=text"]);
}

#[test]
fn a_link_loop_ends() {
    if !common::has_links() {
        return;
    }
    let mock = wide();
    fs::create_dir(mock.there("d")).unwrap();
    symlink(".", mock.there("d/again")).unwrap();
    let options = CopyOptions {
        symlinks: Symlinks::Follow,
        ..plain()
    };
    let mut op = down(&mock, &["d"], false, options);
    // Either we or the system count.
    let (result, asked) = answered(&mut op, Choice::Abort);
    assert!(matches!(result, Err(OpError::Aborted)) || asked.is_empty());
}

#[test]
fn upload() {
    for mock in [wide(), ansi()] {
        fs::create_dir_all(mock.here("d/sub")).unwrap();
        fs::write(mock.here("a ä"), "one").unwrap();
        fs::write(mock.here("d/b"), "two").unwrap();
        set_time(mock.here("a ä"), at(1_600_000_000));
        let all = ["a ä=one", "d/", "d/b=two", "d/sub/"];
        let mut op = up(&mock, &["a ä", "d"], false, plain());
        assert_eq!(run(&mut op).unwrap(), DONE);
        assert_eq!(mock.remote(), all);
        assert_eq!(mock.local(), all);
        let calls = mock.calls();
        check_status(&calls);
        assert!(calls.contains(&"start-5 /".to_owned()));
        assert!(calls.contains(&"start-10 /d/".to_owned()), "{calls:?}");
        if mock.session.known_info().unwrap().set_time {
            let modified = fs::metadata(mock.there("a ä")).unwrap().modified();
            assert_eq!(modified.unwrap(), at(1_600_000_000));
        }
        // The same again as a move, over what is there.
        let mut op = up(&mock, &["a ä", "d"], true, exists(FileExists::Overwrite));
        assert_eq!(run(&mut op).unwrap(), DONE);
        assert_eq!(mock.remote(), all);
        assert!(mock.local().is_empty());
        let flags = mock.calls_of(&["put-flags"]);
        assert_eq!(
            flags,
            ["put-flags 1", "put-flags 1"],
            "overwrite, never move"
        );
    }
}

/// A move keeps the local file unless the plugin has it, complete.
#[test]
fn failed_uploads_keep_the_source() {
    let cases: [(&[Act], usize); 6] = [
        (&[Act::Code(FS_FILE_WRITEERROR)], 1),
        (&[Act::Code(FS_FILE_READERROR)], 1),
        (&[Act::Code(99)], 1),
        (&[Act::Crash], 1),
        // It says that it worked.
        (&[Act::Nothing], 0),
        (&[Act::Short], 0),
    ];
    for (acts, questions) in cases {
        let mut mock = wide();
        fs::create_dir(mock.here("d")).unwrap();
        fs::write(mock.here("d/a"), "four").unwrap();
        fs::write(mock.here("d/b"), "fine").unwrap();
        mock.act("put /d/a", acts);
        let mut op = up(&mock, &["d"], true, plain());
        let (result, asked) = answered(&mut op, Choice::Skip);
        assert_eq!(result.unwrap(), PARTLY, "{acts:?}");
        assert_eq!(asked.len(), questions, "{acts:?}");
        assert_eq!(mock.local(), ["d/", "d/a=four"], "{acts:?}");
        assert!(mock.remote().contains(&"d/b=fine".to_owned()));
    }
}

/// The size alone does not tell whether a file of the same size was replaced.
#[test]
fn a_replaced_file_of_the_same_size() {
    let overwrite = || exists(FileExists::Overwrite);
    let mut mock = wide();
    for name in ["a", "b"] {
        fs::write(mock.here(name), "new!").unwrap();
        fs::write(mock.there(name), "old!").unwrap();
        let file = fs::File::options().write(true).open(mock.there(name));
        file.unwrap().set_modified(at(1_500_000_000)).unwrap();
    }
    mock.act("put /a", &[Act::Nothing]);
    let mut op = up(&mock, &["a", "b"], true, overwrite());
    assert_eq!(run(&mut op).unwrap(), PARTLY);
    assert_eq!(mock.local(), ["a=new!"]);
    assert_eq!(mock.remote(), ["a=old!", "b=new!"]);
}

#[test]
fn a_source_that_changes_is_kept() {
    let mut mock = wide();
    fs::write(mock.here("a"), "old!").unwrap();
    mock.act("settime /a", &[Act::Busy(400)]);
    thread::scope(|scope| {
        let mock = &mock;
        let running = scope.spawn(|| run(&mut up(mock, &["a"], true, plain())));
        wait_for("the call", || mock.has_called("settime /a"));
        fs::write(mock.here("a"), "new!").unwrap();
        assert_eq!(running.join().unwrap().unwrap(), PARTLY);
    });
    assert_eq!(mock.local(), ["a=new!"]);
}

#[test]
fn a_cancelled_upload_keeps_everything() {
    let mut mock = wide();
    for name in ["a", "b"] {
        fs::write(mock.here(name), name).unwrap();
    }
    mock.act("put /b", &[Act::Hang]);
    let control = Control::new();
    thread::scope(|scope| {
        let mock = &mock;
        let running = scope.spawn(|| {
            let mut op = up(mock, &["a", "b"], true, plain());
            run_with(&mut op, &control, recorder(Choice::Abort).0).0
        });
        wait_for("the call", || mock.has_called("put /b"));
        control.cancel();
        assert!(matches!(running.join().unwrap(), Err(OpError::Aborted)));
    });
    assert_eq!(mock.local(), ["a=a", "b=b"]);
    check_status(&mock.calls());
}

#[test]
fn upload_conflicts() {
    let mut mock = wide();
    fs::write(mock.here("a"), "new").unwrap();
    fs::write(mock.there("a"), "old").unwrap();
    let (result, asked) = answered(&mut up(&mock, &["a"], true, plain()), Choice::Skip);
    assert_eq!(result.unwrap(), PARTLY);
    let QuestionKind::FileExists { target, .. } = &asked[0].kind else {
        panic!("{asked:?}");
    };
    assert_eq!(target.path, Path::new("wfx://Mock/a"));
    assert_eq!(target.size, 3);
    assert!(mock.calls_of(&["put"]).is_empty(), "seen before");
    assert_eq!(
        (mock.local(), mock.remote()),
        (vec!["a=new".into()], vec!["a=old".into()])
    );

    // The plugin says so, though it lists nothing; also that it could resume.
    for code in [FS_FILE_EXISTS, FS_FILE_EXISTSRESUMEALLOWED] {
        fs::write(mock.here("b"), "b").unwrap();
        mock.act("put /b", &[Act::Code(code)]);
        let (result, asked) = answered(&mut up(&mock, &["b"], true, plain()), Choice::Skip);
        assert_eq!(result.unwrap(), PARTLY);
        assert!(matches!(asked[0].kind, QuestionKind::FileExists { .. }));
        assert!(!asked[0].choices.contains(&Choice::Retry));
        // After "Overwrite" it gets the flag; if it still refuses, that is
        // an error.
        mock.calls();
        let (asker, asked) = scripted(&[Choice::Overwrite, Choice::Skip]);
        let mut op = up(&mock, &["b"], true, plain());
        let (result, _) = run_with(&mut op, &Control::new(), asker);
        assert_eq!(result.unwrap(), PARTLY);
        assert_eq!(asked.lock().unwrap().len(), 2);
        let flags = mock.calls_of(&["put-flags"]);
        assert_eq!(flags, ["put-flags 0", "put-flags 1"]);
        assert!(mock.here("b").exists());
    }

    // The existing one is renamed first.
    let mut op = up(&mock, &["a"], true, exists(FileExists::AutoRenameTarget));
    assert_eq!(run(&mut op).unwrap(), DONE);
    assert_eq!(mock.remote(), ["Copy (1) a=old", "a=new"]);
}

/// Gives these answers, one after the other.
fn scripted(answers: &[Choice]) -> (Box<dyn Asker>, Arc<Mutex<Vec<Question>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let mut answers = VecDeque::from(answers.to_vec());
    let record = asked.clone();
    let asker = move |question: &Question| {
        record.lock().unwrap().push(question.clone());
        Answer::from(answers.pop_front().expect("no more answers"))
    };
    (Box::new(asker), asked)
}

/// A plugin that calls every name taken does not make us ask forever.
#[test]
fn names_do_not_run_on() {
    let mut mock = wide();
    fs::write(mock.here("a"), "x").unwrap();
    mock.script.taken = true;
    mock.write();
    let mut op = up(&mock, &["a"], true, exists(FileExists::AutoRenameSource));
    let (result, asked) = answered(&mut op, Choice::Skip);
    assert_eq!(result.unwrap(), PARTLY);
    assert_eq!(asked.len(), 1);
    assert_eq!(mock.local(), ["a=x"]);
}

#[test]
fn an_upload_does_not_write_through_a_link() {
    if !common::has_links() {
        return;
    }
    let mock = wide();
    fs::write(mock.there("precious"), "old").unwrap();
    symlink("precious", mock.there("a")).unwrap();
    fs::write(mock.here("a"), "new").unwrap();
    let mut op = up(&mock, &["a"], false, exists(FileExists::Overwrite));
    assert_eq!(run(&mut op).unwrap(), DONE);
    assert_eq!(mock.remote(), ["a=new", "precious=old"]);
}

#[test]
fn local_links_and_special_files() {
    if !common::has_links() {
        return;
    }
    let mock = wide();
    fs::create_dir(mock.here("d")).unwrap();
    fs::write(mock.here("d/f"), "text").unwrap();
    symlink("d/f", mock.here("link")).unwrap();
    let options = CopyOptions {
        symlinks: Symlinks::Follow,
        ..plain()
    };
    let mut op = up(&mock, &["link"], false, options);
    assert_eq!(run(&mut op).unwrap(), DONE);
    assert_eq!(mock.remote(), ["link=text"]);
    let (result, _) = answered(&mut up(&mock, &["link"], true, plain()), Choice::Skip);
    assert_eq!(result.unwrap(), PARTLY);
    assert!(mock.here("link").is_symlink());
}

#[test]
fn rename_is_one_call() {
    let mut mock = wide();
    fs::create_dir(mock.there("d")).unwrap();
    fs::write(mock.there("d/f"), "text").unwrap();
    fs::write(mock.there("file"), "other").unwrap();
    let mut op = within(&mock, "/", &["d"], "/", Some("e"), true, plain());
    assert_eq!(run(&mut op).unwrap(), DONE);
    assert_eq!(mock.remote(), ["e/", "e/f=text", "file=other"]);
    assert_eq!(
        mock.calls_of(&["renmov", "start", "end", "mkdir"]),
        ["start-6 /", "renmov-to /e 1 0", "renmov /d", "end-6 /"]
    );
    // Onto something else: nothing happens without a yes.
    for (from, to) in [("file", "e"), ("e", "file"), ("e", "e")] {
        let mut op = within(&mock, "/", &[from], "/", Some(to), true, plain());
        let (result, asked) = answered(&mut op, Choice::Skip);
        assert_eq!(result.unwrap(), PARTLY, "{from} {to}");
        assert_eq!(asked.len(), 1);
    }
    assert_eq!(mock.remote(), ["e/", "e/f=text", "file=other"]);
    assert!(mock.calls_of(&["renmov"]).is_empty());
    mock.act("renmov /file", &[Act::Code(FS_FILE_WRITEERROR)]);
    let mut op = within(&mock, "/", &["file"], "/", Some("g"), true, plain());
    let (result, asked) = answered(&mut op, Choice::Abort);
    assert!(matches!(result, Err(OpError::Aborted)));
    assert!(message(&asked[0]).contains("write error"));
    check_status(&mock.calls());
}

#[test]
fn copy_and_move_within() {
    if !common::has_links() {
        return;
    }
    let mock = wide();
    for dir in ["d/sub", "to/d"] {
        fs::create_dir_all(mock.there(dir)).unwrap();
    }
    fs::write(mock.there("d/f"), "new").unwrap();
    fs::write(mock.there("to/d/f"), "old").unwrap();
    symlink("f", mock.there("d/link")).unwrap();
    let options = || exists(FileExists::Overwrite);
    let mut op = within(&mock, "/", &["d"], "/to", None, true, options());
    assert_eq!(run(&mut op).unwrap(), DONE);
    let moved = ["to/", "to/d/", "to/d/f=new", "to/d/link -> f", "to/d/sub/"];
    assert_eq!(mock.remote(), moved);

    let mut op = within(&mock, "/to/d", &["f"], "/", None, false, options());
    assert_eq!(run(&mut op).unwrap(), DONE);
    assert_eq!(mock.remote()[0], "f=new");
    // Onto itself: asked, or a copy beside it.
    let mut op = within(&mock, "/", &["f"], "/", None, false, options());
    let (result, asked) = answered(&mut op, Choice::Skip);
    assert_eq!(result.unwrap(), PARTLY);
    assert!(matches!(asked[0].kind, QuestionKind::SameFile { .. }));
    let options = CopyOptions {
        auto_rename_itself: true,
        ..options()
    };
    let mut op = within(&mock, "/", &["f"], "/", None, false, options.clone());
    assert_eq!(run(&mut op).unwrap(), DONE);
    assert_eq!(mock.remote()[0], "Copy (1) f=new");
    let mut op = within(&mock, "/", &["f"], "/", None, true, options);
    assert_eq!(answered(&mut op, Choice::Skip).0.unwrap(), PARTLY, "a move");
    assert!(mock.there("f").exists());
}

#[test]
fn wrong_jobs_are_refused() {
    let mock = wide();
    fs::create_dir_all(mock.there("d/e")).unwrap();
    let jobs = [
        ("/", "d", "/d/e", None),
        ("/", "d", "/d", None),
        ("/", "..", "/", None),
        ("/", "", "/", None),
        ("/", "/etc", "/", None),
        ("/", "d", "/", Some("../x")),
        ("/", "d", "/", Some("x/")),
        ("/", "d", "/", Some("")),
    ];
    for (from, name, to, new_name) in jobs {
        let mut op = within(&mock, from, &[name], to, new_name, true, plain());
        let result = run(&mut op);
        assert!(matches!(result, Err(OpError::Invalid(_))), "{name} {to}");
    }
    assert!(mock.calls().is_empty());
    // A plugin without the function.
    let mock = ansi();
    fs::write(mock.there("a"), "").unwrap();
    let mut op = within(&mock, "/", &["a"], "/", Some("b"), true, plain());
    let Err(OpError::Io { source, .. }) = run(&mut op) else {
        panic!()
    };
    assert_eq!(source.kind(), io::ErrorKind::Unsupported);
}

/// Something in a folder could not be moved, or appeared meanwhile.
#[test]
fn folders_go_only_when_empty() {
    let mut mock = wide();
    fs::create_dir_all(mock.there("d/sub")).unwrap();
    fs::write(mock.there("d/sub/a"), "a").unwrap();
    fs::write(mock.there("d/b"), "b").unwrap();
    mock.act("get /d/b", &[Act::Busy(400)]);
    thread::scope(|scope| {
        let mock = &mock;
        let running = scope.spawn(|| run(&mut down(mock, &["d"], true, plain())));
        wait_for("the call", || mock.has_called("get /d/b"));
        fs::write(mock.there("d/sub/late"), "late").unwrap();
        assert_eq!(running.join().unwrap().unwrap(), PARTLY);
    });
    assert_eq!(mock.remote(), ["d/", "d/sub/", "d/sub/late=late"]);
    assert!(mock.calls_of(&["rmdir"]).is_empty());

    // An entry we cannot even name.
    mock.act("get /d/b", &[]);
    mock.script.names = vec!["../evil".into()];
    mock.write();
    let mut op = down(&mock, &["d"], true, exists(FileExists::Overwrite));
    assert_eq!(run(&mut op).unwrap(), PARTLY);
    assert!(mock.there("d/sub").exists());
    assert!(!mock.dir.path().join("evil").exists());
    assert!(mock.calls_of(&["rmdir"]).is_empty());
}

#[test]
fn delete() {
    let mut mock = wide();
    fs::create_dir_all(mock.there("d/sub")).unwrap();
    for name in ["d/sub/a", "d/b", "c", "keep"] {
        fs::write(mock.there(name), "").unwrap();
    }
    mock.act("delete /d/sub/a", &[Act::Code(FS_FILE_WRITEERROR)]);
    let delete = |mock: &Mock, what: &[&str]| {
        WfxDeleteOperation::new(mock.session.clone(), Path::new("/"), names(what))
    };
    let (result, asked) = answered(&mut delete(&mock, &["d", "c"]), Choice::Skip);
    assert_eq!(result.unwrap(), PARTLY);
    assert_eq!(asked.len(), 1);
    // Not the folders, though this plugin would take all that is in them.
    assert_eq!(mock.remote(), ["d/", "d/sub/", "d/sub/a=", "keep="]);
    let calls = mock.calls();
    check_status(&calls);
    assert!(calls.contains(&"start-8 /".to_owned()));
    mock.act("delete /d/sub/a", &[]);
    assert_eq!(run(&mut delete(&mock, &["d"])).unwrap(), DONE);
    assert_eq!(mock.remote(), ["keep="]);
    // A folder that cannot be read is not deleted.
    fs::create_dir_all(mock.there("d/sub")).unwrap();
    let log = Act::Log(MSGTYPE_IMPORTANTERROR, "denied".into());
    mock.act("list /d/sub", &[log, Act::Code(1)]);
    let (result, asked) = answered(&mut delete(&mock, &["d"]), Choice::Skip);
    assert_eq!(result.unwrap(), PARTLY);
    assert!(message(&asked[0]).contains("denied"));
    assert_eq!(mock.remote(), ["d/", "d/sub/", "keep="]);
}

#[test]
fn make_dir() {
    let mut mock = wide();
    let make = |mock: &Mock, path: &str| {
        run(&mut WfxMakeDirOperation::new(
            mock.session.clone(),
            Path::new(path),
        ))
    };
    assert_eq!(make(&mock, "/a/b/c").unwrap(), DONE);
    assert_eq!(mock.remote(), ["a/", "a/b/", "a/b/c/"]);
    check_status(&mock.calls());
    let Err(OpError::Io { path, source }) = make(&mock, "/a/b") else {
        panic!()
    };
    assert_eq!(path, Path::new("wfx://Mock/a/b"));
    assert_eq!(source.kind(), io::ErrorKind::AlreadyExists);
    mock.act("mkdir /x", &[Act::Code(1)]);
    let err = make(&mock, "/x").unwrap_err().to_string();
    assert!(err.contains("could not create the folder"), "{err}");
}

#[test]
fn single_files_for_viewing() {
    let mut mock = wide();
    fs::create_dir(mock.there("d")).unwrap();
    fs::write(mock.there("d/a"), "text").unwrap();
    let control = Control::new();
    let get = |mock: &Mock, from: &str, to: &str| {
        download_file(&mock.session, Path::new(from), &mock.here(to), &control)
    };
    get(&mock, "/d/a", "other name").unwrap();
    get(&mock, "/d", "folder").unwrap();
    let local = ["folder/", "folder/a=text", "other name=text"];
    assert_eq!(mock.local(), local);
    let err = get(&mock, "/d/a", "other name").unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
    assert!(get(&mock, "/d/missing", "x").is_err());
    mock.act("get /d/a", &[Act::Crash]);
    let err = get(&mock, "/d/a", "x").unwrap_err().to_string();
    assert!(err.contains("crashed"), "{err}");
    assert_eq!(mock.local(), local);
    control.cancel();
    let err = get(&mock, "/d/a", "x").unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
}

/// A panel gets its listing between two files of a copy.
#[test]
fn listings_get_in_between() {
    let mut mock = wide();
    for n in 0..4 {
        fs::write(mock.there(&n.to_string()), "x").unwrap();
        mock.script
            .acts
            .insert(format!("get /{n}"), vec![Act::Busy(150)]);
    }
    fs::create_dir(mock.there("d")).unwrap();
    mock.write();
    thread::scope(|scope| {
        let mock = &mock;
        let running = scope.spawn(|| run(&mut down(mock, &["0", "1", "2", "3"], false, plain())));
        wait_for("the first", || mock.has_called("get /0"));
        thread::sleep(Duration::from_millis(20));
        mock.list("/d").unwrap();
        assert!(!mock.has_called("get /3"));
        assert_eq!(running.join().unwrap().unwrap(), DONE);
    });
    check_status(&mock.calls());
}

#[test]
fn shutdown_ends_an_operation() {
    let mut mock = wide();
    for name in ["a", "b"] {
        fs::write(mock.there(name), "x").unwrap();
    }
    mock.act("get /a", &[Act::Hang]);
    thread::scope(|scope| {
        let mock = &mock;
        let running = scope.spawn(|| run(&mut down(mock, &["a", "b"], true, plain())));
        wait_for("the call", || mock.has_called("get /a"));
        mock.session.shutdown();
        assert!(matches!(running.join().unwrap(), Err(OpError::Aborted)));
    });
    assert!(!mock.session.is_running());
    assert!(mock.local().is_empty());
    assert_eq!(mock.calls_of(&["init"]).len(), 1);
}

/// A dialog of the password store closes when the operation is cancelled.
#[test]
fn cancel_while_a_password_is_asked() {
    struct Waits(AtomicBool);
    impl PluginPasswords for Waits {
        fn load(&self, _: &str, _: bool, control: &Control) -> Result<Secret, PasswordError> {
            self.0.store(true, Ordering::Relaxed);
            wait_for("the cancel", || control.is_cancelled());
            Err(PasswordError::Failed)
        }
        fn save(&self, _: &str, _: &Secret, _: &Control) -> Result<(), PasswordError> {
            Err(PasswordError::NotSupported)
        }
        fn delete(&self, _: &str, _: &Control) -> Result<(), PasswordError> {
            Err(PasswordError::NotSupported)
        }
    }
    let mut mock = wide();
    let store = Arc::new(Waits(AtomicBool::new(false)));
    mock.session.set_passwords(store.clone());
    fs::write(mock.there("a"), "x").unwrap();
    let load = Act::Crypt {
        mode: FS_CRYPT_LOAD_PASSWORD,
        name: "srv".into(),
        password: String::new(),
        max: 100,
    };
    mock.act("get /a", &[load]);
    let control = Control::new();
    thread::scope(|scope| {
        let running = scope.spawn(|| {
            let mut op = down(&mock, &["a"], false, plain());
            run_with(&mut op, &control, recorder(Choice::Abort).0).0
        });
        wait_for("the question", || store.0.load(Ordering::Relaxed));
        control.cancel();
        assert!(matches!(running.join().unwrap(), Err(OpError::Aborted)));
    });
    assert!(mock.session.is_running());
}
