// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! No helper is left behind. Alone in its program: it looks at all children
//! of the process.
#![cfg(target_os = "linux")]

mod common;
#[path = "../examples/mock_wcx/script.rs"]
#[allow(dead_code)]
mod script;

use std::{fs, sync::Arc, thread, time::Duration};

use common::*;
use dc_core::Control;
use dc_plugins::{PackerCaps, WcxArchiveSearch, WcxBackend, WcxExtractOperation};
use dc_vfs_archive::{DeleteInArchiveOperation, ExtractOptions};
use dc_vfs_local::search::{SearchQuery, Searcher, TextQuery};
use script::{Act, Change, Changes, Entry, Script};

#[test]
fn no_helper_is_left() {
    let dir = tempfile::tempdir().unwrap();
    for act in [
        Act::Write,
        Act::Fail(13),
        Act::Crash,
        Act::Hang,
        Act::Endless,
    ] {
        let script = Script {
            entries: vec![Entry {
                name: b"one".to_vec(),
                data: b"data".to_vec(),
                act: act.clone(),
                ..Entry::default()
            }],
            ..Script::default()
        };
        let archive = dir.path().join("archive");
        fs::write(&archive, serde_json::to_vec(&script).unwrap()).unwrap();
        let control = Control::new();
        let cancel = matches!(act, Act::Hang | Act::Endless).then(|| {
            let control = control.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(300));
                assert_eq!(children(), 1);
                control.cancel();
            })
        });
        let plugin = plugin(ansi_plugin(), dir.path()).with_grace(Duration::from_millis(200));
        let out = dir.path().join("out");
        let mut op =
            WcxExtractOperation::new(plugin, archive, "", vec![], out, ExtractOptions::default());
        let (asker, _) = recorder(dc_core::ask::Choice::Skip);
        let _ = run_with(&mut op, &control, asker);
        if let Some(cancel) = cancel {
            cancel.join().unwrap();
        }
        assert_eq!(children(), 0, "{act:?}");
        let _ = fs::remove_file(dir.path().join("out/one"));
    }

    // The same while changing an archive.
    for act in [
        Change::Work,
        Change::Fail(16),
        Change::Nothing,
        Change::Crash,
        Change::Hang,
        Change::Endless,
    ] {
        let script = Script {
            entries: vec![Entry {
                name: b"one".to_vec(),
                ..Entry::default()
            }],
            ..Script::default()
        };
        let archive = dir.path().join("archive");
        fs::write(&archive, serde_json::to_vec(&script).unwrap()).unwrap();
        let changes = Changes {
            caps: Some(8),
            act: act.clone(),
            ..Changes::default()
        };
        let json = serde_json::to_vec(&changes).unwrap();
        fs::write(dir.path().join("change.json"), json).unwrap();
        let control = Control::new();
        let cancel = matches!(act, Change::Hang | Change::Endless).then(|| {
            let control = control.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(300));
                assert_eq!(children(), 1);
                control.cancel();
            })
        });
        let plugin = plugin(ansi_plugin(), dir.path()).with_grace(Duration::from_millis(200));
        let backend = Arc::new(WcxBackend::new(plugin));
        let mut op =
            DeleteInArchiveOperation::with_backend(archive, backend, vec!["one".to_owned()]);
        let (asker, _) = recorder(dc_core::ask::Choice::Skip);
        let (result, _) = run_with(&mut op, &control, asker);
        assert_eq!(result.is_ok(), act == Change::Work, "{act:?}");
        if let Some(cancel) = cancel {
            cancel.join().unwrap();
        }
        assert_eq!(children(), 0, "{act:?}");
    }

    // The same while searching inside an archive (ADR-000111).
    let root = dir.path().join("root");
    fs::create_dir(&root).unwrap();
    for act in [
        Act::Write,
        Act::Fail(13),
        Act::Crash,
        Act::Hang,
        Act::Endless,
    ] {
        let script = Script {
            entries: vec![Entry {
                name: b"one".to_vec(),
                data: b"needle".to_vec(),
                act: act.clone(),
                ..Entry::default()
            }],
            ..Script::default()
        };
        fs::write(root.join("a.mock"), serde_json::to_vec(&script).unwrap()).unwrap();
        let control = Control::new();
        let cancel = matches!(act, Act::Hang | Act::Endless).then(|| {
            let control = control.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(300));
                assert_eq!(children(), 1);
                control.cancel();
            })
        });
        let plugin = plugin(ansi_plugin(), dir.path()).with_grace(Duration::from_millis(200));
        let reader = WcxArchiveSearch::new(Arc::new(move |_: &std::path::Path| {
            vec![(plugin.clone(), PackerCaps::SEARCHTEXT)]
        }));
        let searcher = Searcher::new(SearchQuery {
            start: root.clone(),
            archives: true,
            text: Some(TextQuery {
                text: "needle".into(),
                ..TextQuery::default()
            }),
            ..SearchQuery::default()
        })
        .unwrap()
        .with_archives(Arc::new(reader));
        let _ = searcher.run(&control, &mut |_| {});
        if let Some(cancel) = cancel {
            cancel.join().unwrap();
        }
        assert_eq!(children(), 0, "search {act:?}");
    }
}
