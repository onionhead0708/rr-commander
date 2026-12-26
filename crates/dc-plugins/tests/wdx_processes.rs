// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! No helper of a content plugin is left behind, and a folder of bad files
//! does not start one each. Alone in its program: it looks at all children
//! of the process.
#![cfg(target_os = "linux")]

mod common;
#[path = "../examples/mock_wdx/script.rs"]
mod script;
#[path = "common/wdx.rs"]
mod wdx_common;

use std::thread;

use common::children;
use dc_core::Control;
use script::Act;
use wdx_common::*;

#[test]
fn nothing_is_left() {
    for act in [Act::Busy(1), Act::Crash, Act::Hang(8), Act::Endless] {
        let mut mock = wide();
        mock.act("a 0", std::slice::from_ref(&act));
        let control = Control::new();
        thread::scope(|scope| {
            let running = scope.spawn(|| mock.value_with("a", 0, 0, &control));
            if matches!(act, Act::Hang(_) | Act::Endless) {
                wait_for("the call", || mock.has_called("value a 0 0"));
                assert_eq!(children(), 1);
                control.cancel();
            }
            let _ = running.join().unwrap();
        });
        // One helper stays with the session; a broken one is gone.
        let lives = matches!(act, Act::Busy(_) | Act::Hang(_));
        assert_eq!(children(), usize::from(lives), "{act:?}");
        assert_eq!(mock.session.is_running(), lives);
        // An idle one ends when nobody can use it any more.
        drop(mock);
        wait_for("the helper", || children() == 0);
    }

    let mut mock = ansi();
    mock.act("* 0", &[Act::Crash]);
    for file in 0..50 {
        assert!(mock.value(&file.to_string(), 0, 0).is_err());
    }
    let starts = mock.calls().iter().filter(|call| *call == "params").count();
    assert_eq!((starts, children()), (3, 0));

    let mock = ansi();
    mock.info().unwrap();
    assert_eq!(children(), 1);
    mock.session.shutdown();
    assert_eq!(children(), 0);
}
