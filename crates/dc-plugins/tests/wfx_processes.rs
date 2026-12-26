// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! No helper of a file system plugin is left behind, nor what it started.
//! Alone in its program: it looks at all children of the process.
#![cfg(target_os = "linux")]

mod common;
#[path = "../examples/mock_wfx/script.rs"]
#[allow(dead_code)]
mod script;
#[path = "common/wfx.rs"]
mod wfx_common;

use std::{fs, path::Path, thread};

use common::{children, recorder, run_with};
use dc_core::{Control, ask::Choice};
use dc_plugins::wfx::WfxDownloadOperation;
use dc_vfs_local::CopyOptions;
use script::Act;
use wfx_common::*;

/// Whether the process runs: gone or only waiting to be reaped is not.
fn runs(pid: &str) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| !stat.rsplit_once(") ").unwrap().1.starts_with('Z'))
}

#[test]
fn nothing_is_left() {
    for act in [Act::Busy(1), Act::Crash, Act::Hang, Act::Endless] {
        let mut mock = wide();
        fs::write(mock.there("a"), "data").unwrap();
        mock.act("get /a", &[Act::Spawn, act.clone()]);
        let control = Control::new();
        thread::scope(|scope| {
            let mock = &mock;
            let running = scope.spawn(|| {
                let mut op = WfxDownloadOperation::new(
                    mock.session.clone(),
                    Path::new("/"),
                    names(&["a"]),
                    mock.here(""),
                    None,
                    false,
                    CopyOptions::default(),
                );
                run_with(&mut op, &control, recorder(Choice::Skip).0).0
            });
            if matches!(act, Act::Hang | Act::Endless) {
                wait_for("the call", || mock.has_called("get /a"));
                assert_eq!(children(), 1);
                control.cancel();
            }
            let _ = running.join().unwrap();
        });
        let spawned = mock.calls_of(&["spawned"]).remove(0);
        let pid = spawned.strip_prefix("spawned ").unwrap();
        // One helper stays with the session; a broken one is gone.
        let lives = matches!(act, Act::Busy(_) | Act::Hang);
        assert_eq!(children(), usize::from(lives), "{act:?}");
        assert_eq!(mock.session.is_running(), lives);
        if !lives {
            wait_for("the program it started", || !runs(pid));
        }
        // An idle one ends when nobody can use it any more.
        drop(mock);
        wait_for("the helper", || children() == 0);
        // A plugin that ends in order may leave programs running.
        if runs(pid) {
            assert!(lives);
            let _ = std::process::Command::new("kill").arg(pid).status();
        }
    }

    // For information only, and after a shutdown.
    let mock = ansi();
    mock.session.plugin().info(&Control::new()).unwrap();
    assert_eq!(children(), 0);
    mock.list("/").unwrap();
    assert_eq!(children(), 1);
    mock.session.shutdown();
    assert_eq!(children(), 0);
}
