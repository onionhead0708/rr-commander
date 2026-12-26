// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Double Commander's own search plugin with a stand-in for `locate`, which
//! it looks for on the `PATH`. Alone in its program, as it changes that.
#![cfg(unix)]

mod common;

use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::Path,
    time::{Duration, Instant},
};

use common::helper;
use dc_core::Control;
use dc_plugins::dsx::DsxPlugin;
use dc_vfs_local::search::{SearchError, SearchEvent, SearchQuery, Searcher};

const PLUGIN: &str = "/usr/lib/doublecmd/plugins/dsx/dsxlocate/dsxlocate.dsx";

#[test]
fn locate() {
    if !Path::new(PLUGIN).exists() {
        eprintln!("skipped: {PLUGIN} is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = &dir.path().canonicalize().unwrap();
    let tree = root.join("with space");
    fs::create_dir_all(tree.join("sub.txt/deep")).unwrap();
    for name in ["a.txt", "b.md", "sub.txt/c.txt", "sub.txt/deep/d"] {
        fs::write(tree.join(name), "x").unwrap();
    }
    // As `locate`: patterns match whole paths, and `*` also slashes.
    let program = root.join("bin/locate");
    fs::create_dir(root.join("bin")).unwrap();
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" >>'{0}/args'\n\
         [ -e '{0}/slow' ] && {{ echo >'{0}/waits'; sleep 60; }}\n\
         find '{0}' | while IFS= read -r file; do for mask; do\n\
         case \"$file\" in $mask) echo \"$file\"; break;; esac; done; done\n\
         echo '{0}/with space/gone.txt'\n",
        root.display()
    );
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        root.join("bin").display(),
        std::env::var("PATH").unwrap()
    );
    // SAFETY: the only test of this program, and no other thread runs.
    unsafe { std::env::set_var("PATH", path) };

    let plugin = DsxPlugin::new(PLUGIN.into(), root.clone()).with_helper(helper());
    let search = |masks: &str, control: &Control| {
        let searcher = Searcher::new(SearchQuery {
            start: tree.clone(),
            masks: masks.into(),
            ..SearchQuery::default()
        })
        .unwrap();
        let mut found = Vec::new();
        let result = searcher.run_index(&plugin, true, control, &mut |event| {
            if let SearchEvent::Found { path, .. } = event {
                found.push(path.strip_prefix(&tree).unwrap().display().to_string());
            }
        });
        found.sort();
        (found, result)
    };
    let (found, result) = search("*.txt;b*", &Control::new());
    result.unwrap();
    assert_eq!(found, ["a.txt", "b.md", "sub.txt", "sub.txt/c.txt"]);
    let args = fs::read_to_string(root.join("args")).unwrap();
    assert!(
        args.starts_with(&format!("{}/*.txt\n", tree.display())),
        "{args}"
    );

    // It tells nothing before `locate` has ended, so it cannot be stopped:
    // both are killed.
    fs::write(root.join("slow"), "").unwrap();
    let control = Control::new();
    let (found, result) = std::thread::scope(|scope| {
        let running = scope.spawn(|| search("*", &control));
        let start = Instant::now();
        while !root.join("waits").exists() {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
        control.cancel();
        let result = running.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(20));
        result
    });
    assert!(found.is_empty());
    assert!(matches!(result, Err(SearchError::Aborted)), "{result:?}");
}
