// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Changing archives with the mock plugins in `examples/mock_wcx`
//! (ADR-000069).

mod common;
#[path = "../examples/mock_wcx/script.rs"]
#[allow(dead_code)]
mod script;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use common::*;
use dc_core::{
    Control,
    ask::{Answer, Choice, Question},
    operation::{OpError, Operation},
    options::FileExists,
};
use dc_plugins::{PluginPrompts, WcxBackend, WcxPlugin, abi, prompts};
use dc_vfs_archive::{
    ArchiveAccess, ArchiveFileSource, ArchiveToArchiveOperation, DeleteInArchiveOperation,
    ExtractOptions, Format, MakeArchiveDirOperation, MoveInOperation, MoveOutOperation,
    PackOperation, PackOptions,
};
use script::{Change, Changes, Entry, Script};
use tempfile::TempDir;

/// NEW, MODIFY, MULTIPLE and DELETE.
const ALL: i32 = 1 | 2 | 4 | 8;

/// `archives` with an archive, `files`, `out` and a `config`.
struct Setup {
    dir: TempDir,
    plugin: WcxPlugin,
}

impl Setup {
    fn new(library: PathBuf, entries: Vec<Entry>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for sub in ["archives", "files", "out", "config"] {
            fs::create_dir(dir.path().join(sub)).unwrap();
        }
        let plugin =
            plugin(library, &dir.path().join("config")).with_grace(Duration::from_millis(300));
        let setup = Self { dir, plugin };
        setup.write(entries);
        setup.act(Change::Work);
        setup
    }

    fn ansi(entries: Vec<Entry>) -> Self {
        Self::new(ansi_plugin(), entries)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn write(&self, entries: Vec<Entry>) {
        let script = Script {
            entries,
            ..Script::default()
        };
        fs::write(self.archive(), serde_json::to_vec(&script).unwrap()).unwrap();
    }

    fn change(&self, changes: Changes) {
        let changes = Changes {
            caps: changes.caps.or(Some(ALL)),
            ..changes
        };
        let json = serde_json::to_vec(&changes).unwrap();
        fs::write(self.path("config/change.json"), json).unwrap();
    }

    fn act(&self, act: Change) {
        self.change(Changes {
            act,
            ..Changes::default()
        });
    }

    fn archive(&self) -> PathBuf {
        self.path("archives/a.mock")
    }

    fn bytes(&self) -> Vec<u8> {
        fs::read(self.archive()).unwrap()
    }

    fn entries_of(&self, archive: &Path) -> Vec<(String, String)> {
        let script: Script = serde_json::from_slice(&fs::read(archive).unwrap()).unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let entries = script.entries.iter();
        entries.map(|e| (text(&e.name), text(&e.data))).collect()
    }

    /// Names and contents, in archive order.
    fn entries(&self) -> Vec<(String, String)> {
        self.entries_of(&self.archive())
    }

    fn names(&self) -> Vec<String> {
        self.entries().into_iter().map(|(name, _)| name).collect()
    }

    /// How the plugin was called since the last time.
    fn calls(&self) -> Vec<String> {
        let path = self.path("config/calls");
        let calls = fs::read_to_string(&path).unwrap_or_default();
        let _ = fs::remove_file(path);
        calls.lines().map(str::to_owned).collect()
    }

    /// A local file called `name` with its name as contents.
    fn file(&self, name: &str) -> PathBuf {
        let path = self.path("files").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, name).unwrap();
        path
    }

    fn backend(&self) -> Arc<WcxBackend> {
        Arc::new(WcxBackend::new(self.plugin.clone()))
    }

    fn access(&self) -> ArchiveAccess {
        ArchiveAccess::new(self.archive(), self.backend(), self.backend())
    }

    fn pack(&self, dest: &str, sources: &[&Path]) -> PackOperation {
        PackOperation::with_backend(
            self.archive(),
            self.backend(),
            dest,
            sources.iter().map(|&p| p.to_owned()).collect(),
            PackOptions::default(),
        )
    }

    fn delete(&self, paths: &[&str]) -> DeleteInArchiveOperation {
        let paths = strings(paths);
        DeleteInArchiveOperation::with_backend(self.archive(), self.backend(), paths)
    }

    fn move_in(&self, dest: &str, sources: Vec<PathBuf>) -> MoveInOperation {
        MoveInOperation::with_access(self.access(), dest, sources, PackOptions::default())
    }

    fn move_out(&self, items: &[&str], file_exists: FileExists) -> MoveOutOperation {
        MoveOutOperation::with_access(
            self.access(),
            "",
            strings(items),
            self.path("out"),
            ExtractOptions {
                file_exists,
                ..ExtractOptions::default()
            },
        )
    }

    /// Only the archive is in its directory: nothing temporary.
    fn assert_clean(&self) {
        assert_eq!(left_in(&self.path("archives")), ["a.mock"]);
    }
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|&i| i.to_owned()).collect()
}

fn left_in(dir: &Path) -> Vec<String> {
    let entries = fs::read_dir(dir).unwrap();
    let name = |e: std::io::Result<fs::DirEntry>| e.unwrap().file_name();
    let mut names: Vec<_> = entries
        .map(|e| name(e).to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn entry(name: &str, data: &str) -> Entry {
    Entry {
        name: name.into(),
        data: data.into(),
        attr: 0o100644,
        time: 1_700_000_000,
        ..Entry::default()
    }
}

fn dir(name: &str) -> Entry {
    Entry {
        attr: 0o040755,
        ..entry(name, "")
    }
}

fn pairs(entries: &[(&str, &str)]) -> Vec<(String, String)> {
    entries
        .iter()
        .map(|&(a, b)| (a.to_owned(), b.to_owned()))
        .collect()
}

/// Runs `op`, which must not ask anything; whether it did everything.
fn finish(op: &mut dyn Operation) -> bool {
    let asker = |question: &Question| -> Answer { panic!("unexpected: {question:?}") };
    let (result, _) = run_phases(op, &Control::new(), Box::new(asker));
    result.unwrap().complete
}

fn complete(op: &mut dyn Operation) {
    assert!(finish(op));
}

fn incomplete(op: &mut dyn Operation) {
    assert!(!finish(op));
}

/// The text of an error about an I/O problem or a plugin.
fn failed(op: &mut dyn Operation) -> String {
    match run(op) {
        Err(OpError::Io { source, .. }) => source.to_string(),
        other => panic!("{other:?}"),
    }
}

fn refused(op: &mut dyn Operation) -> String {
    match run(op) {
        Err(OpError::Invalid(text)) => text,
        other => panic!("{other:?}"),
    }
}

#[test]
fn packs_into_new_and_existing_archives() {
    if !common::has_links() {
        return;
    }
    for library in [ansi_plugin(), wide_plugin()] {
        let setup = Setup::new(library, vec![]);
        fs::remove_file(setup.archive()).unwrap();
        let one = setup.file("one");
        setup.file("d/größe");
        setup.file("d/sub/two");
        fs::create_dir(setup.path("files/d/empty")).unwrap();
        symlink("one", setup.path("files/d/link")).unwrap();
        let d = setup.path("files/d");
        let mut op = setup.pack("", &[&one, &d]);
        complete(&mut op);
        assert_eq!(
            setup.calls(),
            [
                r#"pack None ["one", "d/", "d/empty/", "d/gr\\xc3\\xb6\\xc3\\x9fe", "d/link", "d/sub/", "d/sub/two"] 2"#
            ]
        );
        let mut packed: Vec<_> = op.packed().iter().map(|p| p.file_name().unwrap()).collect();
        packed.sort();
        assert_eq!(packed, ["größe", "link", "one", "two"]);
        assert_eq!(op.dirs().len(), 3);
        assert!(setup.entries().contains(&("one".into(), "one".into())));

        // Into a directory of the archive, one that is not there yet.
        complete(&mut setup.pack("x/y", &[&one]));
        // Plugins get the separator of the system; `\` is escaped twice here.
        let folder = if cfg!(windows) { r"x\\\\y" } else { "x/y" };
        assert_eq!(
            setup.calls(),
            [format!(r#"pack Some("{folder}") ["one"] 2"#)]
        );
        assert_eq!(setup.names().len(), 8);
        assert_eq!(setup.names()[7], "x/y/one");
        setup.assert_clean();
    }
}

#[test]
fn existing_entries() {
    let setup = Setup::ansi(vec![
        entry("d/a", "old a"),
        entry("d/b", "old b"),
        entry("c", "old c"),
        entry("file", "a file"),
    ]);
    let d = setup.file("d/a").parent().unwrap().to_owned();
    setup.file("d/b");
    let c = setup.file("c");
    setup.file("file/in the way");
    let mut op = setup.pack("", &[&d, &c, &setup.path("files/file")]);
    let answers = Mutex::new(vec![Choice::SkipAll, Choice::Overwrite]);
    let asker = move |q: &Question| {
        assert!(!q.choices.contains(&Choice::RenameSource));
        Answer::from(answers.lock().unwrap().pop().unwrap())
    };
    let (result, _) = run_with(&mut op, &Control::new(), Box::new(asker));
    assert!(!result.unwrap().complete);
    // The directory is merged, so it is not packed; "b" and "c" are skipped.
    assert_eq!(setup.calls(), [r#"pack None ["d/a"] 2"#]);
    let expected = [
        ("d/b", "old b"),
        ("c", "old c"),
        ("file", "a file"),
        ("d/a", "d/a"),
    ];
    assert_eq!(setup.entries(), pairs(&expected));
    assert_eq!(op.packed(), [d.join("a")]);
    assert_eq!(op.dirs(), [d]);

    // Nothing to do: the plugin is not asked to do it.
    let mut op = setup.pack("", &[&c]);
    let (asker, _) = recorder(Choice::Skip);
    let (result, _) = run_with(&mut op, &Control::new(), asker);
    assert!(!result.unwrap().complete);
    assert!(setup.calls().is_empty());
}

#[test]
fn sources_from_several_directories() {
    let setup = Setup::ansi(vec![]);
    let (a, b, c) = (setup.file("1/a"), setup.file("2/b"), setup.file("1/c"));
    complete(&mut setup.pack("", &[&a, &b, &c]));
    assert_eq!(
        setup.calls(),
        [r#"pack None ["a", "c"] 2"#, r#"pack None ["b"] 2"#]
    );
    assert_eq!(setup.names(), ["a", "c", "b"]);
    // A new archive is changed by the second call.
    fs::remove_file(setup.archive()).unwrap();
    setup.change(Changes {
        caps: Some(ALL & !2),
        ..Changes::default()
    });
    let text = refused(&mut setup.pack("", &[&a, &b]));
    assert!(text.contains("several directories"), "{text}");
}

#[cfg(unix)] // for the pipe
#[test]
fn never_packs_the_archive_into_itself_or_special_files() {
    let setup = Setup::ansi(vec![entry("x", "x")]);
    let archives = setup.path("archives");
    let fifo = archives.join("fifo");
    let status = std::process::Command::new("mkfifo").arg(&fifo).status();
    assert!(status.unwrap().success());
    fs::write(archives.join("other"), "o").unwrap();
    incomplete(&mut setup.pack("", &[&archives]));
    assert_eq!(setup.names(), ["x", "archives/", "archives/other"]);
}

#[test]
fn encrypts_if_asked_to() {
    let setup = Setup::ansi(vec![]);
    let backend = WcxBackend::new(setup.plugin.clone()).with_encrypt(true);
    let mut op = PackOperation::with_backend(
        setup.archive(),
        Arc::new(backend),
        "",
        vec![setup.file("a")],
        PackOptions::default(),
    );
    complete(&mut op);
    assert_eq!(setup.calls(), [r#"pack None ["a"] 6"#]);
}

#[test]
fn deletes_files_and_directories() {
    for library in [ansi_plugin(), wide_plugin()] {
        let entries = || {
            vec![
                entry("a", "a"),
                dir("d/"),
                entry("d/b", "b"),
                entry("d/e/c", "c"),
                entry("/abs", "x"),
                entry("w\\x", "x"),
                entry("w\\y", "y"),
                entry("z", "z"),
            ]
        };
        let setup = Setup::new(library, entries());
        complete(&mut setup.delete(&["/d", "a", "abs", "w", "d/b"]));
        // As listed, with the separator that is used there.
        assert_eq!(
            setup.calls(),
            [r#"delete ["a", "d/*.*", "abs", "w\\\\*.*"]"#],
        );
        assert_eq!(setup.names(), ["z"]);
    }
}

/// Whatever happens to the copy, the archive stays as it is.
#[test]
fn failures_leave_the_archive_alone() {
    for library in [ansi_plugin(), wide_plugin()] {
        let name = library.file_name().unwrap().to_str().unwrap().to_owned();
        let entries = vec![
            entry("a", "first"),
            entry("c", "c"),
            dir("d/"),
            entry("d/b", "second"),
        ];
        let setup = Setup::new(library, entries);
        let before = setup.bytes();
        let new = setup.file("new");
        let crashed = if cfg!(windows) {
            "crashed (error 0xC0000005"
        } else {
            "crashed (signal 11"
        };
        for (act, pack_text, delete_text) in [
            (
                Change::Fail(abi::E_EWRITE),
                "Error writing",
                "Error writing",
            ),
            (Change::Crash, crashed, crashed),
            (Change::Lose, "lost a", "lost c"),
            (Change::Cut, "changed d/b", "changed d/b"),
            (Change::Half, "added x/new with 1 instead of 3 bytes", ""),
            (Change::Nothing, "did not add x/new", "did not delete a"),
            (Change::Meddle, "another program", "another program"),
            (
                Change::Remove,
                "left no archive",
                "removed the whole archive",
            ),
        ] {
            setup.act(act.clone());
            let mut ops: Vec<(Box<dyn Operation>, &str)> =
                vec![(Box::new(setup.pack("x", &[&new])), pack_text)];
            if !delete_text.is_empty() {
                ops.push((Box::new(setup.delete(&["a"])), delete_text));
            }
            for (mut op, text) in ops {
                let error = failed(&mut *op);
                let shown = error.replace(std::path::MAIN_SEPARATOR, "/");
                assert!(shown.contains(text), "{act:?}: {error}");
                if act == Change::Meddle {
                    // Somebody else's archive stays, too.
                    assert_eq!(setup.bytes(), b"somebody else's");
                    fs::write(setup.archive(), &before).unwrap();
                } else {
                    assert!(error.contains(&name), "{error}");
                }
                assert!(setup.bytes() == before, "{act:?}");
                setup.assert_clean();
            }
        }
        // The user was told already.
        setup.act(Change::Told);
        incomplete(&mut setup.pack("", &[&new]));
        incomplete(&mut setup.delete(&["a"]));
        incomplete(&mut setup.move_in("", vec![new.clone()]));
        assert!(new.exists());
        assert!(setup.bytes() == before);
        setup.assert_clean();
    }
}

#[test]
fn a_new_archive_that_fails_is_not_there() {
    let setup = Setup::ansi(vec![]);
    let new = setup.file("new");
    let archives = setup.path("archives");
    for act in [
        Change::Fail(abi::E_ECREATE),
        Change::Crash,
        Change::Nothing,
        Change::Half,
    ] {
        fs::remove_file(setup.archive()).unwrap();
        setup.act(act);
        failed(&mut setup.pack("", &[&new]));
        assert!(left_in(&archives).is_empty());
        setup.write(vec![]);
    }
    // Somebody else made one meanwhile.
    fs::remove_file(setup.archive()).unwrap();
    setup.act(Change::Meddle);
    failed(&mut setup.pack("", &[&new]));
    assert_eq!(setup.bytes(), b"somebody else's");
    setup.assert_clean();
}

#[test]
fn cancelling() {
    let setup = Setup::ansi(vec![entry("a", "a"), entry("b", "b")]);
    let before = setup.bytes();
    let new = setup.file("new");
    for act in [Change::Endless, Change::Hang] {
        setup.act(act.clone());
        let ops: [Box<dyn Operation>; 3] = [
            Box::new(setup.pack("", &[&new])),
            Box::new(setup.delete(&["a"])),
            Box::new(setup.move_in("", vec![new.clone()])),
        ];
        for mut op in ops {
            let control = Control::new();
            let cancel = thread::spawn({
                let (control, config) = (control.clone(), setup.path("config"));
                move || {
                    // Once the plugin is at work.
                    while !config.join("calls").exists() {
                        thread::sleep(Duration::from_millis(5));
                    }
                    thread::sleep(Duration::from_millis(50));
                    control.cancel();
                }
            });
            let (asker, _) = recorder(Choice::Abort);
            let (result, _) = run_with(&mut *op, &control, asker);
            assert!(matches!(result, Err(OpError::Aborted)), "{result:?}");
            cancel.join().unwrap();
            setup.calls();
            assert!(setup.bytes() == before, "{act:?}");
            assert!(new.exists());
            setup.assert_clean();
        }
    }
}

/// A program the plugin started is ended with it and writes no more.
#[test]
fn a_crash_with_a_program_still_running() {
    let setup = Setup::ansi(vec![entry("a", "a")]);
    let before = setup.bytes();
    setup.act(Change::CrashWithChild);
    let text = failed(&mut setup.delete(&["a"]));
    assert!(text.contains("crashed"), "{text}");
    let child = setup.path("archives/child");
    let id = fs::read_to_string(&child).unwrap();
    fs::remove_file(child).unwrap();
    assert!(setup.bytes() == before);
    setup.assert_clean();
    for _ in 0..200 {
        if !common::is_running(id.trim()) {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("the program is still running");
}

#[test]
fn links_and_permissions() {
    if !common::has_links() {
        return;
    }
    let setup = Setup::ansi(vec![entry("a", "a"), entry("b", "b")]);
    let links = setup.path("links");
    fs::create_dir(&links).unwrap();
    let link = links.join("a.mock");
    symlink("../archives/a.mock", &link).unwrap();
    set_mode(setup.archive(), 0o640);
    let through_link = |sources: Vec<PathBuf>| {
        PackOperation::with_backend(
            link.clone(),
            setup.backend(),
            "",
            sources,
            PackOptions::default(),
        )
    };
    complete(&mut through_link(vec![setup.file("c")]));
    complete(&mut DeleteInArchiveOperation::with_backend(
        link.clone(),
        setup.backend(),
        strings(&["a"]),
    ));
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(setup.names(), ["b", "c"]);
    let metadata = fs::symlink_metadata(setup.archive()).unwrap();
    assert!(metadata.is_file());
    assert_eq!(mode(setup.archive(), 0o640), 0o640);
    assert_eq!(left_in(&links), ["a.mock"]);
    setup.assert_clean();

    // A link to an archive that is still to be made.
    fs::remove_file(setup.archive()).unwrap();
    complete(&mut through_link(vec![setup.file("c")]));
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(setup.names(), ["c"]);

    // The directory has to be writable.
    if fs::metadata("/proc/self").is_ok() && !writable_anyway(&setup) {
        set_mode(setup.path("archives"), 0o555);
        failed(&mut setup.delete(&["c"]));
        set_mode(setup.path("archives"), 0o755);
        assert_eq!(setup.names(), ["c"]);
    }
}

/// Whether permissions do not matter, as for root.
fn writable_anyway(setup: &Setup) -> bool {
    let dir = setup.path("locked");
    fs::create_dir(&dir).unwrap();
    set_mode(&dir, 0o555);
    fs::write(dir.join("x"), "").is_ok()
}

// Windows has no such names.
#[cfg(unix)]
#[test]
fn odd_names() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};
    let odd: Vec<&[u8]> = vec![
        b"st*r",
        b"with space",
        b"new\nline",
        b"\xe4.txt",
        b"\xf6.txt",
    ];
    let setup = Setup::ansi(vec![]);
    let mut sources = Vec::new();
    for name in &odd {
        let path = setup.path("files").join(OsStr::from_bytes(name));
        fs::write(&path, name).unwrap();
        sources.push(path);
    }
    // The last two look the same, so only one of them fits.
    let last = sources.pop().unwrap();
    let mut op = setup.move_in("", sources.clone());
    complete(&mut op);
    assert!(sources.iter().all(|path| !path.exists()));
    let raw = |setup: &Setup| -> Vec<Vec<u8>> {
        let script: Script = serde_json::from_slice(&setup.bytes()).unwrap();
        script.entries.into_iter().map(|e| e.name).collect()
    };
    assert_eq!(raw(&setup), odd[..4]);
    let mut items = strings(&["st*r", "with space", "new\nline"]);
    items.push("\u{fffd}.txt".into());
    let items: Vec<&str> = items.iter().map(|s| &**s).collect();
    complete(&mut setup.move_out(&items, FileExists::Ask));
    assert!(raw(&setup).is_empty());
    assert_eq!(left_in(&setup.path("out")).len(), 4);

    // Not the one that only looks the same.
    let named = |name: &[u8]| Entry {
        name: name.to_vec(),
        ..entry("", "x")
    };
    setup.write(vec![named(b"d/\xe4.txt"), named(b"d/\xf6.txt")]);
    complete(&mut setup.delete(&["d/\u{fffd}.txt (2)"]));
    assert_eq!(raw(&setup), [b"d/\xe4.txt"]);
    // Into a directory whose name is not Unicode.
    setup.write(vec![named(b"\xe4/x")]);
    setup.calls();
    complete(&mut setup.pack("\u{fffd}", &[&setup.file("y")]));
    assert_eq!(setup.calls(), [r#"pack Some("\\xe4") ["y"] 2"#]);

    // A plugin with only Unicode functions cannot be given such a name.
    let setup = Setup::new(wide_plugin(), vec![entry("a", "a")]);
    let before = setup.bytes();
    let fine = setup.file("fine");
    let text = failed(&mut setup.pack("", &[&fine, &last]));
    assert!(text.contains("cannot use the path \u{fffd}.txt"), "{text}");
    assert!(setup.bytes() == before);
    setup.assert_clean();
}

/// A name with `*` can mean more to the plugin than one file.
#[test]
fn deleting_more_than_asked() {
    let entries = vec![entry("a*", "1"), entry("ab", "2"), entry("c", "3")];
    let setup = Setup::ansi(entries);
    let before = setup.bytes();
    setup.change(Changes {
        wildcards: true,
        ..Changes::default()
    });
    let text = failed(&mut setup.delete(&["a*"]));
    assert!(text.contains("lost ab"), "{text}");
    assert!(setup.bytes() == before);
    // Both were meant.
    complete(&mut setup.delete(&["a*", "ab"]));
    assert_eq!(setup.names(), ["c"]);
}

#[test]
fn an_archive_that_becomes_empty() {
    let setup = Setup::ansi(vec![entry("a", "a"), entry("d/b", "b")]);
    let before = setup.bytes();
    // It may stay, empty.
    complete(&mut setup.delete(&["a", "d"]));
    assert!(setup.names().is_empty());
    setup.assert_clean();
    let remove = Changes {
        remove_empty: true,
        ..Changes::default()
    };
    setup.change(remove.clone());
    fs::write(setup.archive(), &before).unwrap();
    complete(&mut setup.delete(&["a", "d"]));
    assert!(left_in(&setup.path("archives")).is_empty());
    // An entry that is never shown counts as well.
    setup.write(vec![entry("a", "a"), entry("../x", "hidden")]);
    setup.act(Change::Remove);
    let text = failed(&mut setup.delete(&["a"]));
    assert!(text.contains("removed the whole archive"), "{text}");
    assert_eq!(setup.names(), ["a", "../x"]);
    // A move out of it, with the archive changed by somebody else.
    setup.write(vec![entry("a", "a")]);
    setup.change(remove);
    complete(&mut setup.move_out(&["a"], FileExists::Ask));
    assert!(!setup.archive().exists());
    assert_eq!(fs::read_to_string(setup.path("out/a")).unwrap(), "a");
}

#[test]
fn what_is_not_there() {
    let setup = Setup::ansi(vec![entry("a", "a")]);
    incomplete(&mut setup.delete(&["nope"]));
    assert!(setup.calls().is_empty());
    incomplete(&mut setup.delete(&["nope", "a"]));
    assert!(setup.names().is_empty());
    fs::remove_file(setup.archive()).unwrap();
    let text = failed(&mut setup.delete(&["a"]));
    assert!(!text.contains("plugin"), "{text}");
}

#[test]
fn several_entries_of_one_name() {
    let entries = || vec![entry("a", "1"), entry("b", "2"), entry("a", "333")];
    let setup = Setup::ansi(entries());
    setup.change(Changes {
        one_by_one: true,
        ..Changes::default()
    });
    // Others may be there twice.
    complete(&mut setup.delete(&["b"]));
    assert_eq!(setup.names(), ["a", "a"]);
    setup.calls();
    complete(&mut setup.delete(&["a"]));
    assert_eq!(setup.calls().len(), 2);
    assert!(setup.names().is_empty());
    // Only one of them was copied out: both stay.
    setup.write(entries());
    incomplete(&mut setup.move_out(&["a", "b"], FileExists::Ask));
    assert_eq!(setup.names(), ["a", "a"]);
    assert_eq!(fs::read_to_string(setup.path("out/a")).unwrap(), "333");
}

/// Names of one file with the other separator in them.
#[test]
fn a_directory_the_plugin_does_not_know() {
    let setup = Setup::ansi(vec![entry("d\\a", "a"), entry("d/b", "b"), entry("c", "c")]);
    setup.change(Changes {
        one_by_one: true,
        ..Changes::default()
    });
    complete(&mut setup.delete(&["d"]));
    assert_eq!(setup.names(), ["c"]);
}

#[test]
fn what_a_plugin_cannot_do() {
    let setup = Setup::ansi(vec![entry("a", "a")]);
    let before = setup.bytes();
    let (one, two) = (setup.file("one"), setup.file("d/two"));
    let d = two.parent().unwrap();
    let caps = |caps| {
        setup.change(Changes {
            caps: Some(caps),
            ..Changes::default()
        });
    };
    let name = &named("libmock_wcx_ansi.so");
    caps(ALL & !8);
    let text = refused(&mut setup.delete(&["a"]));
    assert_eq!(
        text,
        format!("the plugin {name} cannot delete from archives")
    );
    // Before anything is copied.
    refused(&mut setup.move_out(&["a"], FileExists::Ask));
    assert!(left_in(&setup.path("out")).is_empty());
    caps(ALL & !2);
    let text = refused(&mut setup.pack("", &[&one]));
    assert!(text.contains(name) && text.contains("existing"), "{text}");
    refused(&mut setup.move_in("", vec![one.clone()]));
    caps(ALL & !4);
    refused(&mut setup.pack("", &[&one]));
    assert!(setup.bytes() == before && setup.calls().is_empty() && one.exists());

    fs::remove_file(setup.archive()).unwrap();
    refused(&mut setup.pack("", &[&one, d]));
    refused(&mut setup.pack("", &[d]));
    complete(&mut setup.pack("", &[&one]));
    // The only file may be replaced.
    let (asker, _) = recorder(Choice::Overwrite);
    let (result, _) = run_with(&mut setup.pack("", &[&one]), &Control::new(), asker);
    assert!(result.unwrap().complete);
    assert_eq!(setup.names(), ["one"]);
    fs::remove_file(setup.archive()).unwrap();
    setup.calls();
    caps(ALL & !1);
    let text = refused(&mut setup.pack("", &[&one]));
    assert!(text.contains("create"), "{text}");
    assert!(setup.calls().is_empty() && left_in(&setup.path("archives")).is_empty());
}

#[test]
fn formats_that_keep_less() {
    // No sizes: the file is there, but a move cannot be sure of it.
    let setup = Setup::ansi(vec![]);
    let one = setup.file("one");
    setup.change(Changes {
        no_sizes: true,
        ..Changes::default()
    });
    complete(&mut setup.pack("", &[&one]));
    incomplete(&mut setup.move_in("x", vec![one.clone()]));
    assert_eq!(setup.names(), ["one", "x/one"]);
    assert!(one.exists());
    // No directories of their own: an empty one stays.
    setup.write(vec![]);
    setup.change(Changes {
        no_dirs: true,
        ..Changes::default()
    });
    let d = setup.file("d/a").parent().unwrap().to_owned();
    fs::create_dir(d.join("empty")).unwrap();
    incomplete(&mut setup.move_in("", vec![d.clone()]));
    assert_eq!(setup.names(), ["d/a"]);
    assert_eq!(left_in(&d), ["empty"]);
    // Its directory is gone with the only file.
    complete(&mut setup.delete(&["d/a"]));
    // No names: fine for a single file in a new archive.
    let nameless = Changes {
        no_names: true,
        ..Changes::default()
    };
    setup.change(nameless);
    fs::remove_file(setup.archive()).unwrap();
    complete(&mut setup.move_in("", vec![one.clone()]));
    assert_eq!(setup.names(), ["data"]);
    assert!(!one.exists());
    let two = setup.file("two");
    let text = failed(&mut setup.pack("", &[&two]));
    assert!(
        text.contains("did not add two") || text.contains("lost"),
        "{text}"
    );
}

#[test]
fn formats_for_a_single_file() {
    // The plugin claims to take several files, the settings know better.
    let setup = Setup::ansi(vec![]);
    fs::remove_file(setup.archive()).unwrap();
    let (one, two) = (setup.file("one"), setup.file("two"));
    let backend = || Arc::new(WcxBackend::new(setup.plugin.clone()).with_single_file(true));
    let pack = |sources: Vec<PathBuf>| {
        PackOperation::with_backend(
            setup.archive(),
            backend(),
            "",
            sources,
            PackOptions::default(),
        )
    };
    let text = refused(&mut pack(vec![one.clone(), two.clone()]));
    assert!(text.contains("more than a single file"), "{text}");
    assert!(!setup.archive().exists());
    complete(&mut pack(vec![one]));
    let text = refused(&mut pack(vec![two]));
    assert!(text.contains("more than a single file"), "{text}");
    assert_eq!(setup.names(), ["one"]);
}

#[test]
fn replacing_that_does_nothing() {
    let setup = Setup::ansi(vec![entry("one", "ONE")]);
    let one = setup.file("one");
    setup.act(Change::Nothing);
    let options = PackOptions {
        file_exists: FileExists::Overwrite,
        rename: None,
    };
    let mut op = MoveInOperation::with_access(setup.access(), "", vec![one.clone()], options);
    incomplete(&mut op);
    assert!(one.exists(), "the old one has the same size");
    setup.act(Change::Work);
    complete(&mut op);
    assert!(!one.exists());
    assert_eq!(setup.entries(), pairs(&[("one", "one")]));
}

#[derive(Default)]
struct Prompts {
    asked: Mutex<Vec<String>>,
}

impl PluginPrompts for Prompts {
    fn input(&self, prompt: prompts::InputPrompt, _: &Control) -> Option<String> {
        self.asked.lock().unwrap().push(prompt.prompt);
        Some("secret".into())
    }

    fn message(&self, prompt: prompts::MessagePrompt, _: &Control) -> prompts::Button {
        self.asked.lock().unwrap().push(prompt.text);
        prompt.on_close
    }

    fn next_volume(&self, _: prompts::VolumePrompt, _: &Control) -> Option<PathBuf> {
        panic!("nobody is asked while an archive is changed")
    }
}

#[test]
fn questions_of_the_plugin() {
    let setup = Setup::new(wide_plugin(), vec![entry("a", "a")]);
    let before = setup.bytes();
    let one = setup.file("one");
    let asked = Arc::new(Prompts::default());
    let pack = |prompts: bool| {
        let mut backend = WcxBackend::new(setup.plugin.clone());
        if prompts {
            backend = backend.with_prompts(asked.clone());
        }
        let sources = vec![one.clone()];
        let options = PackOptions::default();
        PackOperation::with_backend(setup.archive(), Arc::new(backend), "", sources, options)
    };
    setup.act(Change::Told);
    incomplete(&mut pack(true));
    assert_eq!(*asked.asked.lock().unwrap(), ["Go on?"]);
    setup.act(Change::Password);
    assert!(matches!(run(&mut pack(false)), Err(OpError::Aborted)));
    assert!(setup.bytes() == before);
    complete(&mut pack(true));
    assert_eq!(asked.asked.lock().unwrap()[1], "Password:");

    // Another volume, while packing and when the result is listed.
    let before = setup.bytes();
    let two = setup.file("two");
    for act in [Change::Volume, Change::Split] {
        setup.act(act);
        let prompts = WcxBackend::new(setup.plugin.clone()).with_prompts(asked.clone());
        let mut op = PackOperation::with_backend(
            setup.archive(),
            Arc::new(prompts),
            "",
            vec![two.clone()],
            PackOptions::default(),
        );
        let text = refused(&mut op);
        assert!(text.contains("volumes"), "{text}");
        assert!(setup.bytes() == before);
        setup.assert_clean();
    }
}

#[test]
fn progress_of_all_kinds() {
    let setup = Setup::ansi(vec![entry("a", "12345"), entry("b", "12345")]);
    let sources = [setup.file("one"), setup.file("two")];
    for sizes in [
        vec![1, 2, i32::MAX, i32::MAX],
        vec![-1000, -1050, -1100, -5000, i32::MIN],
        vec![-1, -90, -100, -50],
    ] {
        setup.act(Change::Report(sizes));
        let sources: Vec<&Path> = sources.iter().map(|p| &**p).collect();
        for op in [
            &mut setup.pack("new", &sources) as &mut dyn Operation,
            &mut setup.delete(&["new"]),
        ] {
            let (asker, _) = recorder(Choice::Abort);
            let (result, progress) = run_with(op, &Control::new(), asker);
            assert!(result.unwrap().complete);
            let last = progress.last().unwrap();
            assert_eq!((last.done_files, last.total_files), (2, 2));
            assert_eq!((last.done_bytes, last.total_bytes), (6, 6));
        }
    }
}

#[test]
fn moving_in_and_out() {
    if !common::has_links() {
        return;
    }
    for library in [ansi_plugin(), wide_plugin()] {
        let setup = Setup::new(library, vec![entry("d/a", "in the way")]);
        let d = setup.file("d/a").parent().unwrap().to_owned();
        setup.file("d/b");
        setup.file("d/sub/c");
        symlink("b", d.join("link")).unwrap();
        // One is skipped and stays, with its directory.
        let (asker, _) = recorder(Choice::Skip);
        let mut op = setup.move_in("", vec![d.clone()]);
        let (result, _) = run_with(&mut op, &Control::new(), asker);
        assert!(!result.unwrap().complete);
        assert_eq!(left_in(&d), ["a"]);
        assert_eq!(setup.names(), ["d/a", "d/b", "d/link", "d/sub/", "d/sub/c"]);
        // And out again, with a file in the way.
        fs::create_dir(setup.path("out/d")).unwrap();
        fs::write(setup.path("out/d/b"), "mine").unwrap();
        setup.calls();
        incomplete(&mut setup.move_out(&["d"], FileExists::Skip));
        assert_eq!(setup.calls(), [r#"delete ["d/a", "d/link", "d/sub/*.*"]"#]);
        assert_eq!(setup.names(), ["d/b"]);
        assert_eq!(fs::read_to_string(setup.path("out/d/b")).unwrap(), "mine");
        assert_eq!(
            fs::read_to_string(setup.path("out/d/sub/c")).unwrap(),
            "d/sub/c"
        );
        complete(&mut setup.move_out(&["d"], FileExists::Overwrite));
        assert!(setup.names().is_empty());
        setup.assert_clean();
    }
}

/// What is there and where, for moves with our own zip.
fn zip_names(archive: &Path) -> Vec<String> {
    let source = ArchiveFileSource::open(archive).unwrap();
    let index = source.index().unwrap();
    let mut names: Vec<_> = index.items().iter().map(|i| i.path.clone()).collect();
    names.sort();
    names
}

#[test]
fn between_archives_of_all_kinds() {
    let setup = Setup::ansi(vec![entry("d/a", "a"), entry("d/b", "b"), entry("c", "c")]);
    let zip = setup.path("archives/own.zip");
    let own = || ArchiveAccess::from((zip.clone(), Format::Zip));
    let between = |from: ArchiveAccess, base: &str, items: &[&str], to, dest: &str, move_| {
        let options = PackOptions {
            file_exists: FileExists::Skip,
            rename: None,
        };
        ArchiveToArchiveOperation::new(from, base, strings(items), to, dest, options, move_)
    };
    // Plugin to own: a copy, then a move that leaves what is skipped.
    complete(&mut between(
        setup.access(),
        "d",
        &["d/a"],
        own(),
        "x",
        false,
    ));
    assert_eq!(zip_names(&zip), ["x", "x/a"]);
    incomplete(&mut between(
        setup.access(),
        "d",
        &["d/a", "d/b"],
        own(),
        "x",
        true,
    ));
    assert_eq!(zip_names(&zip), ["x", "x/a", "x/b"]);
    assert_eq!(setup.names(), ["d/a", "c"]);
    // Own to plugin.
    complete(&mut between(own(), "x", &["x/b"], setup.access(), "", true));
    assert_eq!(zip_names(&zip), ["x", "x/a"]);
    assert_eq!(setup.names(), ["d/a", "c", "b"]);
    // Plugin to plugin.
    let other = setup.path("archives/b.mock");
    let second = ArchiveAccess::new(other.clone(), setup.backend(), setup.backend());
    complete(&mut between(
        setup.access(),
        "",
        &["d", "b"],
        second,
        "",
        true,
    ));
    let expected = [("b", "b"), ("d/", ""), ("d/a", "a")];
    assert_eq!(setup.entries_of(&other), pairs(&expected));
    assert_eq!(setup.entries(), pairs(&[("c", "c")]));
    // Within one archive.
    complete(&mut between(
        setup.access(),
        "",
        &["c"],
        setup.access(),
        "e",
        true,
    ));
    assert_eq!(setup.entries(), pairs(&[("e/c", "c")]));
    refused(&mut between(
        setup.access(),
        "e",
        &["e/c"],
        setup.access(),
        "e",
        true,
    ));
    assert_eq!(
        left_in(&setup.path("archives")),
        ["a.mock", "b.mock", "own.zip"]
    );
    // Nothing is copied if one end cannot do its part.
    setup.change(Changes {
        caps: Some(ALL & !8),
        ..Changes::default()
    });
    refused(&mut between(setup.access(), "e", &["e/c"], own(), "", true));
    assert_eq!(zip_names(&zip), ["x", "x/a"]);
}

/// As with 7z, where our own reader works with a plugin as the writer.
#[test]
fn another_reader_than_writer() {
    // Here the reader is the same plugin, but as another backend.
    let setup = Setup::ansi(vec![entry("d/a", "a"), entry("b", "b")]);
    let access = ArchiveAccess::new(setup.archive(), setup.backend(), setup.backend());
    let mut op = MoveOutOperation::with_access(
        access,
        "d",
        strings(&["d/a"]),
        setup.path("out"),
        ExtractOptions::default(),
    );
    complete(&mut op);
    assert_eq!(setup.names(), ["b"]);
    assert_eq!(left_in(&setup.path("out")), ["a"]);
}

#[test]
fn new_folders_and_names() {
    let setup = Setup::ansi(vec![entry("d/a", "a")]);
    let mut make = MakeArchiveDirOperation::new(setup.access(), "d", "new".into());
    complete(&mut make);
    let options = |to: &str| PackOptions {
        rename: Some(to.into()),
        ..PackOptions::default()
    };
    let one = setup.file("one");
    let folder = setup.path("files/folder");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("x"), "x").unwrap();
    for (source, to) in [(&one, "two"), (&folder, "other")] {
        let sources = vec![source.clone()];
        let mut op = MoveInOperation::with_access(setup.access(), "d", sources, options(to));
        complete(&mut op);
        assert!(!source.exists());
    }
    let mut names = setup.names();
    names.sort();
    let mut expected = ["d/a", "d/new/", "d/two", "d/other/", "d/other/x"].map(str::to_owned);
    expected.sort();
    assert_eq!(names, expected);
    assert!(setup.entries().contains(&("d/two".into(), "one".into())));
    let mut op = ArchiveToArchiveOperation::new(
        setup.access(),
        "d",
        strings(&["d/two"]),
        setup.access(),
        "d",
        options("three"),
        true,
    );
    complete(&mut op);
    assert!(setup.names().contains(&"d/three".to_owned()));
    assert!(!setup.names().contains(&"d/two".to_owned()));
}
