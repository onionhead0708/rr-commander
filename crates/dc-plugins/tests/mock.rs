// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The plugin host against the mock plugins in `examples/mock_wcx`.

mod common;
#[path = "../examples/mock_wcx/script.rs"]
#[allow(dead_code)]
mod script;

use std::{
    fs,
    io::{BufRead as _, BufReader, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use common::*;
use dc_core::{
    Control,
    ask::{Choice, QuestionKind},
    operation::{OpError, Operation},
    options::FileExists,
    source::{Capabilities, FileSource, SourceError},
};
use dc_plugins::{
    PluginError, PluginPrompts, WcxExtractOperation, WcxFileSource, WcxPlugin, WcxTestOperation,
    abi, extract_entry, prompts,
};
use dc_vfs_archive::ExtractOptions;
use script::{Act, Entry, Script};
use tempfile::TempDir;

/// A directory with an archive, an empty `out` and a `config`.
struct Setup {
    dir: TempDir,
    plugin: WcxPlugin,
}

impl Setup {
    fn new(library: PathBuf, script: &Script) -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("out")).unwrap();
        fs::create_dir(dir.path().join("config")).unwrap();
        let plugin = plugin(library, &dir.path().join("config"));
        let setup = Self { dir, plugin };
        setup.write(script);
        setup
    }

    fn ansi(entries: Vec<Entry>) -> Self {
        Self::new(ansi_plugin(), &script(entries))
    }

    fn wide(entries: Vec<Entry>) -> Self {
        Self::new(wide_plugin(), &script(entries))
    }

    fn write(&self, script: &Script) {
        fs::write(self.archive(), serde_json::to_vec(script).unwrap()).unwrap();
    }

    fn archive(&self) -> PathBuf {
        self.dir.path().join("archive.mock")
    }

    fn out(&self, name: &str) -> PathBuf {
        self.dir.path().join("out").join(name)
    }

    fn text(&self, name: &str) -> String {
        fs::read_to_string(self.out(name)).unwrap()
    }

    fn source(&self) -> WcxFileSource {
        WcxFileSource::open(self.plugin.clone(), &self.archive()).unwrap()
    }

    fn extract(&self, items: &[&str], file_exists: FileExists) -> WcxExtractOperation {
        WcxExtractOperation::new(
            self.plugin.clone(),
            self.archive(),
            "",
            items.iter().map(|&i| i.to_owned()).collect(),
            self.dir.path().join("out"),
            ExtractOptions {
                file_exists,
                ..ExtractOptions::default()
            },
        )
    }

    fn extract_all(&self) -> WcxExtractOperation {
        self.extract(&[], FileExists::Ask)
    }

    fn test(&self) -> WcxTestOperation {
        WcxTestOperation::new(self.plugin.clone(), vec![self.archive()])
    }
}

fn script(entries: Vec<Entry>) -> Script {
    Script {
        entries,
        ..Script::default()
    }
}

fn file(name: &str, data: &str) -> Entry {
    Entry {
        name: name.into(),
        data: data.into(),
        attr: 0o100644,
        ..Entry::default()
    }
}

fn act(name: &str, act: Act) -> Entry {
    Entry {
        act,
        ..file(name, "some data")
    }
}

/// Cancels `control` after a while.
fn cancel_soon(control: &Control) -> thread::JoinHandle<()> {
    let control = control.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(400));
        control.cancel();
    })
}

fn no_answer() -> Box<dyn dc_core::ask::Asker> {
    Box::new(|q: &dc_core::ask::Question| -> dc_core::ask::Answer { panic!("{q:?}") })
}

fn io_error(result: Result<impl std::fmt::Debug, OpError>) -> std::io::Error {
    match result {
        Err(OpError::Io { source, .. }) => source,
        other => panic!("{other:?}"),
    }
}

#[test]
fn lists_both_kinds_of_plugins() {
    for library in [ansi_plugin(), wide_plugin()] {
        let setup = Setup::new(
            library,
            &script(vec![
                Entry {
                    time: 1_700_000_000,
                    ..file("a/b/one.txt", "12345")
                },
                Entry {
                    size: Some(-1),
                    ..file("unknown", "x")
                },
                Entry {
                    name: b"empty/".to_vec(),
                    ..Entry::default()
                },
                file("../../evil", "x"),
                file("größe.txt", "x"),
            ]),
        );
        let source = setup.source();
        assert_eq!(
            source.capabilities(),
            Capabilities::LIST | Capabilities::COPY_OUT
        );
        let index = source.index().unwrap();
        let mut paths: Vec<_> = index.items().iter().map(|i| &*i.path).collect();
        paths.sort_unstable();
        assert_eq!(
            paths,
            ["a", "a/b", "a/b/one.txt", "empty", "größe.txt", "unknown"]
        );
        let one = &index.get("a/b/one.txt").unwrap().entry;
        assert_eq!(one.size, 5);
        assert_eq!(one.modified, Some(at(1_700_000_000)));
        let mode = if cfg!(windows) { None } else { Some(0o100644) };
        assert_eq!(one.mode, mode);
        assert_eq!(index.get("unknown").unwrap().entry.size, 0);
        assert_eq!(index.get("unknown").unwrap().entry.modified, None);
        assert!(index.is_dir("a/b") && index.is_dir("empty"));
        // As a file source, in batches.
        let batches: Vec<_> = source
            .list(Path::new("/"), 2)
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(batches.len(), 2);
        assert_eq!(batches.iter().flatten().count(), 4);
        assert!(source.list(Path::new("/nope"), 2).is_err());
    }
}

#[test]
fn fine_times_in_both_layouts() {
    let fine = (1_700_000_000 + 11_644_473_600) * 10_000_000 + 1_234_567;
    let entry = |name: &str, pascal, time| Entry {
        fine_time: fine,
        pascal,
        time,
        ..file(name, "")
    };
    let setup = Setup::wide(vec![
        entry("c", false, 0),
        entry("pascal", true, 0),
        entry("both", true, 1_700_000_000),
        entry("contradiction", true, 1_000_000_000),
    ]);
    let index = setup.source().index().unwrap();
    let time = |name| index.get(name).unwrap().entry.modified.unwrap();
    let exact = at(1_700_000_000) + Duration::from_nanos(123_456_700);
    assert_eq!(time("c"), exact);
    assert_eq!(time("pascal"), exact);
    assert_eq!(time("both"), exact);
    assert_eq!(time("contradiction"), at(1_000_000_000));
}

#[test]
fn caches_until_the_archive_changes() {
    let setup = Setup::ansi(vec![file("one", "1")]);
    let source = setup.source();
    let first = source.index().unwrap();
    assert!(Arc::ptr_eq(&first, &source.index().unwrap()));
    setup.write(&script(vec![file("one", "1"), file("two", "2")]));
    assert!(source.index().unwrap().get("two").is_some());
}

#[test]
fn many_entries() {
    let entries = (0..1000)
        .map(|i| act(&format!("dir/{i}"), Act::Quiet))
        .collect();
    let setup = Setup::ansi(entries);
    assert_eq!(setup.source().index().unwrap().items().len(), 1001);
    let mut op = setup.extract(&["dir/999", "dir/5"], FileExists::Ask);
    assert!(run(&mut op).unwrap().complete);
    assert_eq!(op.extracted().len(), 2);
    assert!(setup.out("dir/999").exists() && !setup.out("dir/6").exists());
}

#[test]
fn extracts_with_times_and_modes() {
    for library in [ansi_plugin(), wide_plugin()] {
        let setup = Setup::new(
            library,
            &script(vec![
                Entry {
                    name: b"d/".to_vec(),
                    attr: 0o040755,
                    time: 1_600_000_000,
                    ..Entry::default()
                },
                Entry {
                    time: 1_700_000_000,
                    attr: 0o100750,
                    ..file("d/sub/one", "contents of one")
                },
                Entry {
                    // Windows attributes are no mode.
                    attr: 0x20,
                    ..file("two", "2")
                },
                file("../evil", "x"),
            ]),
        );
        let mut op = setup.extract_all();
        assert!(run(&mut op).unwrap().complete);
        assert_eq!(setup.text("d/sub/one"), "contents of one");
        let metadata = fs::metadata(setup.out("d/sub/one")).unwrap();
        assert_eq!(metadata.modified().unwrap(), at(1_700_000_000));
        assert_eq!(mode(setup.out("d/sub/one"), 0o750), 0o750);
        let dir = fs::metadata(setup.out("d")).unwrap();
        assert_eq!(dir.modified().unwrap(), at(1_600_000_000));
        assert_ne!(mode(setup.out("two"), 0o400) & 0o400, 0);
        assert!(!setup.dir.path().join("evil").exists());
        assert_eq!(op.selected_files().len(), 2);
        assert_eq!(op.extracted()["two"], setup.out("two"));
    }
}

#[test]
fn extracts_relative_to_the_base() {
    let setup = Setup::ansi(vec![file("a/b/c", "c"), file("a/d", "d"), file("e", "e")]);
    let mut op = WcxExtractOperation::new(
        setup.plugin.clone(),
        setup.archive(),
        "a",
        vec!["a/b".into()],
        setup.dir.path().join("out"),
        ExtractOptions::default(),
    );
    assert!(run(&mut op).unwrap().complete);
    assert_eq!(setup.text("b/c"), "c");
    assert!(!setup.out("d").exists() && !setup.out("a").exists());
}

#[test]
fn existing_files() {
    if !common::has_links() {
        return;
    }
    let setup = Setup::ansi(vec![file("one", "new one"), file("two", "new two")]);
    let outside = setup.dir.path().join("outside");
    fs::write(&outside, "untouched").unwrap();
    fs::write(setup.out("one"), "old").unwrap();
    symlink(&outside, setup.out("two")).unwrap();

    let mut op = setup.extract_all();
    let (asker, asked) = recorder(Choice::SkipAll);
    let (result, _) = run_with(&mut op, &Control::new(), asker);
    assert!(!result.unwrap().complete);
    assert_eq!(asked.lock().unwrap().len(), 1);
    assert_eq!(setup.text("one"), "old");
    assert!(op.extracted().is_empty());

    let mut op = setup.extract(&[], FileExists::AutoRenameSource);
    assert!(run(&mut op).unwrap().complete);
    assert_eq!(setup.text("one"), "old");
    assert_eq!(
        fs::read_to_string(&op.extracted()["one"]).unwrap(),
        "new one"
    );

    let (asker, _) = recorder(Choice::OverwriteAll);
    let (result, _) = run_with(&mut setup.extract_all(), &Control::new(), asker);
    assert!(result.unwrap().complete);
    assert_eq!(setup.text("one"), "new one");
    // Replaced, not written through.
    assert_eq!(setup.text("two"), "new two");
    assert_eq!(fs::read_to_string(&outside).unwrap(), "untouched");
}

#[test]
fn does_not_write_through_links() {
    if !common::has_links() {
        return;
    }
    let setup = Setup::ansi(vec![
        act("link", Act::Link("..".into())),
        file("link/evil", "x"),
        Entry {
            // Its properties must not be set on what it points to.
            attr: 0o120700,
            time: 1_000_000_000,
            ..act("passwd", Act::Link("../outside".into()))
        },
    ]);
    let outside = setup.dir.path().join("outside");
    fs::write(&outside, "x").unwrap();
    set_mode(&outside, 0o640);
    let mut op = setup.extract_all();
    let (asker, asked) = recorder(Choice::Skip);
    let (result, _) = run_with(&mut op, &Control::new(), asker);
    assert!(!result.unwrap().complete);
    assert_eq!(asked.lock().unwrap().len(), 1);
    assert!(!setup.dir.path().join("evil").exists());
    assert!(op.extracted().contains_key("link"));
    let metadata = fs::metadata(&outside).unwrap();
    assert_eq!(mode(&outside, 0o640), 0o640);
    assert_ne!(metadata.modified().unwrap(), at(1_000_000_000));

    // The same as a promise.
    let setup = Setup::ansi(vec![
        act("d/link", Act::Link("..".into())),
        file("d/link/evil", "x"),
    ]);
    let dest = setup.out("promised");
    let result = extract_entry(&setup.plugin, &setup.archive(), "d", &dest, &|| false);
    assert!(result.unwrap_err().to_string().contains("symbolic link"));
    assert!(!setup.out("evil").exists());
}

#[test]
fn error_codes() {
    let setup = Setup::ansi(vec![
        act("bad", Act::Fail(abi::E_BAD_ARCHIVE)),
        act("told", Act::Fail(abi::E_HANDLED)),
        act("nothing", Act::Nothing),
        file("good", "good"),
    ]);
    let mut op = setup.extract_all();
    let (asker, asked) = recorder(Choice::Skip);
    let (result, progress) = run_with(&mut op, &Control::new(), asker);
    assert!(!result.unwrap().complete);
    let asked = asked.lock().unwrap();
    let messages: Vec<_> = asked
        .iter()
        .map(|q| match &q.kind {
            QuestionKind::Error { message, .. } => message.as_str(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        messages,
        [
            named("CRC error in archive data (libmock_wcx_ansi.so)"),
            named("libmock_wcx_ansi.so wrote no file")
        ]
    );
    let left: Vec<_> = fs::read_dir(setup.dir.path().join("out"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["good"], "partial files are gone");
    assert_eq!(op.extracted().len(), 1);
    let last = progress.last().unwrap();
    assert_eq!((last.done_files, last.total_files), (4, 4));
    assert_eq!(last.done_bytes, last.total_bytes);

    let (asker, _) = recorder(Choice::Abort);
    let (result, _) = run_with(
        &mut setup.extract(&["bad", "good"], FileExists::Overwrite),
        &Control::new(),
        asker,
    );
    assert!(matches!(result, Err(OpError::Aborted)));
}

#[test]
fn open_and_header_errors() {
    let setup = Setup::ansi(Vec::new());
    assert!(setup.source().index().unwrap().items().is_empty());
    let error = |script: &Script| {
        setup.write(script);
        setup.source().index().unwrap_err().to_string()
    };
    let text = error(&Script {
        open: abi::E_UNKNOWN_FORMAT,
        ..Script::default()
    });
    assert!(text.contains("Archive format unknown"), "{text}");
    let text = error(&Script {
        end: Some(abi::E_BAD_DATA),
        ..Script::default()
    });
    assert!(text.contains("Data is bad"), "{text}");
    // After an entry any code is the end: the cpio plugin always ends so.
    setup.write(&Script {
        end: Some(abi::E_EREAD),
        ..script(vec![file("one", "1")])
    });
    assert_eq!(setup.source().index().unwrap().items().len(), 1);
    assert!(run(&mut setup.extract_all()).unwrap().complete);
    assert_eq!(setup.text("one"), "1");
    assert!(run(&mut setup.test()).unwrap().complete);
    // The sample plugin's way to end.
    setup.write(&Script {
        end: Some(abi::E_NO_FILES),
        ..script(vec![file("one", "1")])
    });
    assert!(run(&mut setup.test()).unwrap().complete);
}

#[test]
fn entries_in_another_order() {
    let setup = Setup::new(
        ansi_plugin(),
        &Script {
            reverse: true,
            ..script(vec![file("a", "a"), file("b", "b"), file("c", "c")])
        },
    );
    assert!(run(&mut setup.extract_all()).unwrap().complete);
    for name in ["a", "b", "c"] {
        assert_eq!(setup.text(name), name);
    }
}

/// As the plugin for 7-Zip does: nothing is there before the end.
#[test]
fn files_written_when_the_archive_is_closed() {
    let late = |entries| Script {
        late: true,
        ..script(entries)
    };
    let setup = Setup::new(
        ansi_plugin(),
        &late(vec![
            Entry {
                time: 1_700_000_000,
                ..file("d/one", "1")
            },
            act("nothing", Act::Nothing),
            file("two", "22"),
        ]),
    );
    let mut op = setup.extract_all();
    let (asker, asked) = recorder(Choice::Skip);
    let (result, progress) = run_with(&mut op, &Control::new(), asker);
    assert!(!result.unwrap().complete);
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(
        (setup.text("d/one"), setup.text("two")),
        ("1".into(), "22".into())
    );
    let time = fs::metadata(setup.out("d/one")).unwrap().modified();
    assert_eq!(time.unwrap(), at(1_700_000_000));
    assert_eq!(op.extracted().len(), 2);
    let last = progress.last().unwrap();
    assert_eq!((last.done_files, last.total_files), (3, 3));
    assert_eq!(last.done_bytes, last.total_bytes);
    // Not complete before anything is there.
    assert!(
        progress[..progress.len() / 2]
            .iter()
            .any(|p| p.done_bytes == 0)
    );

    let dest = setup.out("promised");
    extract_entry(&setup.plugin, &setup.archive(), "d", &dest, &|| false).unwrap();
    assert_eq!(setup.text("promised/one"), "1");
    let err = extract_entry(
        &setup.plugin,
        &setup.archive(),
        "nothing",
        &setup.out("x"),
        &|| false,
    );
    assert!(err.unwrap_err().to_string().contains("wrote no file"));

    // A crash at the end leaves nothing half-written.
    let setup = Setup::new(
        ansi_plugin(),
        &late(vec![file("one", "1"), act("crash", Act::Crash)]),
    );
    let text = io_error(run(&mut setup.extract_all())).to_string();
    assert!(text.contains("crashed"), "{text}");
    assert_eq!(fs::read_dir(setup.out("")).unwrap().count(), 0);

    // And so does a cancel.
    let setup = Setup::new(
        ansi_plugin(),
        &late(vec![file("one", "1"), act("endless", Act::Endless)]),
    );
    let control = Control::new();
    let cancel = cancel_soon(&control);
    let (result, _) = run_with(&mut setup.extract_all(), &control, no_answer());
    assert!(matches!(result, Err(OpError::Aborted)), "{result:?}");
    assert_eq!(fs::read_dir(setup.out("")).unwrap().count(), 0);
    cancel.join().unwrap();
}

#[test]
fn names_that_are_not_utf8() {
    let raw = |name: &[u8], data: &str| Entry {
        name: name.to_vec(),
        ..file("", data)
    };
    let setup = Setup::ansi(vec![raw(b"\xe4.txt", "ae"), raw(b"\xf6.txt", "oe")]);
    let index = setup.source().index().unwrap();
    let paths: Vec<_> = index.items().iter().map(|i| i.path.clone()).collect();
    if cfg!(windows) {
        // In the old code page, which depends on the country.
        assert_eq!(paths.len(), 2);
    } else {
        assert_eq!(paths, ["\u{fffd}.txt", "\u{fffd}.txt (2)"]);
    }
    let mut op = setup.extract(&[&paths[1]], FileExists::Ask);
    assert!(run(&mut op).unwrap().complete);
    assert_eq!(
        fs::read_to_string(&op.extracted()[&paths[1]]).unwrap(),
        "oe"
    );

    not_utf8_on_our_side(&setup, &paths[0]);
}

#[cfg(windows)]
fn not_utf8_on_our_side(_: &Setup, _: &str) {}

#[cfg(unix)]
fn not_utf8_on_our_side(setup: &Setup, entry: &str) {
    use std::os::unix::ffi::OsStrExt as _;
    let odd = setup.dir.path().join(std::ffi::OsStr::from_bytes(b"\xff"));
    fs::create_dir(&odd).unwrap();
    let archive = odd.join("archive");
    fs::copy(setup.archive(), &archive).unwrap();
    let dest = odd.join("dest");
    extract_entry(&setup.plugin, &archive, entry, &dest, &|| false).unwrap();
    assert_eq!(fs::read_to_string(&dest).unwrap(), "ae");
    // Not possible for a plugin with only Unicode functions.
    let wide = plugin(wide_plugin(), &setup.dir.path().join("config"));
    let err = WcxFileSource::open(wide, &archive).unwrap().index();
    let text = err.unwrap_err().to_string();
    assert!(text.contains("cannot use the path"), "{text}");
}

#[test]
fn cancel_through_progress() {
    let setup = Setup::ansi(vec![act("endless", Act::Endless)]);
    let control = Control::new();
    let cancel = cancel_soon(&control);
    let start = Instant::now();
    let (result, _) = run_with(&mut setup.extract_all(), &control, no_answer());
    assert!(matches!(result, Err(OpError::Aborted)), "{result:?}");
    assert!(start.elapsed() < Duration::from_millis(1900), "not killed");
    assert!(!setup.out("endless").exists());
    cancel.join().unwrap();
}

#[test]
fn pause_holds_the_plugin() {
    let setup = Setup::ansi(vec![act("endless", Act::Endless)]);
    let control = Control::new();
    let other = control.clone();
    let controller = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        other.pause();
        thread::sleep(Duration::from_millis(300));
        other.cancel();
    });
    let (result, _) = run_with(&mut setup.extract_all(), &control, no_answer());
    assert!(matches!(result, Err(OpError::Aborted)));
    controller.join().unwrap();
}

#[test]
fn cancel_while_the_plugin_hangs() {
    let mut setup = Setup::ansi(vec![act("hang", Act::Hang)]);
    setup.plugin = setup.plugin.with_grace(Duration::from_millis(300));
    let control = Control::new();
    let cancel = cancel_soon(&control);
    let (result, _) = run_with(&mut setup.extract_all(), &control, no_answer());
    assert!(matches!(result, Err(OpError::Aborted)), "{result:?}");
    assert!(!setup.out("hang").exists());
    cancel.join().unwrap();

    setup.write(&Script {
        hang_in_list: true,
        ..script(vec![file("one", "1"), file("two", "2")])
    });
    let source = setup.source();
    let control = Control::new();
    let cancel = cancel_soon(&control);
    // A second reader waits for the first; it can be cancelled as well.
    thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| match source.list_with(Path::new("/"), 10, &control) {
                Err(SourceError::Io { source, .. }) => {
                    assert_eq!(source.kind(), std::io::ErrorKind::Interrupted);
                }
                _ => panic!("listed"),
            });
        }
    });
    cancel.join().unwrap();
}

#[test]
fn cancelled_before_it_starts() {
    let setup = Setup::ansi(vec![file("one", "1")]);
    let control = Control::new();
    control.cancel();
    let (result, _) = run_with(&mut setup.extract_all(), &control, no_answer());
    assert!(matches!(result, Err(OpError::Aborted)));
    assert!(setup.source().index_with(&control).is_err());
    let dest = setup.out("x");
    let err = extract_entry(&setup.plugin, &setup.archive(), "one", &dest, &|| true);
    assert_eq!(err.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
}

#[test]
fn crashes() {
    let setup = Setup::ansi(vec![file("first", "1"), act("crash", Act::Crash)]);
    let mut op = setup.extract_all();
    let text = io_error(run(&mut op)).to_string();
    assert_eq!(
        text,
        if cfg!(windows) {
            "the plugin mock_wcx_ansi.dll crashed (error 0xC0000005, access violation)"
        } else {
            "the plugin libmock_wcx_ansi.so crashed (signal 11, SIGSEGV)"
        }
    );
    assert_eq!(setup.text("first"), "1");
    assert_eq!(op.extracted().len(), 1);
    assert!(!setup.out("crash").exists(), "partial file is gone");
    // Entries before it are no problem.
    let mut op = setup.extract(&["first"], FileExists::Overwrite);
    assert!(run(&mut op).unwrap().complete);

    let text = io_error(run(&mut setup.test())).to_string();
    assert!(text.contains("crashed"), "{text}");

    setup.write(&script(vec![act("exit", Act::Exit(3))]));
    let text = io_error(run(&mut setup.extract_all())).to_string();
    assert!(text.contains("crashed (exit status 3)"), "{text}");

    setup.write(&Script {
        crash_in_list: true,
        ..script(vec![file("one", "1"), file("two", "2")])
    });
    let text = setup.source().index().unwrap_err().to_string();
    assert!(
        text.contains(&named("libmock_wcx_ansi.so crashed")),
        "{text}"
    );
}

#[test]
fn output_of_the_plugin_is_harmless() {
    let setup = Setup::ansi(vec![act("print", Act::Print), file("next", "n")]);
    assert!(run(&mut setup.extract_all()).unwrap().complete);
    assert_eq!(setup.text("print"), "some data");
    assert_eq!(setup.text("next"), "n");
}

#[test]
fn progress_of_all_kinds() {
    let setup = Setup::ansi(vec![
        // More than there is, percentages out of range, nothing known.
        act("too much", Act::Report(vec![i32::MAX, i32::MAX])),
        act("file", Act::Report(vec![-1000, -1050, -1100, -5000])),
        act("whole", Act::Report(vec![-1, -90, -100, -50])),
        Entry {
            size: Some(-1),
            ..act("unknown", Act::Report(vec![5, -1050, i32::MIN]))
        },
        act("quiet", Act::Quiet),
    ]);
    for op in [
        &mut setup.extract_all() as &mut dyn Operation,
        &mut setup.test(),
    ] {
        let (result, progress) = run_with(op, &Control::new(), no_answer());
        assert!(result.unwrap().complete);
        let last = progress.last().unwrap();
        assert_eq!((last.done_files, last.total_files), (5, 5));
        assert_eq!((last.done_bytes, last.total_bytes), (45, 45));
    }
}

#[test]
fn tests_archives() {
    let setup = Setup::wide(vec![file("d/one", "1"), file("../odd", "2")]);
    assert!(run(&mut setup.test()).unwrap().complete);
    assert_eq!(fs::read_dir(setup.out("")).unwrap().count(), 0);
    setup.write(&script(vec![
        file("fine", "1"),
        act("bad", Act::Fail(abi::E_BAD_ARCHIVE)),
    ]));
    let text = io_error(run(&mut setup.test())).to_string();
    assert_eq!(
        text,
        named("bad: CRC error in archive data (libmock_wcx_wide.so)")
    );
}

#[test]
fn promises() {
    let setup = Setup::wide(vec![
        file("a/b/one", "1"),
        file("a/two", "2"),
        act("ask", Act::Input { masked: true }),
    ]);
    let extract = |path: &str, dest: &str| {
        extract_entry(
            &setup.plugin,
            &setup.archive(),
            path,
            &setup.out(dest),
            &|| false,
        )
    };
    extract("a", "dir").unwrap();
    assert_eq!(setup.text("dir/b/one"), "1");
    assert_eq!(setup.text("dir/two"), "2");
    extract("a/two", "renamed").unwrap();
    assert_eq!(setup.text("renamed"), "2");
    let kind = |result: std::io::Result<()>| result.unwrap_err().kind();
    assert_eq!(
        kind(extract("a/two", "renamed")),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(kind(extract("nope", "x")), std::io::ErrorKind::NotFound);
    // Nobody is asked.
    assert_eq!(kind(extract("ask", "y")), std::io::ErrorKind::Interrupted);
}

#[derive(Default)]
struct Prompts {
    seen: Mutex<Vec<String>>,
}

impl PluginPrompts for Prompts {
    fn input(&self, p: prompts::InputPrompt, _: &Control) -> Option<String> {
        self.seen.lock().unwrap().push(format!(
            "{}: {}: {} {} {}",
            p.plugin, p.caption, p.prompt, p.masked, p.value
        ));
        Some("secret".into())
    }

    fn message(&self, p: prompts::MessagePrompt, _: &Control) -> prompts::Button {
        assert_eq!(p.text, "Go on?");
        p.buttons[0]
    }

    fn choice(&self, p: prompts::ChoicePrompt, _: &Control) -> Option<usize> {
        assert_eq!(p.buttons, ["One", "Two"]);
        assert_eq!((p.default, p.on_close), (Some(0), None));
        Some(1)
    }

    fn next_volume(&self, p: prompts::VolumePrompt, _: &Control) -> Option<PathBuf> {
        assert_eq!(p.path, Path::new("/vol/2"));
        Some("/other/ö".into())
    }
}

#[test]
fn prompts_go_round() {
    let entries = vec![
        act("input", Act::Input { masked: true }),
        act("message", Act::Message(0x23)), // yes, no, cancel; question
        act("choice", Act::Choice),
        act("volume", Act::Volume),
    ];
    let setup = Setup::wide(entries);
    let prompts = Arc::new(Prompts::default());
    let mut op = setup.extract_all().with_prompts(prompts.clone());
    assert!(run(&mut op).unwrap().complete);
    assert_eq!(setup.text("input"), "secret");
    assert_eq!(setup.text("message"), abi::ID_YES.to_string());
    assert_eq!(setup.text("choice"), "1");
    assert_eq!(setup.text("volume"), "/other/ö");
    assert_eq!(
        prompts.seen.lock().unwrap().as_slice(),
        [named("libmock_wcx_wide.so: Mock: Password: true start")]
    );

    // Without anybody to ask, as if cancelled.
    let mut op = setup.extract(&["message", "choice"], FileExists::Overwrite);
    assert!(run(&mut op).unwrap().complete);
    assert_eq!(setup.text("message"), abi::ID_CANCEL.to_string());
    assert_eq!(setup.text("choice"), "-1");
    for aborts in ["input", "volume"] {
        let result = run(&mut setup.extract(&[aborts], FileExists::Overwrite));
        assert!(matches!(result, Err(OpError::Aborted)), "{aborts}");
    }

    // The ANSI volume callback.
    let setup = Setup::ansi(vec![act("volume", Act::Volume)]);
    let mut op = setup
        .extract_all()
        .with_prompts(Arc::new(Prompts::default()));
    assert!(run(&mut op).unwrap().complete);
    assert_eq!(setup.text("volume"), "/other/ö");
}

#[test]
fn password_to_list() {
    let setup = Setup::new(
        wide_plugin(),
        &Script {
            locked: true,
            ..script(vec![file("one", "1")])
        },
    );
    assert!(setup.source().index().is_err());
    let source = setup.source().with_prompts(Arc::new(Prompts::default()));
    assert_eq!(source.index().unwrap().items().len(), 1);
}

#[test]
fn extension_api() {
    let setup = Setup::wide(vec![act("dialogs", Act::Dialogs), act("info", Act::Info)]);
    assert!(run(&mut setup.extract_all()).unwrap().complete);
    assert_eq!(
        setup.text("dialogs"),
        "[0, 0, 0, 0, -1, -1, -1, 0] 8 Original"
    );
    let config = setup.dir.path().join("config");
    let plugins = wide_plugin().parent().unwrap().to_owned();
    assert_eq!(
        setup.text("info"),
        format!(
            "{}\n{}\n5\n65588",
            plugins.join("").display(),
            config.join("").display()
        )
    );
    assert!(config.join("finalized").exists(), "ExtensionFinalize");
}

#[test]
fn capabilities() {
    let setup = Setup::wide(Vec::new());
    let control = Control::new();
    let info = setup.plugin.info(&control).unwrap();
    assert_eq!(info.caps.bits(), 4 | 64 | 1 << 20);
    assert!(info.can_pack && info.can_delete && !info.can_configure);
    let can = |plugin: &WcxPlugin, path: &Path| plugin.can_handle(path, &control).unwrap();
    assert!(can(&setup.plugin, &setup.archive()));
    let text = setup.out("text");
    fs::write(&text, "text").unwrap();
    assert!(!can(&setup.plugin, &text), "only the low byte counts");
    // No such function: yes.
    let ansi = plugin(ansi_plugin(), &setup.dir.path().join("config"));
    assert!(can(&ansi, &text));
    assert_eq!(ansi.info(&control).unwrap().caps.bits(), 0);
}

#[test]
fn what_is_no_plugin() {
    let setup = Setup::ansi(Vec::new());
    let config = setup.dir.path().join("config");
    let control = Control::new();
    for path in [setup.archive(), setup.out("missing.wcx")] {
        let err = plugin(path, &config).info(&control).unwrap_err();
        assert!(matches!(err, PluginError::Load { .. }), "{err}");
    }
    // This test does not call `run_if_requested`: it must not start itself.
    let err = WcxPlugin::new(ansi_plugin(), config.clone()).info(&control);
    assert!(matches!(err, Err(PluginError::Start { .. })), "{err:?}");
    // A program that is no helper.
    let err = WcxPlugin::new(ansi_plugin(), config)
        .with_helper(if cfg!(windows) {
            "C:\\Windows\\System32\\whoami.exe".into()
        } else {
            "/bin/true".into()
        })
        .info(&control);
    assert!(matches!(err, Err(PluginError::Start { .. })), "{err:?}");
}

/// Lists name `x.wcx`, for 32 bits; the one for us is `x.wcx64` beside it.
#[cfg(windows)]
#[test]
fn plugins_in_pairs() {
    let setup = Setup::ansi(Vec::new());
    let config = setup.dir.path().join("config");
    let path = setup.dir.path().join("pair.wcx");
    fs::write(&path, "not for this processor").unwrap();
    let info = || plugin(path.clone(), &config).info(&Control::new());
    let err = info().unwrap_err().to_string();
    assert!(err.contains("64-bit"), "{err}");
    fs::copy(ansi_plugin(), path.with_extension("wcx64")).unwrap();
    assert!(info().unwrap().can_pack);
}

#[test]
fn a_program_is_its_own_helper() {
    let setup = Setup::ansi(vec![file("a/one", "1")]);
    let output = Command::new(helper())
        .args([ansi_plugin(), setup.dir.path().join("config")])
        .arg(setup.archive())
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout), "a/one\na\n");
}

#[cfg(unix)] // Windows has none.
#[test]
fn directories_and_special_files() {
    let setup = Setup::ansi(vec![
        Entry {
            attr: 0o010644,
            ..file("fifo", "")
        },
        file("one", "1"),
    ]);
    let index = setup.source().index().unwrap();
    assert_eq!(
        index.get("fifo").unwrap().entry.kind,
        dc_core::entry::EntryKind::Special
    );
    assert!(!run(&mut setup.extract_all()).unwrap().complete);
    assert!(!setup.out("fifo").exists());
    assert_eq!(setup.text("one"), "1");
}

/// The app dies: the helper has to end, also while the plugin hangs.
#[test]
fn helper_ends_with_the_app() {
    let setup = Setup::ansi(vec![act("hang", Act::Hang)]);
    for hanging in [false, true] {
        let mut helper = Command::new(helper())
            .arg("--dc-plugin-host")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = helper.stdin.take().unwrap();
        let mut output = BufReader::new(helper.stdout.take().unwrap()).lines();
        let mut next = || output.next().unwrap().unwrap();
        assert!(next().contains("hello"));
        if hanging {
            let text = |p: PathBuf| format!("{{\"text\":{:?}}}", p.to_str().unwrap());
            let config = setup.dir.path().join("config");
            for (call, reply) in [
                (
                    format!(
                        "{{\"load\":{{\"plugin\":{},\"config_dir\":{}}}}}",
                        text(ansi_plugin()),
                        text(config)
                    ),
                    "loaded",
                ),
                (
                    format!("{{\"open\":{{\"archive\":{}}}}}", text(setup.archive())),
                    "opened",
                ),
                ("{\"advance\":{\"to\":0}}".into(), "entry"),
            ] {
                writeln!(input, "{{\"call\":1,\"body\":{call}}}").unwrap();
                let line = next();
                assert!(line.contains(reply), "{line}");
            }
            let dest = text(setup.out("hang"));
            writeln!(
                input,
                "{{\"call\":2,\"body\":{{\"process\":{{\"operation\":\"extract\",\"dest\":{dest}}}}}}}"
            )
            .unwrap();
            while !setup.out("hang").exists() {
                thread::sleep(Duration::from_millis(5));
            }
        }
        drop(input);
        let start = Instant::now();
        while helper.try_wait().unwrap().is_none() {
            if start.elapsed() > Duration::from_secs(10) {
                helper.kill().unwrap();
                helper.wait().unwrap();
                panic!("the helper is still there");
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}
