// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The plugin host against the plugins in Double Commander's download for
//! 64-bit Windows. `DBLCMDR_DC_DIR` says where it is unpacked; without it the
//! tests are skipped with a message. The plugins get a temporary directory
//! for their settings.
#![cfg(windows)]

mod common;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use common::*;
use dc_core::{Control, FileSource as _, operation::Operation};
use dc_plugins::{
    WcxBackend, WcxExtractOperation, WcxFileSource, WcxPlugin, WcxTestOperation,
    wdx::{WdxPlugin, WdxSession},
    wfx::{WfxFileSource, WfxPlugin, WfxSession},
};
use dc_vfs_archive::{DeleteInArchiveOperation, ExtractOptions, PackOperation, PackOptions};
use tempfile::TempDir;

const NAMES: [&str; 4] = ["one.txt", "größe ä.txt", "日本.txt", "sub/deep.txt"];

fn installed(kind: &str, name: &str) -> Option<PathBuf> {
    let Some(dir) = std::env::var_os("DBLCMDR_DC_DIR") else {
        eprintln!("skipped: DBLCMDR_DC_DIR is not set");
        return None;
    };
    let path = Path::new(&dir).join(format!("plugins/{kind}/{name}/{name}.{kind}"));
    assert!(path.exists(), "{}", path.display());
    Some(path)
}

struct Real {
    dir: TempDir,
    plugin: WcxPlugin,
}

impl Real {
    fn new(name: &str) -> Option<Self> {
        let path = installed("wcx", name)?;
        let dir = tempfile::tempdir().unwrap();
        for sub in ["config", "out", "files/tree/sub"] {
            fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        for name in NAMES {
            let path = dir.path().join("files/tree").join(name);
            fs::write(&path, format!("contents of {name}")).unwrap();
            set_time(&path, at(1_700_000_000));
        }
        let plugin = plugin(path, &dir.path().join("config"));
        Some(Self { dir, plugin })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn paths(&self, archive: &Path) -> Vec<String> {
        let source = WcxFileSource::open(self.plugin.clone(), archive).unwrap();
        let index = source.index().unwrap();
        let mut paths: Vec<_> = index.items().iter().map(|i| i.path.clone()).collect();
        paths.sort();
        paths
    }

    fn backend(&self) -> Arc<WcxBackend> {
        Arc::new(WcxBackend::new(self.plugin.clone()))
    }

    /// Packs, lists, tests, extracts and deletes.
    fn round_trip(&self, archive: &str) {
        let archive = self.path(archive);
        let done = |op: &mut dyn Operation| {
            let asker = |q: &dc_core::Question| -> dc_core::Answer { panic!("{q:?}") };
            let (result, _) = run_phases(op, &Control::new(), Box::new(asker));
            assert!(result.unwrap().complete);
        };
        done(&mut PackOperation::with_backend(
            archive.clone(),
            self.backend(),
            "",
            vec![self.path("files/tree")],
            PackOptions::default(),
        ));
        let mut all: Vec<String> = NAMES.iter().map(|n| format!("tree/{n}")).collect();
        all.extend(["tree".to_owned(), "tree/sub".to_owned()]);
        all.sort();
        assert_eq!(self.paths(&archive), all);
        done(&mut WcxTestOperation::new(
            self.plugin.clone(),
            vec![archive.clone()],
        ));
        done(&mut WcxExtractOperation::new(
            self.plugin.clone(),
            archive.clone(),
            "",
            vec![],
            self.path("out"),
            ExtractOptions::default(),
        ));
        for name in NAMES {
            let out = self.path("out/tree").join(name);
            let text = fs::read_to_string(&out).unwrap();
            assert_eq!(text, format!("contents of {name}"));
            let modified = fs::metadata(&out).unwrap().modified().unwrap();
            let off = modified
                .duration_since(at(1_700_000_000 - 2))
                .unwrap()
                .as_secs();
            assert!(off <= 4, "{name}: {off} s");
        }
        done(&mut DeleteInArchiveOperation::with_backend(
            archive.clone(),
            self.backend(),
            vec!["tree/größe ä.txt".into(), "tree/sub".into()],
        ));
        assert_eq!(
            self.paths(&archive),
            ["tree", "tree/one.txt", "tree/日本.txt"]
        );
    }
}

#[test]
fn zip() {
    let Some(real) = Real::new("zip") else { return };
    real.round_trip("ä.zip");
}

#[test]
fn seven_zip() {
    let Some(real) = Real::new("sevenzip") else {
        return;
    };
    real.round_trip("ä.7z");
}

#[test]
fn the_others_load() {
    for name in ["base64", "rpm", "unrar"] {
        let Some(real) = Real::new(name) else { return };
        let info = real.plugin.info(&Control::new()).unwrap();
        eprintln!("{name}: {info:?}");
        // No archive: an error, and no crash.
        let err = WcxFileSource::open(real.plugin.clone(), &real.path("files/tree/one.txt"))
            .and_then(|source| source.index());
        let err = format!("{:?}", err.map(|index| index.items().len()));
        assert!(!err.contains("Crashed"), "{name}: {err}");
    }
}

#[test]
fn content_plugins() {
    for name in ["audioinfo", "deb_wdx", "rpm_wdx"] {
        let Some(path) = installed("wdx", name) else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ä.mp3");
        fs::write(&file, [0xffu8; 5000]).unwrap();
        let plugin = WdxPlugin::new(path, dir.path().to_owned()).with_helper(helper());
        let session = WdxSession::new(plugin);
        let info = session.info(&Control::new()).unwrap();
        assert!(!info.fields.is_empty(), "{name}");
        session.value(&file, 0, 0, &Control::new()).unwrap();
        assert!(session.is_running(), "{name}");
    }
}

/// There are no connections, so nothing goes to a network.
#[test]
fn ftp_root() {
    let Some(path) = installed("wfx", "ftp") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let plugin = WfxPlugin::new(path, dir.path().to_owned(), "FTP").with_helper(helper());
    let info = plugin.info(&Control::new()).unwrap();
    assert!(info.get && info.put && info.delete);
    let session = WfxSession::new(plugin);
    let source = WfxFileSource::new(session.clone());
    let listing = source.list(Path::new("/"), 100).unwrap();
    let entries: Vec<_> = listing.flat_map(|batch| batch.unwrap()).collect();
    assert!(!entries.is_empty());
    session.shutdown();
    assert!(!session.is_running());
}
