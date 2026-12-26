// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Find Files inside archives of WCX plugins ([`WcxArchiveSearch`]), with
//! the mock plugins and, where installed, Double Commander's own.

mod common;
#[path = "../examples/mock_wcx/script.rs"]
#[allow(dead_code)]
mod script;

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use common::*;
use dc_core::Control;
use dc_plugins::{PackerCaps, WcxArchiveSearch, WcxPlugin};
use dc_vfs_local::search::{
    ArchiveReader, SearchError, SearchEvent, SearchQuery, SearchStats, Searcher, TextQuery,
};
use script::{Act, Entry, Script};
use tempfile::TempDir;

/// A folder to search with `a.mock`, and the plugin's settings apart.
struct Setup {
    dir: TempDir,
    plugin: WcxPlugin,
}

impl Setup {
    fn new(library: PathBuf, script: &Script) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for sub in ["root", "config"] {
            fs::create_dir(dir.path().join(sub)).unwrap();
        }
        let plugin =
            plugin(library, &dir.path().join("config")).with_grace(Duration::from_millis(300));
        let setup = Self { dir, plugin };
        setup.write("a.mock", script);
        setup
    }

    fn write(&self, name: &str, script: &Script) {
        let json = serde_json::to_vec(script).unwrap();
        fs::write(self.root().join(name), json).unwrap();
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("root")
    }

    /// `*.mock` files are read by the plugin, which is configured with
    /// `caps`.
    fn reader(&self, caps: PackerCaps) -> WcxArchiveSearch {
        reader(vec![(self.plugin.clone(), caps)]).with_temp_dir(self.temp())
    }

    /// Where entries are extracted to; must be empty after each search.
    fn temp(&self) -> PathBuf {
        let temp = self.dir.path().join("temp");
        let _ = fs::create_dir(&temp);
        temp
    }

    fn assert_clean(&self) {
        let left: Vec<_> = fs::read_dir(self.temp()).unwrap().flatten().collect();
        assert!(left.is_empty(), "{left:?}");
    }
}

fn reader(plugins: Vec<(WcxPlugin, PackerCaps)>) -> WcxArchiveSearch {
    WcxArchiveSearch::new(Arc::new(move |path: &Path| {
        if path.extension().is_some_and(|e| e == "mock") {
            plugins.clone()
        } else {
            Vec::new()
        }
    }))
}

fn file(name: &str, data: &str) -> Entry {
    Entry {
        name: name.into(),
        data: data.into(),
        attr: 0o100644,
        ..Entry::default()
    }
}

fn dir(name: &str) -> Entry {
    Entry {
        name: name.into(),
        attr: 0o040755,
        ..Entry::default()
    }
}

fn script(entries: Vec<Entry>) -> Script {
    Script {
        entries,
        ..Script::default()
    }
}

fn text(text: &str) -> Option<TextQuery> {
    Some(TextQuery {
        text: text.into(),
        ..TextQuery::default()
    })
}

/// Searches `root` for `masks` (and `text`) inside archives; the matches
/// as `archive:inner`, sorted, and the stats.
fn search(
    root: &Path,
    reader: WcxArchiveSearch,
    masks: &str,
    text: Option<TextQuery>,
    control: &Control,
) -> (Result<SearchStats, SearchError>, Vec<String>) {
    let searcher = Searcher::new(SearchQuery {
        start: root.to_owned(),
        masks: masks.into(),
        archives: true,
        text,
        ..SearchQuery::default()
    })
    .unwrap()
    .with_archives(Arc::new(reader));
    let mut found = Vec::new();
    let result = searcher.run(control, &mut |event| {
        if let SearchEvent::Found {
            path,
            inner: Some(inner),
            ..
        } = event
        {
            let archive = path.file_name().unwrap().to_string_lossy().into_owned();
            found.push(format!("{archive}:{inner}"));
        }
    });
    found.sort();
    (result, found)
}

fn sample() -> Vec<Entry> {
    vec![
        dir("docs/"),
        file("docs/note.txt", "a needle in here"),
        file("docs/plain.txt", "nothing"),
        file("other.txt", "NEEDLE too"),
        file("data.bin", "needle"),
    ]
}

#[test]
fn names_are_found_with_both_kinds_of_plugins() {
    for library in [ansi_plugin(), wide_plugin()] {
        let setup = Setup::new(library, &script(sample()));
        let reader = setup.reader(PackerCaps::MULTIPLE);
        assert!(reader.is_archive(&setup.root().join("a.mock")));
        assert!(!reader.is_archive(&setup.root().join("a.zip")));
        let (result, found) = search(&setup.root(), reader, "*.txt", None, &Control::new());
        let stats = result.unwrap();
        assert_eq!(
            found,
            [
                "a.mock:docs/note.txt",
                "a.mock:docs/plain.txt",
                "a.mock:other.txt"
            ]
        );
        assert_eq!(stats.errors, 0);
        // Folders are entries too; implied ones are not.
        let (_, found) = search(
            &setup.root(),
            setup.reader(PackerCaps::MULTIPLE),
            "docs",
            None,
            &Control::new(),
        );
        assert_eq!(found, ["a.mock:docs"]);
    }
}

#[test]
fn text_is_found_in_the_data() {
    for library in [ansi_plugin(), wide_plugin()] {
        let mut entries = sample();
        // Never extracted: their names do not match.
        entries.push(Entry {
            act: Act::Crash,
            ..file("crash.dat", "needle")
        });
        entries.push(Entry {
            act: Act::Fail(abi_code()),
            ..file("fail.dat", "needle")
        });
        let setup = Setup::new(library, &script(entries));
        let caps = PackerCaps::MULTIPLE | PackerCaps::SEARCHTEXT;
        let (result, found) = search(
            &setup.root(),
            setup.reader(caps),
            "*.txt",
            text("needle"),
            &Control::new(),
        );
        assert_eq!(result.unwrap().errors, 0);
        assert_eq!(found, ["a.mock:docs/note.txt", "a.mock:other.txt"]);
        // Not containing it.
        let searcher = Searcher::new(SearchQuery {
            start: setup.root(),
            masks: "*.txt".into(),
            archives: true,
            text: Some(TextQuery {
                text: "needle".into(),
                not_containing: true,
                ..TextQuery::default()
            }),
            ..SearchQuery::default()
        })
        .unwrap()
        .with_archives(Arc::new(setup.reader(caps)));
        let mut found = Vec::new();
        searcher
            .run(&Control::new(), &mut |event| {
                if let SearchEvent::Found {
                    inner: Some(inner), ..
                } = event
                {
                    found.push(inner);
                }
            })
            .unwrap();
        assert_eq!(found, ["docs/plain.txt"]);
        setup.assert_clean();
    }
}

/// `E_EREAD`.
fn abi_code() -> i32 {
    dc_plugins::abi::E_EREAD
}

#[test]
fn a_failing_entry_is_an_error_of_its_own() {
    let entries = vec![
        Entry {
            act: Act::Fail(abi_code()),
            ..file("fail.txt", "needle")
        },
        Entry {
            act: Act::Nothing,
            ..file("nothing.txt", "needle")
        },
        Entry {
            act: Act::Link("/etc/hostname".into()),
            ..file("link.txt", "needle")
        },
        file("good.txt", "needle"),
    ];
    let setup = Setup::new(ansi_plugin(), &script(entries));
    let caps = PackerCaps::SEARCHTEXT;
    let (result, found) = search(
        &setup.root(),
        setup.reader(caps),
        "*",
        text("needle"),
        &Control::new(),
    );
    assert_eq!(found, ["a.mock:good.txt"]);
    assert_eq!(result.unwrap().errors, 3);
    setup.assert_clean();
}

#[test]
fn without_searchtext_the_plugin_is_not_used_for_text() {
    let setup = Setup::new(ansi_plugin(), &script(sample()));
    // A plugin that cannot load would be an error: it is not started.
    let missing = plugin(
        setup.dir.path().join("missing.wcx"),
        &setup.dir.path().join("config"),
    );
    let (result, found) = search(
        &setup.root(),
        reader(vec![(missing.clone(), PackerCaps::MULTIPLE)]),
        "*.txt",
        text("needle"),
        &Control::new(),
    );
    assert_eq!(result.unwrap().errors, 0);
    assert!(found.is_empty(), "{found:?}");
    let (result, _) = search(
        &setup.root(),
        reader(vec![(missing, PackerCaps::MULTIPLE)]),
        "*.txt",
        None,
        &Control::new(),
    );
    assert_eq!(result.unwrap().errors, 1);
    let (result, found) = search(
        &setup.root(),
        setup.reader(PackerCaps::MULTIPLE),
        "*.txt",
        text("needle"),
        &Control::new(),
    );
    assert_eq!(result.unwrap().errors, 0);
    assert!(found.is_empty(), "{found:?}");
    // Names it still finds.
    let (_, found) = search(
        &setup.root(),
        setup.reader(PackerCaps::MULTIPLE),
        "other.txt",
        None,
        &Control::new(),
    );
    assert_eq!(found, ["a.mock:other.txt"]);
    // The next plugin for the extension that can.
    let wide = plugin(wide_plugin(), &setup.dir.path().join("config"));
    let reader = reader(vec![
        (setup.plugin.clone(), PackerCaps::MULTIPLE),
        (wide, PackerCaps::SEARCHTEXT),
    ]);
    let (_, found) = search(
        &setup.root(),
        reader,
        "*.txt",
        text("needle"),
        &Control::new(),
    );
    assert_eq!(found, ["a.mock:docs/note.txt", "a.mock:other.txt"]);
}

#[test]
fn many_entries() {
    let entries: Vec<_> = (0..3000)
        .map(|i| file(&format!("d{}/f{i:04}.txt", i % 10), &format!("n{i} x")))
        .collect();
    let setup = Setup::new(ansi_plugin(), &script(entries));
    let (result, found) = search(
        &setup.root(),
        setup.reader(PackerCaps::SEARCHTEXT),
        "*.txt",
        None,
        &Control::new(),
    );
    assert_eq!(result.unwrap().found, 3000);
    assert_eq!(found.len(), 3000);
    let (result, found) = search(
        &setup.root(),
        setup.reader(PackerCaps::SEARCHTEXT),
        "f0*.txt",
        text("n777 "),
        &Control::new(),
    );
    assert_eq!(result.unwrap().errors, 0);
    assert_eq!(found, ["a.mock:d7/f0777.txt"]);
    setup.assert_clean();
}

#[test]
fn several_archives_and_a_cancel_in_between() {
    let setup = Setup::new(ansi_plugin(), &script(sample()));
    setup.write("b.mock", &script(sample()));
    let control = Control::new();
    let searcher = Searcher::new(SearchQuery {
        start: setup.root(),
        masks: "*.txt".into(),
        archives: true,
        ..SearchQuery::default()
    })
    .unwrap()
    .with_archives(Arc::new(setup.reader(PackerCaps::MULTIPLE)));
    let mut found = 0;
    let result = searcher.run(&control, &mut |event| {
        if matches!(event, SearchEvent::Found { .. }) {
            found += 1;
            control.cancel();
        }
    });
    assert!(matches!(result, Err(SearchError::Aborted)), "{result:?}");
    assert_eq!(found, 1);
}

/// Cancels `control` after a while.
fn cancel_soon(control: &Control) -> thread::JoinHandle<()> {
    let control = control.clone();
    thread::spawn(move || {
        // Starting programs takes Windows longer.
        let after = if cfg!(windows) { 2000 } else { 400 };
        thread::sleep(Duration::from_millis(after));
        control.cancel();
    })
}

/// The plugin writes only when the archive is closed.
#[test]
fn a_plugin_that_writes_at_the_end() {
    let setup = Setup::new(
        ansi_plugin(),
        &Script {
            late: true,
            ..script(vec![
                file("a.txt", "needle"),
                file("b.txt", "hay"),
                file("d/c.txt", "a needle"),
            ])
        },
    );
    let (result, found) = search(
        &setup.root(),
        setup.reader(PackerCaps::SEARCHTEXT),
        "*",
        text("needle"),
        &Control::new(),
    );
    result.unwrap();
    assert_eq!(found, ["a.mock:a.txt", "a.mock:d/c.txt"]);
    setup.assert_clean();
}

#[test]
fn a_hanging_plugin_is_ended_by_a_cancel() {
    // While it extracts.
    let entries = vec![
        file("first.txt", "needle"),
        Entry {
            act: Act::Hang,
            ..file("hang.txt", "needle")
        },
        file("last.txt", "needle"),
    ];
    let setup = Setup::new(ansi_plugin(), &script(entries));
    let control = Control::new();
    let cancel = cancel_soon(&control);
    let start = Instant::now();
    let (result, found) = search(
        &setup.root(),
        setup.reader(PackerCaps::SEARCHTEXT),
        "*",
        text("needle"),
        &control,
    );
    assert!(matches!(result, Err(SearchError::Aborted)), "{result:?}");
    assert_eq!(found, ["a.mock:first.txt"]);
    assert!(start.elapsed() < Duration::from_secs(7));
    cancel.join().unwrap();
    setup.assert_clean();

    // While it lists.
    setup.write(
        "a.mock",
        &Script {
            hang_in_list: true,
            ..script(vec![file("one.txt", "1"), file("two.txt", "2")])
        },
    );
    let control = Control::new();
    let cancel = cancel_soon(&control);
    let start = Instant::now();
    let (result, found) = search(
        &setup.root(),
        setup.reader(PackerCaps::SEARCHTEXT),
        "*",
        None,
        &control,
    );
    // The archive was the last file: the search may end before it looks
    // at the control again. The cancel is no error of the archive.
    assert!(
        matches!(
            result,
            Err(SearchError::Aborted) | Ok(SearchStats { errors: 0, .. })
        ),
        "{result:?}"
    );
    assert!(found.is_empty());
    assert!(start.elapsed() < Duration::from_secs(7));
    cancel.join().unwrap();
}

#[test]
fn a_crashing_plugin_ends_only_its_archive() {
    let entries = vec![
        file("first.txt", "needle"),
        Entry {
            act: Act::Crash,
            ..file("crash.txt", "needle")
        },
        file("last.txt", "needle"),
    ];
    let setup = Setup::new(ansi_plugin(), &script(entries));
    setup.write(
        "b.mock",
        &Script {
            crash_in_list: true,
            ..script(vec![file("one.txt", "needle"), file("two.txt", "needle")])
        },
    );
    setup.write("c.mock", &script(vec![file("fine.txt", "needle")]));
    let (result, found) = search(
        &setup.root(),
        setup.reader(PackerCaps::SEARCHTEXT),
        "*.txt",
        text("needle"),
        &Control::new(),
    );
    assert_eq!(found, ["a.mock:first.txt", "c.mock:fine.txt"]);
    assert_eq!(result.unwrap().errors, 2);
    setup.assert_clean();
    // Names only.
    let (result, found) = search(
        &setup.root(),
        setup.reader(PackerCaps::SEARCHTEXT),
        "*.txt",
        None,
        &Control::new(),
    );
    assert_eq!(
        found,
        [
            "a.mock:crash.txt",
            "a.mock:first.txt",
            "a.mock:last.txt",
            "c.mock:fine.txt"
        ]
    );
    assert_eq!(result.unwrap().errors, 1);
}

/// Double Commander's zip plugin, if installed, on an archive made by
/// `zip`.
#[test]
fn real_zip_plugin() {
    let path = PathBuf::from("/usr/lib/doublecmd/plugins/wcx/zip/zip.wcx");
    if !path.exists() {
        eprintln!("skipped: {} is not installed", path.display());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    for sub in ["config", "root", "files/docs"] {
        fs::create_dir_all(dir.path().join(sub)).unwrap();
    }
    let files = dir.path().join("files");
    fs::write(files.join("docs/note.txt"), "a needle here").unwrap();
    fs::write(files.join("other.txt"), "nothing").unwrap();
    let archive = dir.path().join("root/a.zip");
    let status = Command::new("zip")
        .arg("-qr")
        .arg(&archive)
        .arg(".")
        .current_dir(&files)
        .status();
    if !status.is_ok_and(|s| s.success()) {
        eprintln!("skipped: no zip program");
        return;
    }
    let plugin = plugin(path, &dir.path().join("config"));
    let caps = plugin.info(&Control::new()).unwrap().caps;
    let reader = |caps: PackerCaps| {
        let plugin = plugin.clone();
        WcxArchiveSearch::new(Arc::new(move |path: &Path| {
            if path.extension().is_some_and(|e| e == "zip") {
                vec![(plugin.clone(), caps)]
            } else {
                Vec::new()
            }
        }))
    };
    let root = dir.path().join("root");
    let (result, found) = search(&root, reader(caps), "*.txt", None, &Control::new());
    assert_eq!(result.unwrap().errors, 0);
    assert_eq!(found, ["a.zip:docs/note.txt", "a.zip:other.txt"]);
    let (result, found) = search(
        &root,
        reader(caps),
        "*.txt",
        text("needle"),
        &Control::new(),
    );
    assert_eq!(result.unwrap().errors, 0);
    if caps.contains(PackerCaps::SEARCHTEXT) {
        assert_eq!(found, ["a.zip:docs/note.txt"]);
    } else {
        assert!(found.is_empty());
    }
    // The flag as the user may set it in the configuration.
    let caps = caps | PackerCaps::SEARCHTEXT;
    let (result, found) = search(
        &root,
        reader(caps),
        "*.txt",
        text("needle"),
        &Control::new(),
    );
    assert_eq!(result.unwrap().errors, 0);
    assert_eq!(found, ["a.zip:docs/note.txt"]);
}
