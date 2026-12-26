// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Copy/move behaviour against temp dirs, ported from the rules in
//! `doublecmd/src/filesources/filesystem/ufilesystemutil.pas`.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use dc_core::{
    ask::{Answer, QuestionKind},
    control::Control,
    operation::{OperationEvent, OperationState, PROGRESS_INTERVAL},
};
use tempfile::TempDir;

use super::*;
use crate::link::{test_read_only, test_symlink as symlink};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;

/// Answers questions from a script and records them.
#[derive(Clone, Default)]
struct Script {
    answers: Arc<Mutex<Vec<Answer>>>,
    asked: Arc<Mutex<Vec<Question>>>,
}

impl Script {
    fn new(answers: impl IntoIterator<Item = Answer>) -> Self {
        let mut answers: Vec<_> = answers.into_iter().collect();
        answers.reverse();
        Self {
            answers: Arc::new(Mutex::new(answers)),
            ..Self::default()
        }
    }

    fn asked(&self) -> Vec<QuestionKind> {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .map(|q| q.kind.clone())
            .collect()
    }
}

fn run_with(
    mode: Mode,
    sources: &[PathBuf],
    destination: Destination,
    options: CopyOptions,
    script: &Script,
) -> Result<OpOutcome, OpError> {
    let asker = {
        let script = script.clone();
        move |q: &Question| {
            script.asked.lock().unwrap().push(q.clone());
            script
                .answers
                .lock()
                .unwrap()
                .pop()
                .unwrap_or_else(|| panic!("unexpected question: {q:?}"))
        }
    };
    let mut ctx = OpContext::new(Control::new(), Box::new(asker), None);
    CopyOperation::new(mode, sources.to_vec(), destination, options).run(&mut ctx)
}

fn copy(sources: &[PathBuf], dir: &Path, options: CopyOptions, script: &Script) -> OpOutcome {
    run_with(
        Mode::Copy,
        sources,
        Destination::Into(dir.to_owned()),
        options,
        script,
    )
    .unwrap()
}

struct Fixture {
    _tmp: TempDir,
    src: PathBuf,
    dst: PathBuf,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dst).unwrap();
    Fixture {
        _tmp: tmp,
        src,
        dst,
    }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

fn set_mtime(path: &Path, secs_ago: u64) {
    let time = SystemTime::now() - Duration::from_secs(secs_ago);
    let times = fs::FileTimes::new().set_modified(time).set_accessed(time);
    fs::set_times(path, times).unwrap();
}

fn mtime(path: &Path) -> SystemTime {
    fs::symlink_metadata(path).unwrap().modified().unwrap()
}

fn no_questions() -> Script {
    Script::default()
}

#[test]
fn copies_a_file_with_mode_and_times() {
    let f = fixture();
    let a = f.src.join("a.txt");
    write(&a, "alpha");
    #[cfg(unix)]
    fs::set_permissions(&a, fs::Permissions::from_mode(0o640)).unwrap();
    #[cfg(windows)]
    test_read_only(&a, true);
    set_mtime(&a, 3600);
    let outcome = copy(
        std::slice::from_ref(&a),
        &f.dst,
        CopyOptions::default(),
        &no_questions(),
    );
    assert!(outcome.complete);
    let b = f.dst.join("a.txt");
    assert_eq!(read(&b), "alpha");
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(&b).unwrap().permissions().mode() & 0o777,
        0o640
    );
    #[cfg(windows)]
    assert!(fs::metadata(&b).unwrap().permissions().readonly());
    assert_eq!(mtime(&b), mtime(&a));
    assert_eq!(read(&a), "alpha", "copy keeps the source");
}

#[test]
fn copies_a_tree_and_symlinks_as_links_when_not_following() {
    let f = fixture();
    let dir = f.src.join("dir");
    write(&dir.join("sub/inner.txt"), "inner");
    write(&dir.join("top.txt"), "top");
    symlink("top.txt", dir.join("link")).unwrap();
    symlink("missing", dir.join("dangling")).unwrap();
    set_mtime(&dir.join("sub"), 7200);
    let options = CopyOptions {
        symlinks: Symlinks::DontFollow,
        ..CopyOptions::default()
    };
    assert!(copy(std::slice::from_ref(&dir), &f.dst, options, &no_questions()).complete);
    let out = f.dst.join("dir");
    assert_eq!(read(&out.join("sub/inner.txt")), "inner");
    assert_eq!(
        fs::read_link(out.join("link")).unwrap(),
        Path::new("top.txt")
    );
    assert_eq!(
        fs::read_link(out.join("dangling")).unwrap(),
        Path::new("missing")
    );
    // Directory times are set after their contents.
    assert_eq!(mtime(&out.join("sub")), mtime(&dir.join("sub")));
}

#[test]
fn following_a_link_copies_its_target_under_the_link_name() {
    let f = fixture();
    write(&f.src.join("real/file.txt"), "real");
    symlink(f.src.join("real"), f.src.join("to-dir")).unwrap();
    symlink("missing", f.src.join("dangling")).unwrap();
    let options = CopyOptions {
        symlinks: Symlinks::Follow,
        ..CopyOptions::default()
    };
    let sources = [f.src.join("to-dir"), f.src.join("dangling")];
    assert!(copy(&sources, &f.dst, options, &no_questions()).complete);
    let copied = f.dst.join("to-dir");
    assert!(fs::symlink_metadata(&copied).unwrap().is_dir());
    assert_eq!(read(&copied.join("file.txt")), "real");
    // A dangling link cannot be followed: it is copied as a link.
    assert!(
        fs::symlink_metadata(f.dst.join("dangling"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn link_to_an_enclosing_directory_is_not_followed() {
    let f = fixture();
    let dir = f.src.join("dir");
    write(&dir.join("x.txt"), "x");
    symlink("..", dir.join("up")).unwrap();
    let options = CopyOptions {
        symlinks: Symlinks::Follow,
        ..CopyOptions::default()
    };
    assert!(copy(&[dir], &f.dst, options, &no_questions()).complete);
    assert!(
        fs::symlink_metadata(f.dst.join("dir/up"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn asks_to_follow_links_and_all_stops_asking() {
    let f = fixture();
    write(&f.src.join("t1"), "1");
    write(&f.src.join("t2"), "2");
    symlink("t1", f.src.join("l1")).unwrap();
    symlink("t2", f.src.join("l2")).unwrap();
    let script = Script::new([Answer::from(Choice::All)]);
    let sources = [f.src.join("l1"), f.src.join("l2")];
    copy(&sources, &f.dst, CopyOptions::default(), &script);
    assert_eq!(script.asked().len(), 1);
    assert!(fs::symlink_metadata(f.dst.join("l2")).unwrap().is_file());
    assert_eq!(read(&f.dst.join("l2")), "2");
}

#[test]
fn existing_file_skip_overwrite_and_all() {
    let f = fixture();
    for name in ["a", "b", "c"] {
        write(&f.src.join(name), &format!("new {name}"));
        write(&f.dst.join(name), "old");
    }
    let sources: Vec<_> = ["a", "b", "c"].iter().map(|n| f.src.join(n)).collect();
    // a: skip; b: overwrite all → c is overwritten without asking.
    let script = Script::new([Choice::Skip.into(), Choice::OverwriteAll.into()]);
    let outcome = copy(&sources, &f.dst, CopyOptions::default(), &script);
    assert!(
        !outcome.complete,
        "a skipped item makes the outcome incomplete"
    );
    assert_eq!(script.asked().len(), 2);
    assert!(matches!(script.asked()[0], QuestionKind::FileExists { .. }));
    assert_eq!(read(&f.dst.join("a")), "old");
    assert_eq!(read(&f.dst.join("b")), "new b");
    assert_eq!(read(&f.dst.join("c")), "new c");
}

#[test]
fn overwrite_older_smaller_larger() {
    let f = fixture();
    // older: source newer than target → overwrite; target newer → keep.
    write(&f.src.join("n"), "src");
    write(&f.dst.join("n"), "dst");
    set_mtime(&f.dst.join("n"), 100);
    write(&f.src.join("o"), "src");
    write(&f.dst.join("o"), "dst");
    set_mtime(&f.src.join("o"), 100);
    let options = CopyOptions {
        file_exists: FileExists::OverwriteOlder,
        ..CopyOptions::default()
    };
    let outcome = copy(
        &[f.src.join("n"), f.src.join("o")],
        &f.dst,
        options,
        &no_questions(),
    );
    assert!(!outcome.complete);
    assert_eq!(read(&f.dst.join("n")), "src");
    assert_eq!(read(&f.dst.join("o")), "dst");

    write(&f.src.join("s"), "longer");
    write(&f.dst.join("s"), "short");
    let smaller = CopyOptions {
        file_exists: FileExists::OverwriteSmaller,
        ..CopyOptions::default()
    };
    copy(&[f.src.join("s")], &f.dst, smaller, &no_questions());
    assert_eq!(read(&f.dst.join("s")), "longer");

    write(&f.src.join("l"), "longer");
    write(&f.dst.join("l"), "short");
    let larger = CopyOptions {
        file_exists: FileExists::OverwriteLarger,
        ..CopyOptions::default()
    };
    copy(&[f.src.join("l")], &f.dst, larger, &no_questions());
    assert_eq!(read(&f.dst.join("l")), "short");
}

#[test]
fn auto_rename_source_and_target() {
    let f = fixture();
    write(&f.src.join("a.txt"), "new");
    write(&f.dst.join("a.txt"), "old");
    let script = Script::new([Choice::AutoRenameSource.into()]);
    copy(
        &[f.src.join("a.txt")],
        &f.dst,
        CopyOptions::default(),
        &script,
    );
    assert_eq!(read(&f.dst.join("a.txt")), "old");
    assert_eq!(read(&f.dst.join("Copy (1) a.txt")), "new");

    let g = fixture();
    write(&g.src.join("a.txt"), "new");
    write(&g.dst.join("a.txt"), "old");
    let options = CopyOptions {
        file_exists: FileExists::AutoRenameTarget,
        duplicate_rename: DuplicateRename::LikeWindows7,
        ..CopyOptions::default()
    };
    copy(&[g.src.join("a.txt")], &g.dst, options, &no_questions());
    assert_eq!(read(&g.dst.join("a.txt")), "new");
    assert_eq!(read(&g.dst.join("a (2).txt")), "old");
}

#[test]
fn rename_source_with_a_typed_name_and_reask_on_a_path() {
    let f = fixture();
    write(&f.src.join("a.txt"), "new");
    write(&f.dst.join("a.txt"), "old");
    let script = Script::new([
        Answer {
            choice: Choice::RenameSource,
            new_name: Some("../escape.txt".into()),
        },
        Answer {
            choice: Choice::RenameSource,
            new_name: Some("b.txt".into()),
        },
    ]);
    copy(
        &[f.src.join("a.txt")],
        &f.dst,
        CopyOptions::default(),
        &script,
    );
    assert_eq!(script.asked().len(), 2, "a path is not a name: ask again");
    assert_eq!(read(&f.dst.join("b.txt")), "new");
    assert_eq!(read(&f.dst.join("a.txt")), "old");
}

#[test]
fn existing_directory_merge_and_skip() {
    let f = fixture();
    write(&f.src.join("d/new.txt"), "new");
    write(&f.dst.join("d/old.txt"), "old");
    write(&f.src.join("e/new.txt"), "new");
    fs::create_dir(f.dst.join("e")).unwrap();
    let script = Script::new([Choice::CopyInto.into(), Choice::Skip.into()]);
    let outcome = copy(
        &[f.src.join("d"), f.src.join("e")],
        &f.dst,
        CopyOptions::default(),
        &script,
    );
    assert!(!outcome.complete);
    assert_eq!(read(&f.dst.join("d/new.txt")), "new");
    assert_eq!(read(&f.dst.join("d/old.txt")), "old");
    assert!(!f.dst.join("e/new.txt").exists());
}

#[test]
fn a_file_onto_a_directory_can_only_be_skipped() {
    let f = fixture();
    write(&f.src.join("x"), "file");
    fs::create_dir(f.dst.join("x")).unwrap();
    let options = CopyOptions {
        dir_exists: DirExists::CopyInto,
        ..CopyOptions::default()
    };
    let script = Script::new([Choice::Skip.into()]);
    copy(&[f.src.join("x")], &f.dst, options, &script);
    match &script.asked()[..] {
        [QuestionKind::DirExists { can_merge, .. }] => assert!(!can_merge),
        other => panic!("{other:?}"),
    }
    assert!(f.dst.join("x").is_dir());
}

#[test]
fn copy_onto_itself_asks_or_auto_renames() {
    let f = fixture();
    let a = f.src.join("a.txt");
    write(&a, "a");
    let script = Script::new([Choice::Skip.into()]);
    let outcome = copy(
        std::slice::from_ref(&a),
        &f.src,
        CopyOptions::default(),
        &script,
    );
    assert!(!outcome.complete);
    assert!(matches!(
        script.asked()[..],
        [QuestionKind::SameFile { .. }]
    ));

    let options = CopyOptions {
        auto_rename_itself: true,
        ..CopyOptions::default()
    };
    copy(&[a], &f.src, options, &no_questions());
    assert_eq!(read(&f.src.join("Copy (1) a.txt")), "a");
}

#[test]
fn copy_under_a_new_name() {
    let f = fixture();
    write(&f.src.join("d/x.txt"), "x");
    run_with(
        Mode::Copy,
        &[f.src.join("d")],
        Destination::As(f.dst.join("renamed")),
        CopyOptions::default(),
        &no_questions(),
    )
    .unwrap();
    assert_eq!(read(&f.dst.join("renamed/x.txt")), "x");
}

#[test]
fn a_copy_into_its_own_subdirectory_does_not_recurse() {
    let f = fixture();
    write(&f.src.join("d/x.txt"), "x");
    fs::create_dir(f.src.join("d/sub")).unwrap();
    copy(
        &[f.src.join("d")],
        &f.src.join("d/sub"),
        CopyOptions::default(),
        &no_questions(),
    );
    assert_eq!(read(&f.src.join("d/sub/d/x.txt")), "x");
    assert!(!f.src.join("d/sub/d/sub/d").exists());
}

#[cfg(unix)]
#[test]
fn special_files_are_skipped_after_asking() {
    let f = fixture();
    let fifo = f.src.join("fifo");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(status.success());
    let script = Script::new([Choice::Skip.into()]);
    let outcome = copy(&[fifo], &f.dst, CopyOptions::default(), &script);
    assert!(!outcome.complete);
    assert!(matches!(
        script.asked()[..],
        [QuestionKind::SpecialFile { .. }]
    ));
    assert!(!f.dst.join("fifo").exists());
}

#[test]
fn move_on_one_volume_renames_whole_trees() {
    let f = fixture();
    write(&f.src.join("d/sub/x.txt"), "x");
    write(&f.src.join("a.txt"), "a");
    let outcome = run_with(
        Mode::Move,
        &[f.src.join("d"), f.src.join("a.txt")],
        Destination::Into(f.dst.clone()),
        CopyOptions::default(),
        &no_questions(),
    )
    .unwrap();
    assert!(outcome.complete);
    assert_eq!(read(&f.dst.join("d/sub/x.txt")), "x");
    assert_eq!(read(&f.dst.join("a.txt")), "a");
    assert!(!f.src.join("d").exists());
    assert!(!f.src.join("a.txt").exists());
}

#[test]
fn rename_in_place() {
    let f = fixture();
    write(&f.src.join("old.txt"), "x");
    run_with(
        Mode::Move,
        &[f.src.join("old.txt")],
        Destination::As(f.src.join("new.txt")),
        CopyOptions::default(),
        &no_questions(),
    )
    .unwrap();
    assert_eq!(read(&f.src.join("new.txt")), "x");
    assert!(!f.src.join("old.txt").exists());
}

#[test]
fn move_merges_into_an_existing_directory_and_removes_the_source() {
    let f = fixture();
    write(&f.src.join("d/new.txt"), "new");
    write(&f.src.join("d/both.txt"), "new");
    write(&f.dst.join("d/both.txt"), "old");
    let ro = f.dst.join("d/both.txt");
    test_read_only(&ro, true);
    let options = CopyOptions {
        dir_exists: DirExists::CopyInto,
        file_exists: FileExists::Overwrite,
        ..CopyOptions::default()
    };
    let outcome = run_with(
        Mode::Move,
        &[f.src.join("d")],
        Destination::Into(f.dst.clone()),
        options,
        &no_questions(),
    )
    .unwrap();
    assert!(outcome.complete);
    assert_eq!(read(&f.dst.join("d/new.txt")), "new");
    assert_eq!(read(&f.dst.join("d/both.txt")), "new");
    assert!(!f.src.join("d").exists());
}

#[test]
fn move_keeps_a_source_directory_with_skipped_files() {
    let f = fixture();
    write(&f.src.join("d/a.txt"), "new");
    write(&f.dst.join("d/a.txt"), "old");
    let options = CopyOptions {
        dir_exists: DirExists::CopyInto,
        file_exists: FileExists::Skip,
        ..CopyOptions::default()
    };
    let outcome = run_with(
        Mode::Move,
        &[f.src.join("d")],
        Destination::Into(f.dst.clone()),
        options,
        &no_questions(),
    )
    .unwrap();
    assert!(!outcome.complete);
    assert_eq!(read(&f.src.join("d/a.txt")), "new");
    assert_eq!(read(&f.dst.join("d/a.txt")), "old");
}

#[test]
fn move_across_volumes_copies_and_deletes() {
    let f = fixture();
    let place = if cfg!(windows) { "D:\\" } else { "/dev/shm" };
    let Ok(other) = tempfile::tempdir_in(place) else {
        eprintln!("no {place}: skipped");
        return;
    };
    if same_volume(&f.src, other.path()) {
        eprintln!("{place} is on the same volume: skipped");
        return;
    }
    write(&f.src.join("d/sub/x.txt"), "x");
    symlink("sub/x.txt", f.src.join("d/link")).unwrap();
    set_mtime(&f.src.join("d/sub/x.txt"), 500);
    let before = mtime(&f.src.join("d/sub/x.txt"));
    let outcome = run_with(
        Mode::Move,
        &[f.src.join("d")],
        Destination::Into(other.path().to_owned()),
        CopyOptions::default(),
        &no_questions(),
    )
    .unwrap();
    assert!(outcome.complete);
    let out = other.path().join("d");
    assert_eq!(read(&out.join("sub/x.txt")), "x");
    assert_eq!(mtime(&out.join("sub/x.txt")), before);
    assert_eq!(
        fs::read_link(out.join("link")).unwrap(),
        Path::new("sub/x.txt")
    );
    assert!(!f.src.join("d").exists());
}

#[test]
fn cancel_while_copying_removes_the_partial_file() {
    let f = fixture();
    let big = f.src.join("big.bin");
    fs::write(&big, vec![7u8; 1 << 20]).unwrap();
    let options = CopyOptions {
        buffer_size: 4096,
        ..CopyOptions::default()
    };
    let mut operation = CopyOperation::new(
        Mode::Copy,
        vec![big],
        Destination::Into(f.dst.clone()),
        options,
    );
    let target = f.dst.join("big.bin");
    // The events arrive on the copying thread, so that pausing in one stops
    // the copy at its next block, however fast the disk is.
    let control = Control::new();
    let (paused, is_paused) = std::sync::mpsc::channel();
    let events = {
        let control = control.clone();
        move |event| match event {
            OperationEvent::Progress(p) if p.current_done_bytes > 0 => control.pause(),
            // Else the next report could be too soon to be sent.
            OperationEvent::Progress(_) => std::thread::sleep(PROGRESS_INTERVAL),
            OperationEvent::State(OperationState::Paused) => paused.send(()).unwrap(),
            _ => {}
        }
    };
    let copying = std::thread::spawn({
        let control = control.clone();
        move || {
            let asker = |q: &Question| panic!("unexpected question: {q:?}");
            let mut ctx = OpContext::new(control, Box::new(asker), Some(Box::new(events)));
            operation.run(&mut ctx)
        }
    });
    is_paused.recv_timeout(Duration::from_secs(30)).unwrap();
    let partial = fs::metadata(&target).unwrap().len();
    assert!(
        (1..1 << 20).contains(&partial),
        "{partial} bytes while paused"
    );
    control.cancel();
    assert!(matches!(copying.join().unwrap(), Err(OpError::Aborted)));
    assert!(!target.exists());
}

#[test]
fn progress_totals() {
    let f = fixture();
    write(&f.src.join("d/a"), "12345");
    write(&f.src.join("d/b"), "123");
    let operation = CopyOperation::new(
        Mode::Copy,
        vec![f.src.join("d")],
        Destination::Into(f.dst.clone()),
        CopyOptions::default(),
    );
    let handle = dc_core::spawn_operation(
        "copy-test",
        Box::new(operation),
        Box::new(|q: &Question| panic!("unexpected question: {q:?}")),
    )
    .unwrap();
    let mut last = None;
    let mut finished = None;
    for event in handle.events.iter() {
        match event {
            dc_core::OperationEvent::Progress(p) => last = Some(p),
            dc_core::OperationEvent::Finished(r) => finished = Some(r),
            _ => {}
        }
    }
    assert!(finished.unwrap().unwrap().complete);
    let last = last.unwrap();
    assert_eq!((last.total_files, last.done_files), (2, 2));
    assert_eq!((last.total_bytes, last.done_bytes), (8, 8));
}

#[test]
fn comments_follow_the_selected_items() {
    use crate::descript::{DESCRIPT_ION, read_comment, write_comment};
    let f = fixture();
    write(&f.src.join("a.txt"), "a");
    write(&f.src.join("dir/in.txt"), "in");
    write(&f.src.join("skip.txt"), "new");
    write(&f.dst.join("skip.txt"), "old");
    write_comment(&f.src, "a.txt", "file a").unwrap();
    write_comment(&f.src, "dir", "the dir").unwrap();
    write_comment(&f.src, "skip.txt", "not copied").unwrap();
    write_comment(&f.src.join("dir"), "in.txt", "nested").unwrap();
    let options = CopyOptions {
        process_comments: true,
        file_exists: FileExists::Skip,
        ..CopyOptions::default()
    };
    let sources = ["a.txt", "dir", "skip.txt", DESCRIPT_ION].map(|n| f.src.join(n));
    let outcome = copy(&sources, &f.dst, options.clone(), &no_questions());
    assert!(!outcome.complete);
    let comment = |dir: &Path, name| read_comment(dir, name).unwrap();
    assert_eq!(comment(&f.dst, "a.txt").as_deref(), Some("file a"));
    assert_eq!(comment(&f.dst, "dir").as_deref(), Some("the dir"));
    assert_eq!(comment(&f.dst, "skip.txt"), None, "skipped items keep none");
    assert_eq!(
        comment(&f.dst.join("dir"), "in.txt").as_deref(),
        Some("nested")
    );
    assert_eq!(comment(&f.src, "a.txt").as_deref(), Some("file a"));

    // A move takes the comment along, under the new name.
    let moved = run_with(
        Mode::Move,
        &[f.src.join("a.txt")],
        Destination::As(f.dst.join("b.txt")),
        options.clone(),
        &no_questions(),
    )
    .unwrap();
    assert!(moved.complete);
    assert_eq!(comment(&f.dst, "b.txt").as_deref(), Some("file a"));
    assert_eq!(comment(&f.src, "a.txt"), None);

    // Off: nothing happens to comments.
    write(&f.src.join("c.txt"), "c");
    write_comment(&f.src, "c.txt", "stays").unwrap();
    copy(
        &[f.src.join("c.txt")],
        &f.dst,
        CopyOptions::default(),
        &no_questions(),
    );
    assert_eq!(comment(&f.dst, "c.txt"), None);
}

#[test]
fn unreadable_comment_files_are_copied_as_files() {
    use crate::descript::DESCRIPT_ION;
    let f = fixture();
    write(&f.src.join("a.txt"), "a");
    let legacy = b"a.txt caf\xe9\n";
    fs::write(f.src.join(DESCRIPT_ION), legacy).unwrap();
    let options = CopyOptions {
        process_comments: true,
        ..CopyOptions::default()
    };
    let sources = ["a.txt", DESCRIPT_ION].map(|n| f.src.join(n));
    assert!(copy(&sources, &f.dst, options, &no_questions()).complete);
    assert_eq!(fs::read(f.dst.join(DESCRIPT_ION)).unwrap(), legacy);
}

#[test]
fn verified_copies() {
    let f = fixture();
    let big: Vec<u8> = (0..700_000u32).map(|i| (i % 253) as u8).collect();
    fs::write(f.src.join("big"), &big).unwrap();
    fs::write(f.src.join("empty"), "").unwrap();
    let options = CopyOptions {
        verify: true,
        buffer_size: 4096,
        ..CopyOptions::default()
    };
    let sources = [f.src.join("big"), f.src.join("empty")];
    assert!(copy(&sources, &f.dst, options, &no_questions()).complete);
    assert_eq!(fs::read(f.dst.join("big")).unwrap(), big);
    assert!(f.dst.join("empty").exists());
}

/// A file with a hole, larger than any disk here has room for.
#[test]
fn no_room_asks() {
    let f = fixture();
    let huge = f.src.join("huge");
    let Some(free) = crate::props::free_space(&f.dst) else {
        return;
    };
    let file = File::create(&huge).unwrap();
    // Not every file system takes such a size.
    if file.set_len(free + (1 << 40)).is_err() {
        return;
    }
    fs::write(f.src.join("small"), "x").unwrap();
    let script = Script::new([Choice::Skip.into()]);
    let sources = [huge.clone(), f.src.join("small")];
    let outcome = copy(&sources, &f.dst, CopyOptions::default(), &script);
    assert!(!outcome.complete);
    assert!(matches!(
        &script.asked()[..],
        [QuestionKind::NoFreeSpace { needed, .. }] if *needed > free
    ));
    assert!(!f.dst.join("huge").exists() && f.dst.join("small").exists());
}

#[test]
fn the_log_has_every_file_that_arrived() {
    use dc_core::journal::What;
    let tmp = TempDir::new().unwrap();
    let (from, to) = (tmp.path().join("from"), tmp.path().join("to"));
    fs::create_dir_all(from.join("d")).unwrap();
    fs::create_dir(&to).unwrap();
    fs::write(from.join("d/a"), "a").unwrap();
    fs::write(from.join("d/closed"), "b").unwrap();
    fs::write(from.join("b"), "new").unwrap();
    fs::write(to.join("b"), "old").unwrap();
    #[cfg(unix)]
    fs::set_permissions(from.join("d/closed"), fs::Permissions::from_mode(0o0)).unwrap();
    let records = Arc::new(Mutex::new(Vec::new()));
    let sink = records.clone();
    let mut ctx = OpContext::new(
        Control::new(),
        Box::new(|_: &Question| Answer::from(Choice::Skip)),
        None,
    )
    .with_journal(Arc::new(move |record: dc_core::journal::Record| {
        sink.lock().unwrap().push(record.what);
    }));
    let sources = vec![from.join("b"), from.join("d")];
    let into = Destination::Into(to.clone());
    CopyOperation::new(Mode::Copy, sources, into, CopyOptions::default())
        .run(&mut ctx)
        .unwrap();
    let done = |action, path: PathBuf, to: Option<PathBuf>| What::Done { action, path, to };
    let records = records.lock().unwrap();
    // `b` was skipped, so it is not there.
    assert_eq!(
        records[..2],
        [
            done(Action::MakeDir, to.join("d"), None),
            done(Action::Copy, from.join("d/a"), Some(to.join("d/a"))),
        ]
    );
    // Root reads everything.
    if records.len() == 3 && !matches!(records[2], What::Done { .. }) {
        assert!(
            matches!(&records[2], What::Failed { action: "copy", path, .. } if *path == from.join("d/closed"))
        );
    }
}

/// `CorrectLinks`: links that leave the copied tree still find their files,
/// and those within it find the copies.
#[test]
fn corrected_links() {
    let f = fixture();
    let dir = f.src.join("dir");
    write(&f.src.join("outside.txt"), "outside");
    write(&dir.join("inside.txt"), "original");
    fs::create_dir(dir.join("sub")).unwrap();
    symlink("../../outside.txt", dir.join("sub/out")).unwrap();
    symlink("../inside.txt", dir.join("sub/in")).unwrap();
    symlink(f.src.join("outside.txt"), dir.join("absolute")).unwrap();
    symlink("outside.txt", f.src.join("single")).unwrap();
    let to = f.dst.join("deep/er");
    fs::create_dir_all(&to).unwrap();
    let sources = [dir.clone(), f.src.join("single")];
    let options = |correct_links| CopyOptions {
        symlinks: Symlinks::DontFollow,
        correct_links,
        ..CopyOptions::default()
    };

    copy(&sources, &f.dst, options(false), &no_questions());
    let text = |path: &Path| fs::read_link(path).unwrap();
    assert_eq!(text(&f.dst.join("single")), Path::new("outside.txt"));

    copy(&sources, &to, options(true), &no_questions());
    fs::write(to.join("dir/inside.txt"), "copy").unwrap();
    assert_eq!(read(&to.join("single")), "outside");
    assert_eq!(read(&to.join("dir/sub/out")), "outside");
    assert!(text(&to.join("dir/sub/out")).is_relative());
    assert_eq!(read(&to.join("dir/sub/in")), "copy");
    assert_eq!(text(&to.join("dir/absolute")), f.src.join("outside.txt"));
}

/// Folders reached through links: `..` counts from where they really are.
#[test]
fn corrected_links_through_linked_folders() {
    let f = fixture();
    write(&f.src.join("file"), "found");
    fs::create_dir(f.src.join("sub")).unwrap();
    symlink("../file", f.src.join("sub/link")).unwrap();
    fs::create_dir_all(f.dst.join("a/b")).unwrap();
    symlink(f.dst.join("a/b"), f.src.join("there")).unwrap();
    let options = CopyOptions {
        symlinks: Symlinks::DontFollow,
        correct_links: true,
        ..CopyOptions::default()
    };
    let there = f.src.join("there");
    copy(&[f.src.join("sub/link")], &there, options, &no_questions());
    assert_eq!(read(&there.join("link")), "found");
}

#[cfg(target_os = "linux")]
#[test]
fn reserving_leaves_the_length() {
    let f = fixture();
    let file = File::create(f.dst.join("new")).unwrap();
    crate::props::reserve_space(&file, 1 << 20).unwrap();
    assert_eq!(file.metadata().unwrap().len(), 0);
}

/// `SetPropertyError`. Needs a disk that takes a bigger attribute than the
/// target's, such as memory and ext4; elsewhere there is nothing to test.
#[cfg(target_os = "linux")]
#[test]
fn properties_that_cannot_be_set() {
    let f = fixture();
    let Ok(shm) = tempfile::tempdir_in("/dev/shm") else {
        return;
    };
    let names = ["a", "b"].map(|name| shm.path().join(name));
    for path in &names {
        fs::write(path, "text").unwrap();
        if xattr::set(path, "user.big", &[7; 30_000]).is_err() {
            return;
        }
    }
    let options = |property_errors| CopyOptions {
        property_errors,
        file_exists: FileExists::Overwrite,
        ..CopyOptions::default()
    };
    let script = Script::new([Choice::Skip.into(), Choice::Skip.into()]);
    copy(&names, &f.dst, options(PropertyErrors::Ask), &script);
    if script.asked().is_empty() {
        return;
    }
    assert_eq!(script.asked().len(), 2);
    for silent in [PropertyErrors::DontSet, PropertyErrors::Ignore] {
        assert!(copy(&names, &f.dst, options(silent), &no_questions()).complete);
    }
}

#[test]
fn appends_and_resumes() {
    let f = fixture();
    let (from, to) = (f.src.join("a"), f.dst.join("a"));
    let run = |mode, choice: Choice, options: CopyOptions| {
        write(&from, "0123456789");
        let script = Script::new([Answer::from(choice)]);
        let into = Destination::Into(f.dst.clone());
        let done = run_with(mode, std::slice::from_ref(&from), into, options, &script);
        let asked = script.asked.lock().unwrap().clone();
        (done.unwrap().complete, asked)
    };
    let verify = || CopyOptions {
        verify: true,
        reserve_space: true,
        ..CopyOptions::default()
    };
    write(&to, "abcd");
    assert!(run(Mode::Copy, Choice::Append, verify()).0);
    assert_eq!(read(&to), "abcd0123456789");
    write(&to, "0123");
    assert!(run(Mode::Copy, Choice::Resume, verify()).0);
    assert_eq!(read(&to), "0123456789");
    // Moving adds too, and then deletes the original.
    write(&to, "ab");
    assert!(run(Mode::Move, Choice::Append, CopyOptions::default()).0);
    assert_eq!(read(&to), "ab0123456789");
    assert!(!from.exists());
    // Only a shorter file can be a beginning.
    let (done, asked) = run(Mode::Copy, Choice::Resume, CopyOptions::default());
    assert!(!done);
    assert!(asked[0].choices.contains(&Choice::Append));
    assert!(!asked[0].choices.contains(&Choice::Resume));
    assert_eq!(read(&to), "ab0123456789");
    // Nothing is written through a link.
    fs::remove_file(&to).unwrap();
    symlink("other", &to).unwrap();
    let (_, asked) = run(Mode::Copy, Choice::Skip, CopyOptions::default());
    assert!(!asked[0].choices.contains(&Choice::Append));
}

#[test]
fn a_failed_append_changes_nothing() {
    let f = fixture();
    let (from, to) = (f.src.join("a"), f.dst.join("a"));
    write(&from, &"x".repeat(1_000_000));
    write(&to, "abcd");
    let control = Control::new();
    let stop = control.clone();
    let events = Box::new(move |event: OperationEvent| {
        match event {
            OperationEvent::Progress(p) if p.current_done_bytes > 0 => stop.cancel(),
            // Else the next report could be too soon to be sent.
            OperationEvent::Progress(_) => std::thread::sleep(PROGRESS_INTERVAL),
            _ => {}
        }
    });
    let asker = Box::new(|_: &Question| Answer::from(Choice::Append));
    let options = CopyOptions {
        buffer_size: 4096,
        ..CopyOptions::default()
    };
    let into = Destination::Into(f.dst.clone());
    let mut op = CopyOperation::new(Mode::Copy, vec![from], into, options);
    let result = op.run(&mut OpContext::new(control, asker, Some(events)));
    assert!(matches!(result, Err(OpError::Aborted)));
    assert_eq!(read(&to), "abcd");
}

/// Another case of the same name is the same file, and stays one.
#[cfg(windows)]
#[test]
fn names_that_differ_in_case() {
    let f = fixture();
    let file = f.src.join("a.txt");
    write(&file, "text");
    let script = Script::new([Choice::Skip.into()]);
    let to = |name: &str| Destination::As(f.src.join(name));
    let sources = std::slice::from_ref(&file);
    let done = run_with(
        Mode::Copy,
        sources,
        to("A.TXT"),
        CopyOptions::default(),
        &script,
    );
    assert!(!done.unwrap().complete);
    assert!(matches!(
        script.asked()[..],
        [QuestionKind::SameFile { .. }]
    ));
    assert_eq!(read(&file), "text");
}

/// Paths of more than 260 characters, and a target that is hidden.
#[cfg(windows)]
#[test]
fn long_paths_and_hidden_targets() {
    let f = fixture();
    let deep: PathBuf = std::iter::repeat_n("a folder with a long name", 14).collect();
    write(&f.src.join("d").join(&deep).join("x.txt"), "x");
    write(&f.src.join("h"), "new");
    write(&f.dst.join("h"), "old");
    crate::windows::set_attributes(&f.dst.join("h"), 0x7).unwrap();
    let options = CopyOptions {
        file_exists: FileExists::Overwrite,
        ..CopyOptions::default()
    };
    let sources = [f.src.join("d"), f.src.join("h")];
    assert!(copy(&sources, &f.dst, options, &no_questions()).complete);
    let copied = f.dst.join("d").join(&deep).join("x.txt");
    assert!(copied.as_os_str().len() > 260);
    assert_eq!(read(&copied), "x");
    assert_eq!(read(&f.dst.join("h")), "new");
}
