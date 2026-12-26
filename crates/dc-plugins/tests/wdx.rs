// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Content plugins, with the mock ones of `examples/mock_wdx`.

mod common;
#[path = "../examples/mock_wdx/script.rs"]
mod script;
#[path = "common/wdx.rs"]
mod wdx_common;

use std::{
    path::Path,
    thread,
    time::{Duration, Instant, SystemTime},
};

use common::helper;
use dc_core::Control;
use dc_plugins::{
    PluginError,
    wdx::{Date, DetectString, FieldKind, FileFacts, Time, Value, WdxPlugin, WdxSession, abi::*},
};
use script::{Act, Script};
use wdx_common::*;

fn wide_bytes(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_ne_bytes).collect()
}

fn u16s(numbers: [u16; 3]) -> Vec<u8> {
    numbers.into_iter().flat_map(u16::to_ne_bytes).collect()
}

/// How many of the `calls` start with `what`.
fn counts(calls: &[String], what: &str) -> usize {
    calls.iter().filter(|call| call.starts_with(what)).count()
}

#[test]
fn what_a_plugin_offers() {
    let mock = ansi();
    assert!(mock.session.known_info().is_none() && !mock.session.is_running());
    let info = mock.info().unwrap();
    assert!(mock.session.is_running());
    assert_eq!(mock.session.known_info(), Some(info.clone()));
    let names: Vec<_> = info.fields.iter().map(|f| &*f.name).collect();
    assert_eq!(names, ["Title", "Size", "Text", "Kind"]);
    let kinds: Vec<_> = info.fields.iter().map(|f| f.kind).collect();
    use FieldKind::*;
    assert_eq!(kinds, [Text, Int, FullText, Choice]);
    assert_eq!(info.fields[0].units, Vec::<String>::new());
    assert_eq!(info.fields[1].units, ["bytes", "kbytes"]);
    let descending: Vec<_> = info.fields.iter().map(|f| f.descending).collect();
    assert_eq!(descending, [false, true, false, false]);
    let flags: Vec<_> = info.fields.iter().map(|f| f.flags).collect();
    assert_eq!(flags, [0, 2, -2, -3]);
    assert_eq!(info.detect, "EXT=\"MOCK\"");
    let detect = DetectString::parse(&info.detect).unwrap();
    assert!(detect.matches(&FileFacts::new(Path::new("a.mock"), 0, false)));
    assert_eq!(
        mock.calls(),
        [
            "params", "fields 4", "detect", "flags -1", "flags 0", "flags 1", "flags 2", "flags 3"
        ],
        "upstream's order"
    );
    // Asked once only, and told when it ends.
    mock.info().unwrap();
    mock.session.shutdown();
    assert_eq!(mock.calls(), ["unloading"]);
    assert!(!mock.session.is_running() && mock.session.known_info().is_some());

    // Without those functions.
    let info = both().info().unwrap();
    assert_eq!(info.detect, "");
    assert!(info.fields.iter().all(|f| !f.descending && f.flags == 0));
}

#[test]
fn names_need_not_be_text() {
    let mut mock = wide();
    mock.script.fields = vec![
        (b"Gr\xf6\xdfe".to_vec(), b"\xe4|b||c".to_vec(), 1),
        ("Größe".into(), "".into(), 77),
        // Cut off in a character by the size of the buffer.
        ("ä".repeat(200).into(), "a|".repeat(200).into(), 11),
        (Vec::new(), Vec::new(), 3),
    ];
    mock.script.detect = b"EXT=\"\xff\"".to_vec();
    mock.write();
    let info = mock.info().unwrap();
    assert_eq!(info.fields[0].name, "Gr\u{fffd}\u{fffd}e");
    assert_eq!(info.fields[0].units, ["\u{fffd}", "b", "", "c"]);
    assert_eq!(info.fields[1].kind, FieldKind::Other(77));
    assert_eq!(info.field_index("GRÖßE"), Some(1));
    assert_eq!(info.fields[2].name, "ä".repeat(127));
    assert_eq!(info.fields[2].units.len(), 128);
    assert_eq!((&*info.fields[3].name, info.fields.len()), ("", 4));
    assert_eq!(info.detect, "EXT=\"\u{fffd}\"");
}

#[test]
fn all_types() {
    let datetime = 133_000_000_000_000_000u64;
    let float = |value: f64, text: &[u8]| [&value.to_ne_bytes()[..], text].concat();
    let cases: Vec<(i32, Vec<u8>, Value)> = vec![
        (FT_NUMERIC_32, (-7i32).to_ne_bytes().into(), Value::Int(-7)),
        (
            FT_NUMERIC_64,
            i64::MIN.to_ne_bytes().into(),
            Value::Int(i64::MIN),
        ),
        (
            FT_NUMERIC_FLOATING,
            float(1.25, b""),
            Value::Float {
                value: 1.25,
                text: None,
            },
        ),
        (
            FT_DATE,
            u16s([2024, 2, 29]),
            Value::Date(Date {
                year: 2024,
                month: 2,
                day: 29,
            }),
        ),
        (FT_DATE, u16s([2023, 2, 29]), Value::Empty),
        (
            FT_TIME,
            u16s([23, 59, 58]),
            Value::Time(Time {
                hour: 23,
                minute: 59,
                second: 58,
            }),
        ),
        (FT_TIME, u16s([24, 0, 0]), Value::Empty),
        (
            FT_DATETIME,
            datetime.to_ne_bytes().into(),
            Value::DateTime(
                SystemTime::UNIX_EPOCH
                    + Duration::from_secs(datetime / 10_000_000 - 11_644_473_600),
            ),
        ),
        (FT_DATETIME, vec![0; 8], Value::Empty),
        (FT_DATETIME, vec![0xff; 8], Value::Empty),
        (FT_BOOLEAN, 256i32.to_ne_bytes().into(), Value::Bool(true)),
        (FT_BOOLEAN, vec![0; 4], Value::Bool(false)),
        (FT_MULTIPLECHOICE, b"Folder".into(), text("Folder")),
        (FT_STRING, "ä€".into(), text("ä€")),
        (FT_STRING, b"\xe4x".into(), text("\u{fffd}x")),
        (FT_STRING, Vec::new(), text("")),
        (FT_STRINGW, wide_bytes("ä😀"), text("ä😀")),
        (FT_STRINGW, vec![0, 0xd8, 65, 0], text("\u{fffd}A")),
        // Not a value, whatever is in the buffer.
        (FT_NOSUCHFIELD, b"no".into(), Value::Empty),
        (FT_FILEERROR, b"no".into(), Value::Empty),
        (FT_FIELDEMPTY, b"no".into(), Value::Empty),
        (FT_ONDEMAND, b"later".into(), Value::Empty),
        (FT_NOTSUPPORTED, b"no".into(), Value::Empty),
        (FT_DELAYED, b"later".into(), Value::Empty),
        (99, b"no".into(), Value::Empty),
        (i32::MIN, b"no".into(), Value::Empty),
    ];
    // A field may give any type, through either function.
    for mut mock in [ansi(), wide(), both()] {
        for (index, (code, bytes, _)) in cases.iter().enumerate() {
            let act = Act::Raw(*code, bytes.clone());
            mock.script.acts.insert(format!("{index} 0"), vec![act]);
        }
        mock.write();
        for (index, (code, bytes, value)) in cases.iter().enumerate() {
            let found = mock.value(&index.to_string(), 0, 0).unwrap();
            assert_eq!(found, *value, "{code} {bytes:?}");
        }
    }
    // The text to show is of the kind of the function.
    for (mut mock, shown) in [
        (ansi(), b"2 \xc2\xb5".to_vec()),
        (wide(), wide_bytes("2 µ")),
    ] {
        mock.act("a 0", &[Act::Raw(FT_NUMERIC_FLOATING, float(2e-6, &shown))]);
        let expected = Value::Float {
            value: 2e-6,
            text: Some("2 µ".into()),
        };
        assert_eq!(mock.value("a", 0, 0).unwrap(), expected);
    }
    let mut mock = ansi();
    mock.act("a 0", &[Act::Raw(FT_NUMERIC_FLOATING, vec![0xff; 8])]);
    assert!(matches!(
        mock.value("a", 0, 0).unwrap(),
        Value::Float { value, .. } if value.is_nan()
    ));
}

#[test]
fn several_fields_at_once() {
    let mut mock = ansi();
    mock.act("b 3", &[Act::Raw(FT_FIELDEMPTY, vec![])]);
    let control = Control::new();
    let fields = [(1, 1), (0, 0), (3, -1), (1, 0), (1, 1)];
    let values = mock.session.values(&mock.file("a"), &fields, &control);
    let expected = ["a 1 1", "a 0 0", "a 3 -1", "a 1 0", "a 1 1"].map(text);
    assert_eq!(values.unwrap(), expected);
    let values = mock.session.values(&mock.file("b"), &fields, &control);
    let expected = [
        text("b 1 1"),
        text("b 0 0"),
        Value::Empty,
        text("b 1 0"),
        text("b 1 1"),
    ];
    assert_eq!(values.unwrap(), expected);
    let none = mock.session.values(&mock.file("a"), &[], &control).unwrap();
    assert!(none.is_empty());
}

#[test]
fn fields_and_units_are_checked() {
    let mock = ansi();
    mock.info().unwrap();
    mock.calls();
    for (field, unit) in [
        (4, 0),
        (usize::MAX, 0),
        (1 << 32, 0),
        (0, 1),
        (1, 2),
        (1, -1),
        (2, -1),
        (3, -2),
    ] {
        let err = mock.value("a", field, unit).unwrap_err();
        assert!(matches!(err, PluginError::Failed { .. }), "{err}");
    }
    let part = &mut |_: &str| panic!("not a full text");
    let path = mock.file("a");
    let result = mock.session.full_text(&path, 0, &Control::new(), part);
    assert!(result.is_err());
    assert_eq!(mock.calls(), [""; 0], "the plugin was not asked");
    // Mistakes of ours do not switch it off.
    assert_eq!(mock.value("a", 0, 0).unwrap(), text("a 0 0"));
}

// Windows has no such names.
#[cfg(unix)]
#[test]
fn file_names_that_are_not_text() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};
    let path = Path::new(OsStr::from_bytes(b"/tmp/\xff"));
    let control = Control::new();
    for mock in [ansi(), both()] {
        let value = mock.session.value(path, 0, 0, &control).unwrap();
        assert_eq!(value, text("\u{fffd} 0 0"), "the ANSI function");
    }
    let mock = wide();
    for _ in 0..4 {
        let err = mock.session.value(path, 0, 0, &control).unwrap_err();
        assert!(matches!(err, PluginError::Path { .. }), "{err}");
    }
    assert_eq!(mock.value("ä", 0, 0).unwrap(), text("ä 0 0"));
    // Nor too long ones: plugins copy them.
    let long = format!("/{}", "x/".repeat(2048));
    for mock in [ansi(), wide()] {
        let err = mock.session.value(Path::new(&long), 0, 0, &control);
        assert!(matches!(err, Err(PluginError::Path { .. })));
    }
}

#[test]
fn garbage() {
    // Strings without an end.
    for (mut mock, len) in [(ansi(), 2049), (wide(), 1024)] {
        mock.script.unterminated = true;
        mock.script.acts.extend([
            ("a 0".to_owned(), vec![Act::Fill(FT_STRING, b'x')]),
            ("b 0".to_owned(), vec![Act::Fill(FT_STRINGW, b'x')]),
            ("c 0".to_owned(), vec![Act::Fill(FT_NUMERIC_FLOATING, b'x')]),
        ]);
        mock.write();
        let info = mock.info().unwrap();
        assert_eq!(info.fields[0].name, "u".repeat(256));
        assert_eq!(info.fields[0].units, ["u".repeat(256)]);
        assert_eq!(info.detect, "d".repeat(2048));
        assert_eq!(mock.value("a", 0, 0).unwrap(), text(&"x".repeat(2049)));
        assert_eq!(mock.value("b", 0, 0).unwrap(), text(&"硸".repeat(1024)));
        let Value::Float {
            text: Some(shown), ..
        } = mock.value("c", 0, 0).unwrap()
        else {
            panic!()
        };
        assert!(shown.chars().count() <= len);
    }
    // A list without an end.
    let mut mock = ansi();
    mock.script.endless = true;
    mock.write();
    let err = mock.info().unwrap_err();
    assert!(err.to_string().contains("does not end"), "{err}");
    assert!(!mock.session.is_running());
}

#[test]
fn not_usable() {
    let dir = tempfile::tempdir().unwrap();
    let error = |path: &Path| {
        let plugin = WdxPlugin::new(path.to_owned(), dir.path().to_owned()).with_helper(helper());
        let session = WdxSession::new(plugin);
        let err = session.info(&Control::new()).unwrap_err();
        assert!(!session.is_running());
        err.to_string()
    };
    let other = error(&common::ansi_plugin());
    assert!(other.contains("not a WDX plugin"), "{other}");
    let missing = error(&dir.path().join("x.wdx"));
    assert!(missing.contains("cannot be loaded"), "{missing}");
}

/// The app must not collect a message without an end.
#[cfg(unix)] // the helper is a shell script
#[test]
fn a_helper_that_does_not_stop_sending() {
    let dir = tempfile::tempdir().unwrap();
    let helper = dir.path().join("helper");
    // Says hello like a real one, with the version of the protocol.
    let script = "#!/bin/sh\n\
                  echo '{\"call\":0,\"body\":{\"hello\":{\"version\":7}}}'\n\
                  exec tr '\\0' 'x' < /dev/zero\n";
    // Written by another process: a process started by another test while it
    // is open for writing here would make it "Text file busy".
    let status = std::process::Command::new("/bin/sh")
        .args(["-c", r#"printf '%s' "$2" > "$1" && chmod 755 "$1""#, "sh"])
        .arg(&helper)
        .arg(script)
        .status();
    assert!(status.unwrap().success());
    let plugin = WdxPlugin::new(dir.path().join("x.wdx"), dir.path().to_owned())
        .with_helper(helper)
        .with_grace(GRACE);
    let session = WdxSession::new(plugin);
    let err = session.info(&Control::new()).unwrap_err();
    assert!(matches!(err, PluginError::Crashed { .. }), "{err}");
    assert!(!session.is_running());
}

#[test]
fn crashes_cost_one_file() {
    let mut mock = ansi();
    mock.act("bad 0", &[Act::Crash]);
    // Never three in a row.
    for _ in 0..3 {
        for _ in 0..2 {
            let err = mock.value("bad", 0, 0).unwrap_err();
            assert!(matches!(err, PluginError::Crashed { .. }), "{err}");
            assert!(!mock.session.is_running());
        }
        assert_eq!(mock.value("good", 0, 0).unwrap(), text("good 0 0"));
    }
    // Crashes between two calls, too.
    mock.act("late 0", &[Act::CrashLater]);
    assert_eq!(mock.value("late", 0, 0).unwrap(), text("late 0 0"));
    wait_for("the crash", || !mock.session.is_running());
    assert_eq!(mock.value("good", 0, 0).unwrap(), text("good 0 0"));
}

#[test]
fn switched_off_after_three_crashes() {
    let mut mock = wide();
    mock.act("* 0", &[Act::Crash]);
    let info = mock.info().unwrap();
    for _ in 0..3 {
        let err = mock.value("a", 0, 0).unwrap_err();
        assert!(matches!(err, PluginError::Crashed { .. }), "{err}");
    }
    mock.calls();
    for _ in 0..5 {
        let err = mock.value("b", 1, 0).unwrap_err();
        assert!(matches!(err, PluginError::SwitchedOff { .. }), "{err}");
        let message = err.to_string();
        assert!(
            message.contains("switched off")
                && message.contains(if cfg!(windows) {
                    "fast fail"
                } else {
                    "SIGABRT"
                }),
            "{message}"
        );
    }
    let result = mock.full_text("b", 1);
    assert!(matches!(result, Err(PluginError::SwitchedOff { .. })));
    assert_eq!(mock.calls(), [""; 0], "nothing is started");
    assert_eq!(mock.info().unwrap(), info);
    // A new session tries again.
    let session = WdxSession::new(mock.session.plugin().clone());
    let value = session.value(&mock.file("b"), 1, 0, &Control::new());
    assert_eq!(value.unwrap(), text("b 1 0"));
}

#[test]
fn switched_off_if_it_cannot_start() {
    let mut mock = ansi();
    mock.script.crash_on_load = true;
    mock.write();
    for _ in 0..3 {
        let err = mock.value("a", 0, 0).unwrap_err();
        assert!(matches!(err, PluginError::Crashed { .. }), "{err}");
    }
    mock.script.crash_on_load = false;
    mock.write();
    let err = mock.info().unwrap_err();
    assert!(matches!(err, PluginError::SwitchedOff { .. }), "{err}");
}

/// Cancels once the plugin got the call.
fn cancel_at<R: Send>(mock: &Mock, call: &str, run: impl FnOnce(&Control) -> R + Send) -> R {
    let control = Control::new();
    thread::scope(|scope| {
        let running = scope.spawn(|| run(&control));
        wait_for(call, || mock.has_called(call));
        control.cancel();
        running.join().unwrap()
    })
}

#[test]
fn a_call_is_stopped() {
    for mut mock in [ansi(), wide()] {
        mock.act("slow 0", &[Act::Hang(FT_STRING)]);
        // Nor does stopping count as a failure, however often.
        for _ in 0..5 {
            let start = Instant::now();
            let result = cancel_at(&mock, "value slow 0 0", |control| {
                mock.value_with("slow", 0, 0, control)
            });
            assert!(matches!(result, Err(PluginError::Cancelled)));
            assert!(mock.session.is_running(), "{:?}", start.elapsed());
            let calls = mock.calls();
            assert!(counts(&calls, "stop slow") > 0, "{calls:?}");
            // Not the next one.
            assert_eq!(mock.value("quick", 0, 0).unwrap(), text("quick 0 0"));
            assert_eq!(counts(&mock.calls(), "stop"), 0);
        }
    }
}

#[test]
fn a_call_that_cannot_be_stopped() {
    let mut mock = both();
    mock.act("slow 0", &[Act::Hang(FT_STRING)]);
    let mut deaf = ansi();
    deaf.act("slow 0", &[Act::Endless]);
    for mock in [mock, deaf] {
        // As often as one likes: it is the user who cancels.
        for _ in 0..4 {
            let result = cancel_at(&mock, "value slow 0 0", |control| {
                mock.value_with("slow", 0, 0, control)
            });
            assert!(matches!(result, Err(PluginError::Hung { .. })));
            assert!(!mock.session.is_running());
            mock.calls();
        }
        assert_eq!(mock.value("quick", 0, 0).unwrap(), text("quick 0 0"));
    }
}

#[test]
fn the_rest_of_the_fields_is_not_asked_for() {
    let mut mock = ansi();
    mock.act("slow 0", &[Act::Hang(FT_STRING)]);
    let result = cancel_at(&mock, "value slow 0 0", |control| {
        let fields = [(0, 0), (1, 0)];
        mock.session.values(&mock.file("slow"), &fields, control)
    });
    assert!(matches!(result, Err(PluginError::Cancelled)));
    assert!(!mock.has_called("value slow 1 0"));
    // Cancelled before it starts: not even that.
    let control = Control::new();
    control.cancel();
    mock.calls();
    let result = mock.value_with("x", 0, 0, &control);
    assert!(matches!(result, Err(PluginError::Cancelled)));
    assert_eq!(mock.calls(), [""; 0]);
}

#[test]
fn waiting_calls_can_be_cancelled_alone() {
    let mut mock = ansi();
    mock.act("slow 0", &[Act::Busy(400)]);
    let mock = &mock;
    thread::scope(|scope| {
        let slow = scope.spawn(|| mock.value("slow", 0, 0));
        wait_for("the call", || mock.has_called("value slow 0 0"));
        let control = Control::new();
        let waiting = scope.spawn({
            let control = control.clone();
            move || mock.value_with("waiting", 0, 0, &control)
        });
        thread::sleep(Duration::from_millis(50));
        control.cancel();
        assert!(matches!(
            waiting.join().unwrap(),
            Err(PluginError::Cancelled)
        ));
        assert!(!slow.is_finished(), "it did not wait");
        assert_eq!(slow.join().unwrap().unwrap(), text("slow 0 0"));
    });
    let calls = mock.calls();
    assert_eq!(counts(&calls, "value waiting"), 0);
    assert_eq!(counts(&calls, "stop"), 0);
}

/// Many callers with cancels and crashes at random moments: whoever gets a
/// value gets that of his own file and field.
#[test]
fn values_are_never_mixed_up() {
    for mut mock in [ansi(), wide(), both()] {
        mock.act("crash 0", &[Act::Crash]);
        mock.act("busy 0", &[Act::Busy(3)]);
        mock.act("hang 0", &[Act::Hang(FT_STRING)]);
        mock.act(
            "* 2",
            &[Act::Part {
                code: FT_FULLTEXT,
                text: vec![b'f'; 9000],
                size: 1000,
            }],
        );
        let mock = &mock;
        let hits = std::sync::atomic::AtomicUsize::new(0);
        thread::scope(|scope| {
            for thread in 0..6u64 {
                let hits = &hits;
                scope.spawn(move || {
                    // A small generator of its own per thread.
                    let mut seed = thread * 7919 + 1;
                    let mut random = move |below: u64| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        seed % below
                    };
                    for round in 0..60 {
                        let control = Control::new();
                        let delay = Duration::from_micros(random(4000));
                        let cancel = random(3) == 0;
                        let canceller = cancel.then(|| {
                            let control = control.clone();
                            thread::spawn(move || {
                                thread::sleep(delay);
                                control.cancel();
                            })
                        });
                        let name = match random(40) {
                            0 if thread == 0 => "crash".to_owned(),
                            1 if cancel => "hang".to_owned(),
                            2..=5 => "busy".to_owned(),
                            _ => format!("{thread}-{round}"),
                        };
                        if random(5) == 0 {
                            let limit = random(3);
                            let mut seen = 0;
                            let part = &mut |part: &str| {
                                assert!(part.bytes().all(|b| b == b'f'));
                                seen += 1;
                                seen < limit
                            };
                            let _ = mock
                                .session
                                .full_text(&mock.file(&name), TEXT, &control, part);
                        } else {
                            let fields = [(1, random(2) as i32), (0, 0), (3, random(3) as i32 - 1)];
                            let result = mock.session.values(&mock.file(&name), &fields, &control);
                            match result {
                                Ok(values) => {
                                    let expected =
                                        fields.map(|(f, u)| text(&format!("{name} {f} {u}")));
                                    assert_eq!(values, expected);
                                    hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                }
                                Err(PluginError::SwitchedOff { .. }) => panic!("not three alike"),
                                Err(PluginError::Cancelled | PluginError::Hung { .. }) => {
                                    assert!(control.is_cancelled());
                                }
                                Err(PluginError::Crashed { .. }) => assert_eq!(name, "crash"),
                                Err(err) => panic!("{err}"),
                            }
                        }
                        if let Some(canceller) = canceller {
                            canceller.join().unwrap();
                        }
                    }
                });
            }
        });
        assert!(hits.into_inner() > 100);
    }
}

#[test]
fn a_restarted_plugin_must_be_the_same() {
    let mut mock = ansi();
    mock.act("bad 0", &[Act::Crash]);
    mock.info().unwrap();
    // The index of a field would mean another one.
    mock.script.fields.remove(0);
    mock.write();
    assert!(mock.value("bad", 0, 0).is_err());
    let err = mock.value("a", 1, 0).unwrap_err();
    assert!(err.to_string().contains("other fields"), "{err}");
    mock.script.fields = Script::default().fields;
    mock.write();
    assert_eq!(mock.value("a", 1, 0).unwrap(), text("a 1 0"));
}

#[test]
fn shutdown_ends_the_running_and_the_waiting() {
    let mut mock = ansi();
    mock.act("slow 0", &[Act::Hang(FT_STRING)]);
    let mock = &mock;
    thread::scope(|scope| {
        let slow = scope.spawn(|| mock.value("slow", 0, 0));
        wait_for("the call", || mock.has_called("value slow 0 0"));
        let waiting = scope.spawn(|| mock.value("waiting", 0, 0));
        thread::sleep(Duration::from_millis(50));
        mock.session.shutdown();
        assert!(!mock.session.is_running());
        assert!(slow.join().unwrap().unwrap_err().is_cancelled());
        assert!(waiting.join().unwrap().unwrap_err().is_cancelled());
    });
    assert!(mock.has_called("unloading"));
    assert_eq!(mock.value("a", 0, 0).unwrap(), text("a 0 0"));
}

#[test]
fn full_texts() {
    // Sizes that split characters, and surrogate pairs.
    for (mut mock, code, size, repeat) in [
        (ansi(), FT_FULLTEXT, 2047, 4000),
        (ansi(), FT_FULLTEXT, 7, 30),
        (wide(), FT_FULLTEXTW, 2046, 4000),
        (wide(), FT_FULLTEXTW, 2, 30),
        (wide(), FT_FULLTEXT, 100, 300),
    ] {
        let whole = "aä€😀\n".repeat(repeat);
        let text = match code {
            FT_FULLTEXTW => wide_bytes(&whole),
            _ => whole.clone().into_bytes(),
        };
        let len = text.len();
        mock.act("a 2", &[Act::Part { code, text, size }]);
        let parts = mock.full_text("a", usize::MAX).unwrap();
        assert!(parts.iter().all(|part| !part.is_empty()));
        assert_eq!(parts.concat(), whole, "{code} {size}");
        let calls = mock.calls();
        assert!(mock.session.is_running());
        // The offset grows by what was there, and the end closes the file.
        assert_eq!(counts(&calls, "value a 2 0"), 1);
        assert!(calls.contains(&format!("value a 2 {size}")));
        assert_eq!(calls.last().unwrap(), &format!("value a 2 {len}"));
    }
}

#[test]
fn full_text_is_given_up() {
    let mut mock = ansi();
    let part = Act::Part {
        code: FT_FULLTEXT,
        text: vec![b'x'; 100_000],
        size: usize::MAX,
    };
    mock.act("a 2", &[part]);
    assert_eq!(mock.full_text("a", 1).unwrap().len(), 1);
    let calls = mock.calls();
    assert_eq!(calls.last().unwrap(), "value a 2 -1");
    assert_eq!(counts(&calls, "value a 2 -1"), 1);
    assert!(counts(&calls, "value") < 30, "{}", calls.len());
    // By cancelling, between two parts.
    let control = Control::new();
    let mut seen = 0;
    let result = mock
        .session
        .full_text(&mock.file("a"), TEXT, &control, &mut |_| {
            seen += 1;
            control.cancel();
            true
        });
    assert!(matches!(result, Err(PluginError::Cancelled)));
    assert_eq!(seen, 1);
    let calls = mock.calls();
    assert_eq!(calls.last().unwrap(), "value a 2 -1");
    assert_eq!(counts(&calls, "stop"), 0, "not asked for more first");
    assert!(mock.session.is_running());
    // Only the start of it, as a value.
    let value = mock.value("a", TEXT, 0).unwrap();
    assert_eq!(value, text(&"x".repeat(2047)));
    assert_eq!(mock.calls(), ["value a 2 0", "value a 2 -1"]);
}

#[test]
fn full_text_ends() {
    let mut mock = ansi();
    // Without text, and with other answers than text.
    for act in [
        Act::Raw(FT_FIELDEMPTY, vec![]),
        Act::Raw(FT_FULLTEXT, vec![]),
        Act::Raw(FT_FILEERROR, vec![]),
        Act::Raw(FT_DELAYED, b"x".to_vec()),
        Act::Raw(FT_STRING, b"x".to_vec()),
        Act::Raw(99, b"x".to_vec()),
    ] {
        mock.calls();
        mock.act("a 2", std::slice::from_ref(&act));
        assert!(mock.full_text("a", 9).unwrap().is_empty(), "{act:?}");
        assert_eq!(counts(&mock.calls(), "value"), 1, "{act:?}");
    }
    // A plugin that does not look at the offset ends with the caller.
    mock.act("a 2", &[Act::Again(FT_FULLTEXT, b"same ".to_vec())]);
    let parts = mock.full_text("a", 3).unwrap();
    assert_eq!(parts.len(), 3);
    assert!(parts.concat().starts_with("same same "));
    // Broken characters, also at the very end.
    let text = b"\xffa\xc3".to_vec();
    let (code, size) = (FT_FULLTEXT, 1);
    mock.act("a 2", &[Act::Part { code, text, size }]);
    let parts = mock.full_text("a", 9).unwrap();
    assert_eq!(parts.concat(), "\u{fffd}a\u{fffd}");
    // It crashes.
    mock.act("a 2", &[Act::Crash]);
    let err = mock.full_text("a", 9).unwrap_err();
    assert!(matches!(err, PluginError::Crashed { .. }), "{err}");
    // It hangs.
    mock.act("a 2", &[Act::Hang(FT_FIELDEMPTY)]);
    mock.calls();
    let result = cancel_at(&mock, "value a 2 0", |control| {
        let part = &mut |_: &str| true;
        mock.session.full_text(&mock.file("a"), TEXT, control, part)
    });
    assert!(matches!(result, Err(PluginError::Cancelled)));
    assert!(mock.session.is_running());
}

/// What a caller does in between must not leave the text open.
#[test]
fn a_panic_in_the_caller() {
    let mut mock = ansi();
    let part = Act::Part {
        code: FT_FULLTEXT,
        text: vec![b'x'; 100_000],
        size: usize::MAX,
    };
    mock.act("a 2", &[part]);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let part = &mut |_: &str| -> bool { std::panic::resume_unwind(Box::new(())) };
        let _ = mock
            .session
            .full_text(&mock.file("a"), TEXT, &Control::new(), part);
    }));
    assert!(result.is_err());
    mock.calls();
    assert_eq!(mock.value("b", 0, 0).unwrap(), text("b 0 0"));
    assert_eq!(mock.calls(), ["value a 2 -1", "value b 0 0"]);
}
