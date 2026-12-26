// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Content fields, proposed columns and icons of file system plugins.

mod common;
#[path = "../examples/mock_wfx/script.rs"]
mod script;
#[path = "common/wfx.rs"]
mod wfx_common;

use std::{
    fs, io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use dc_core::Control;
use dc_plugins::{
    PluginError,
    wdx::{FieldKind, Value, abi::*},
    wfx::{Icon, ViewColumn, abi::*},
};
use script::{Act, IconReply};
use wfx_common::*;

/// Longer than anything takes that is not stopped.
const LONG: Duration = Duration::from_secs(60);
const SHORT: Duration = Duration::from_millis(150);

fn text(text: &str) -> Value {
    Value::Text(text.to_owned())
}

fn value(mock: &Mock, path: &str, field: usize, unit: i32) -> Result<Value, PluginError> {
    value_with(mock, path, (field, unit), LONG, &Control::new())
}

fn value_with(
    mock: &Mock,
    path: &str,
    field: (usize, i32),
    limit: Duration,
    control: &Control,
) -> Result<Value, PluginError> {
    let path = Path::new(path);
    let mut values = mock.session.values(path, &[field], limit, control)?;
    assert_eq!(values.len(), 1);
    Ok(values.remove(0))
}

fn icon(mock: &Mock, path: &str, is_dir: bool) -> Result<Icon, PluginError> {
    mock.session
        .icon(Path::new(path), is_dir, 32, LONG, &Control::new())
}

fn is_cancelled<T: std::fmt::Debug>(result: Result<T, PluginError>) {
    let err = result.unwrap_err();
    assert!(matches!(err, PluginError::Cancelled), "{err}");
}

#[test]
fn fields() {
    for mut mock in [wide(), ansi()] {
        mock.script.detect = " EXT=\"TXT\" ".into();
        mock.write();
        for info in [
            mock.session.plugin().info(&Control::new()).unwrap(),
            mock.session.info(&Control::new()).unwrap(),
        ] {
            assert!(info.icons);
            let content = info.content.unwrap();
            assert_eq!(content.detect, "EXT=\"TXT\"");
            let fields: Vec<_> = content
                .fields
                .iter()
                .map(|field| (&*field.name, field.kind, field.units.join(" ")))
                .collect();
            assert_eq!(
                fields,
                [
                    ("Kind", FieldKind::Text, String::new()),
                    ("Size", FieldKind::Int, "bytes kB MB".to_owned()),
                    ("Changed", FieldKind::DateTime, String::new()),
                ]
            );
        }
        // The parameters before and after `FsInit`, the view only after it.
        assert_eq!(
            mock.content_calls(),
            [
                "params",
                "fields 3",
                "unloading",
                "params",
                "params",
                "fields 3",
                "view"
            ]
        );
        mock.session.shutdown();
        assert_eq!(mock.content_calls(), ["unloading"]);
    }
}

#[test]
fn values() {
    for mut mock in [wide(), ansi()] {
        fs::create_dir(mock.there("dir ü")).unwrap();
        fs::write(mock.there("dir ü/ä €.tür"), [b'x'; 5000]).unwrap();
        let time = common::at(1_700_000_000);
        common::set_time(mock.there("dir ü/ä €.tür"), time);
        let values = mock
            .session
            .values(
                Path::new("/x/../dir ü/ä €.tür"),
                &[(0, 0), (1, 0), (1, 1), (2, 0), (1, 2)],
                LONG,
                &Control::new(),
            )
            .unwrap();
        assert_eq!(
            values,
            [
                text("tür file"),
                Value::Int(5000),
                Value::Int(4),
                Value::DateTime(time),
                Value::Int(0),
            ]
        );
        assert_eq!(value(&mock, "/dir ü/", 0, 0).unwrap(), text("folder"));
        assert_eq!(value(&mock, "/dir ü", 1, 0).unwrap(), Value::Empty);
        assert_eq!(value(&mock, "/missing", 0, 0).unwrap(), Value::Empty);
        // Not now, or only if the user asks.
        for code in [FT_DELAYED, FT_ONDEMAND, FT_NOTSUPPORTED, 99] {
            let raw = (code, b"text".to_vec());
            mock.script.values.insert("/dir ü 0 0".into(), raw);
            mock.write();
            assert_eq!(value(&mock, "/dir ü", 0, 0).unwrap(), Value::Empty);
        }
        // Nothing to ask.
        mock.calls();
        let none = mock
            .session
            .values(Path::new("/a"), &[], LONG, &Control::new());
        assert!(none.unwrap().is_empty());
        for (field, unit) in [(3, 0), (0, 1), (1, 3), (1, -1)] {
            match value(&mock, "/dir ü", field, unit) {
                Err(PluginError::Failed { kind, .. }) => {
                    assert_eq!(kind, io::ErrorKind::InvalidInput);
                }
                other => panic!("{other:?}"),
            }
        }
        let long = format!("/{}", "x".repeat(4096));
        let err = value(&mock, &long, 0, 0).unwrap_err();
        assert!(matches!(err, PluginError::Path { .. }), "{err}");
        assert!(mock.calls().is_empty());
        assert!(mock.session.is_running());
    }
}

#[test]
fn proposed_columns() {
    let column = |title: &str, func: &str, width, right| ViewColumn {
        title: title.into(),
        func: func.into(),
        width,
        right,
    };
    for mut mock in [wide(), ansi()] {
        let before = mock.session.plugin().info(&Control::new()).unwrap();
        assert!(before.default_view.is_empty());
        let view = |mock: &Mock| {
            mock.session.shutdown();
            mock.session.info(&Control::new()).unwrap();
            // A new one: the session keeps what the last helper said.
            mock.list("/").unwrap();
            mock.session.known_info().unwrap().default_view
        };
        assert_eq!(
            view(&mock),
            [
                column("", "[DC().GETFILENAMENOEXT{}]", 200, false),
                column("", "[DC().GETFILEEXT{}]", 50, false),
                column("Kind", "[Plugin(FS).Kind{}]", 100, false),
                column("Size (kB)", "[Plugin(FS).Size{kB}]", 80, true),
                column("Changed", "[Plugin(FS).Changed{}]", 130, false),
                column("Attributes", "[DC().GETFILEATTR{}]", 90, false),
            ]
        );
        mock.script.view =
            Some([r"[=<fs>.Größe.€]\nx", r"Größe \\ €", "10,20,-30,40,50", ""].map(str::to_owned));
        mock.write();
        assert_eq!(
            view(&mock)[2..],
            [column(r"Größe \ €", "[Plugin(FS).Größe{€}]", 30, true)]
        );
        // One long number is the width of the name.
        mock.script.unterminated = true;
        mock.write();
        assert_eq!(
            view(&mock),
            [column("", "[DC().GETFILENAMENOEXT{}]", 2000, false)]
        );
        mock.script.no_view = true;
        mock.write();
        assert!(view(&mock).is_empty());
    }
}

#[test]
fn icons() {
    let local = if cfg!(windows) {
        r"C:\icons\ä.png"
    } else {
        "/icons/ä.png"
    };
    for mut mock in [wide(), ansi()] {
        // The usual ones: the folders' has a name.
        let Icon::Picture { name, data } = icon(&mock, "/ä", true).unwrap() else {
            panic!()
        };
        assert_eq!(name.as_deref(), Some("mock-folder"));
        assert!(data.starts_with(b"\x89PNG\r\n\x1a\n"));
        let small = mock
            .session
            .icon(Path::new("/b.c"), false, 16, LONG, &Control::new())
            .unwrap();
        assert!(matches!(small, Icon::Picture { name: None, .. }));
        assert_eq!(icon(&mock, "/ä/b", false).unwrap(), Icon::Default);
        assert_eq!(icon(&mock, "/", true).unwrap(), Icon::Default);
        assert_eq!(
            mock.calls_of(&["icon"]),
            [
                "icon-flags 2 32",
                "icon /ä/",
                "icon-free",
                "icon-flags 3 16",
                "icon /b.c",
                "icon-free",
                "icon-flags 2 32",
                "icon /ä/b",
                "icon-flags 2 32",
                "icon /",
            ]
        );

        let all: Vec<u8> = (0..=255).collect();
        let binary = IconReply {
            code: FS_ICON_EXTRACTED_DESTROY,
            format: FS_ICON_FORMAT_BINARY,
            data: Some(all.clone()),
            ..IconReply::default()
        };
        let picture = |name: Option<&str>, data: &[u8]| Icon::Picture {
            name: name.map(str::to_owned),
            data: data.to_owned(),
        };
        let file = |name: Option<&str>| IconReply {
            format: FS_ICON_FORMAT_FILE,
            name: name.map(str::to_owned),
            ..binary.clone()
        };
        let limit = 1024 * 1024;
        // The reply, what becomes of it, and how often it is freed.
        let cases = [
            (binary.clone(), picture(None, &all), 1),
            (
                IconReply {
                    code: FS_ICON_EXTRACTED,
                    name: Some("schön".into()),
                    ..binary.clone()
                },
                picture(Some("schön"), &all),
                0,
            ),
            (
                IconReply {
                    no_free: true,
                    ..binary.clone()
                },
                picture(None, &all),
                0,
            ),
            (
                IconReply {
                    size: Some(limit),
                    data: Some(vec![]),
                    ..binary.clone()
                },
                picture(None, &vec![0; limit]),
                1,
            ),
            (
                IconReply {
                    size: Some(limit + 1),
                    ..binary.clone()
                },
                Icon::Default,
                1,
            ),
            (
                IconReply {
                    size: Some(0),
                    ..binary.clone()
                },
                Icon::Default,
                1,
            ),
            (
                IconReply {
                    data: None,
                    ..binary.clone()
                },
                Icon::Default,
                0,
            ),
            // The data is nothing that may be freed, whatever the code says.
            (file(Some(local)), Icon::File(PathBuf::from(local)), 0),
            (file(Some("icons/a.png")), Icon::Default, 0),
            (file(Some("")), Icon::Default, 0),
            (file(None), Icon::Default, 0),
            (
                IconReply {
                    format: FS_ICON_FORMAT_HICON,
                    ..binary.clone()
                },
                Icon::Default,
                0,
            ),
            (
                IconReply {
                    format: 77,
                    ..binary.clone()
                },
                Icon::Default,
                0,
            ),
            (
                IconReply {
                    code: FS_ICON_DELAYED,
                    ..binary.clone()
                },
                Icon::Delayed,
                0,
            ),
            (
                IconReply {
                    code: FS_ICON_USEDEFAULT,
                    ..binary.clone()
                },
                Icon::Default,
                0,
            ),
            (
                IconReply {
                    code: -1,
                    ..binary.clone()
                },
                Icon::Default,
                0,
            ),
        ];
        for (reply, expected, freed) in cases {
            let what = format!("{} {} {:?}", reply.code, reply.format, reply.size);
            mock.script.icons.insert("/a".into(), reply);
            mock.write();
            // Not with `assert_eq`: they are long.
            assert!(icon(&mock, "/a", false).unwrap() == expected, "{what}");
            assert_eq!(mock.calls_of(&["icon-free"]).len(), freed, "{what}");
        }
        let logged = mock.logged.lock().unwrap().clone();
        assert_eq!(logged.len(), 1, "{logged:?}");
        assert!(logged[0].1.contains("1048577 bytes"), "{logged:?}");
        assert!(mock.session.is_running());
    }
}

#[test]
fn a_limit_stops_a_value() {
    for mut mock in [wide(), ansi()] {
        fs::write(mock.there("a"), "").unwrap();
        mock.list("/").unwrap();
        mock.calls();
        for (act, survives) in [(Act::UntilStop, true), (Act::Endless, false)] {
            mock.act("value /a 0 0", &[act]);
            let start = Instant::now();
            is_cancelled(value_with(&mock, "/a", (0, 0), SHORT, &Control::new()));
            assert!(start.elapsed() >= SHORT && start.elapsed() < Duration::from_secs(10));
            assert_eq!(mock.session.is_running(), survives);
            assert!(mock.has_called("stop /a"));
            mock.act("value /a 0 0", &[]);
            mock.calls();
            assert_eq!(value(&mock, "/a", 0, 0).unwrap(), text("file"));
            assert_eq!(mock.calls_of(&["init"]).is_empty(), survives);
        }
    }
}

#[test]
fn a_limit_ends_an_icon() {
    let mut mock = wide();
    mock.list("/").unwrap();
    // A plugin that asks whether to go on is told to stop.
    for (act, survives) in [(Act::Hang, true), (Act::Endless, false)] {
        mock.act("icon /a", &[act]);
        let control = Control::new();
        is_cancelled(
            mock.session
                .icon(Path::new("/a"), false, 32, SHORT, &control),
        );
        assert_eq!(mock.session.is_running(), survives);
        mock.act("icon /a", &[]);
        assert!(matches!(icon(&mock, "/a", false), Ok(Icon::Picture { .. })));
    }
    assert!(mock.calls_of(&["stop"]).is_empty());
}

/// The time that others take does not count.
#[test]
fn waiting_is_not_limited() {
    let mut mock = wide();
    fs::write(mock.there("a"), "").unwrap();
    mock.list("/").unwrap();
    mock.act("list /", &[Act::Busy(1200)]);
    mock.calls();
    let gave_up = Control::new();
    let limit = Duration::from_millis(500);
    thread::scope(|scope| {
        let mock = &mock;
        let busy = scope.spawn(|| mock.list("/"));
        wait_for("the listing", || mock.has_called("list /"));
        let start = Instant::now();
        let waiting = scope.spawn(|| value_with(mock, "/a", (0, 0), limit, &gave_up));
        let picture = scope.spawn(|| {
            mock.session
                .icon(Path::new("/a"), false, 32, limit, &Control::new())
        });
        let patient = scope.spawn(|| value_with(mock, "/a", (1, 0), limit, &Control::new()));
        thread::sleep(Duration::from_millis(100));
        gave_up.cancel();
        is_cancelled(waiting.join().unwrap());
        assert!(start.elapsed() < Duration::from_millis(800), "at once");
        assert!(!busy.is_finished());
        assert_eq!(busy.join().unwrap().unwrap(), ["a"]);
        assert_eq!(patient.join().unwrap().unwrap(), Value::Int(0));
        assert!(matches!(picture.join().unwrap(), Ok(Icon::Picture { .. })));
        assert!(start.elapsed() > limit);
    });
    let calls = mock.calls_of(&["init", "value", "stop"]);
    assert_eq!(calls, ["value /a 1 0"]);
}

#[test]
fn cancel_while_a_value_is_read() {
    let mut mock = wide();
    fs::write(mock.there("a"), "").unwrap();
    mock.act("value /a 0 0", &[Act::UntilStop]);
    let control = Control::new();
    thread::scope(|scope| {
        let reading = scope.spawn(|| value_with(&mock, "/a", (0, 0), LONG, &control));
        wait_for("the call", || mock.has_called("value /a 0 0"));
        control.cancel();
        is_cancelled(reading.join().unwrap());
    });
    assert!(mock.session.is_running());
    // Cancelled before it starts: the plugin is not asked.
    mock.calls();
    is_cancelled(value_with(&mock, "/a", (0, 0), LONG, &control));
    assert!(mock.calls().is_empty());
}

/// Leaving a folder must not cost the connections of a plugin that is busy
/// and cannot be stopped. A shutdown does not wait for it.
#[test]
fn a_cancel_waits_for_a_busy_plugin() {
    let mut mock = wide();
    fs::write(mock.there("a"), "").unwrap();
    let busy = Act::Busy(5 * GRACE.as_millis() as u64);
    mock.act("value /a 0 0", std::slice::from_ref(&busy));
    mock.act("icon /a", &[busy]);
    let cancelled = |mock: &Mock, call: &str, work: &(dyn Fn(&Control) + Sync)| {
        let control = Control::new();
        thread::scope(|scope| {
            scope.spawn(|| work(&control));
            wait_for("the call", || mock.has_called(call));
            control.cancel();
        });
        assert!(mock.session.is_running(), "{call}");
    };
    cancelled(&mock, "value /a 0 0", &|control| {
        is_cancelled(value_with(&mock, "/a", (0, 0), LONG, control));
    });
    cancelled(&mock, "icon /a", &|control| {
        is_cancelled(mock.session.icon(Path::new("/a"), false, 32, LONG, control));
    });

    mock.act("value /a 0 0", &[Act::Endless]);
    mock.calls();
    let control = Control::new();
    thread::scope(|scope| {
        let reading = scope.spawn(|| value_with(&mock, "/a", (0, 0), LONG, &control));
        wait_for("the call", || mock.has_called("value /a 0 0"));
        control.cancel();
        let start = Instant::now();
        mock.session.shutdown();
        assert!(reading.join().unwrap().is_err());
        assert!(start.elapsed() < Duration::from_secs(10));
    });
    assert!(!mock.session.is_running());
}

/// The function that stops a value is for that alone: the mock would crash.
#[test]
fn other_calls_are_not_stopped_that_way() {
    let mut mock = wide();
    fs::write(mock.there("a"), "").unwrap();
    for n in 0..5 {
        assert_eq!(value(&mock, "/a", 0, 0).unwrap(), text("file"), "{n}");
        mock.act("list /", &[Act::Busy(80), Act::Hang]);
        let control = Control::new();
        thread::scope(|scope| {
            let listing = scope.spawn(|| mock.list_with("/", &control));
            wait_for("the listing", || mock.has_called("list /"));
            control.cancel();
            assert!(listing.join().unwrap().is_err());
        });
        mock.act("list /", &[]);
        let calls = mock.calls_of(&["init", "stop"]);
        assert_eq!(calls.len(), usize::from(n == 0), "{calls:?}");
    }
}

/// A cancel that arrives when its call has just returned, over and over.
#[test]
fn late_cancels_do_not_stop_the_next_value() {
    let mut mock = wide();
    fs::write(mock.there("a"), "").unwrap();
    mock.act("value /a 0 0", &[Act::Busy(3)]);
    assert_eq!(value(&mock, "/a", 0, 0).unwrap(), text("file"));
    let mut cancelled = 0;
    for n in 0..60 {
        let control = Control::new();
        thread::scope(|scope| {
            let reading = scope.spawn(|| value_with(&mock, "/a", (0, 0), LONG, &control));
            thread::sleep(Duration::from_micros(500 * (n % 20)));
            control.cancel();
            cancelled += usize::from(reading.join().unwrap().is_err());
        });
        assert_eq!(value(&mock, "/a", 1, 0).unwrap(), Value::Int(0), "{n}");
    }
    assert!(cancelled > 0);
    assert_eq!(mock.calls_of(&["init"]).len(), 1, "never restarted");
}

#[test]
fn a_crash_costs_one_call() {
    for mut mock in [wide(), ansi()] {
        fs::write(mock.there("a"), "").unwrap();
        mock.act("value /a 0 0", &[Act::Crash]);
        mock.act("icon /a", &[Act::Crash]);
        let err = value(&mock, "/a", 0, 0).unwrap_err();
        assert!(matches!(err, PluginError::Crashed { .. }), "{err}");
        assert!(!mock.session.is_running());
        assert_eq!(value(&mock, "/a", 1, 0).unwrap(), Value::Int(0));
        let err = icon(&mock, "/a", false).unwrap_err();
        assert!(matches!(err, PluginError::Crashed { .. }), "{err}");
        assert_eq!(mock.list("/").unwrap(), ["a"]);
        assert_eq!(mock.calls_of(&["init"]).len(), 3);
    }
}

/// Callers know the fields by their index.
#[test]
fn other_fields_after_a_restart() {
    let mut mock = wide();
    fs::write(mock.there("a"), "").unwrap();
    let control = Control::new();
    let info = mock.session.info(&control).unwrap();
    mock.session.shutdown();
    assert_eq!(value(&mock, "/a", 0, 0).unwrap(), text("file"));
    mock.session.shutdown();
    let other = ("Other".to_owned(), String::new(), FT_STRING);
    mock.script.fields = Some(vec![other]);
    mock.write();
    let err = value(&mock, "/a", 0, 0).unwrap_err();
    assert!(err.to_string().contains("other fields"), "{err}");
    // The files are still there, and what is known stays as it was.
    assert_eq!(mock.list("/").unwrap(), ["a"]);
    assert_eq!(mock.session.info(&control).unwrap(), info);
    assert!(value(&mock, "/a", 0, 0).is_err());
    mock.session.shutdown();
    mock.script.fields = None;
    mock.write();
    assert_eq!(value(&mock, "/a", 0, 0).unwrap(), text("file"));
}

#[test]
fn unusable_fields() {
    let mut mock = wide();
    fs::write(mock.there("a"), "").unwrap();
    // None, and more than there can be.
    for (fields, endless) in [(Some(vec![]), false), (None, true)] {
        mock.session = dc_plugins::wfx::WfxSession::new(mock.session.plugin().clone());
        (mock.script.fields, mock.script.endless) = (fields, endless);
        mock.write();
        assert_eq!(mock.list("/").unwrap(), ["a"]);
        let info = mock.session.known_info().unwrap();
        assert!(info.content.is_none() && info.icons);
        let err = value(&mock, "/a", 0, 0).unwrap_err();
        assert!(err.to_string().contains("cannot give values"), "{err}");
        assert!(mock.calls_of(&["value"]).is_empty());
    }
}

#[test]
fn plugins_without_these_functions() {
    let mock = plain();
    fs::write(mock.there("a"), "").unwrap();
    assert_eq!(icon(&mock, "/a", false).unwrap(), Icon::Default);
    assert_eq!(mock.list("/").unwrap(), ["a"]);
    let info = mock.session.known_info().unwrap();
    assert!(info.content.is_none() && info.default_view.is_empty() && !info.icons);
    assert!(info.get && info.put);
    let err = value(&mock, "/a", 0, 0).unwrap_err();
    assert!(err.to_string().contains("cannot give values"), "{err}");
    assert_eq!(icon(&mock, "/a", false).unwrap(), Icon::Default);
    mock.session.shutdown();
    assert!(mock.content_calls().is_empty());
    let calls = mock.calls_of(&["init", "params", "list", "icon", "value"]);
    assert_eq!(calls, ["params", "init", "params", "list /", "list-end /"]);
}
