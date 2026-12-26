// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Searches with a mock search plugin.

mod common;
#[path = "../examples/mock_dsx/script.rs"]
mod script;

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use common::{example, helper};
use dc_core::Control;
use dc_plugins::{PluginError, dsx::DsxPlugin};
use dc_vfs_local::search::{IndexEvent, IndexQuery, SearchEvent, SearchQuery, Searcher};
use script::{Act, Script};

struct Mock {
    plugin: DsxPlugin,
    dir: tempfile::TempDir,
}

fn mock(script: &Script) -> Mock {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    fs::create_dir(&config).unwrap();
    fs::write(
        config.join("script.json"),
        serde_json::to_vec(script).unwrap(),
    )
    .unwrap();
    let plugin = DsxPlugin::new(example("libmock_dsx.so"), config)
        .with_helper(helper())
        .with_grace(Duration::from_millis(500));
    Mock { plugin, dir }
}

fn acts(acts: &[Act]) -> Script {
    Script {
        acts: acts.to_vec(),
        ..Script::default()
    }
}

fn file(name: &str) -> Act {
    Act::File(name.into())
}

fn query() -> IndexQuery {
    IndexQuery {
        start: "/s".into(),
        mask: "*".into(),
        ..IndexQuery::default()
    }
}

impl Mock {
    fn calls(&self) -> Vec<String> {
        let calls = fs::read_to_string(self.dir.path().join("config/calls")).unwrap_or_default();
        calls.lines().map(str::to_owned).collect()
    }

    /// The files, and where it said it was.
    fn find(&self) -> Result<(Vec<PathBuf>, Vec<PathBuf>), PluginError> {
        let (mut files, mut places) = (Vec::new(), Vec::new());
        self.plugin
            .search(&query(), &Control::new(), &mut |event| {
                match event {
                    IndexEvent::Files(found) => files.extend(found),
                    IndexEvent::Current(place) => places.push(place),
                }
                true
            })?;
        Ok((files, places))
    }

    /// Cancels as soon as the plugin has reported something.
    fn cancel(&self) -> (Result<(), PluginError>, Duration) {
        let control = Control::new();
        let mut start = Instant::now();
        let result = self.plugin.search(&query(), &control, &mut |_| {
            start = Instant::now();
            control.cancel();
            true
        });
        (result, start.elapsed())
    }
}

#[test]
fn everything_is_passed_on() {
    for thread in [false, true] {
        let mock = mock(&Script {
            thread,
            ..acts(&[
                Act::Status("/s/dir".into()),
                file("/s/a"),
                Act::File(b"/s/\xff".to_vec()),
                Act::Many(1000),
                file(""),
                // Too late.
                file("/s/late"),
            ])
        });
        let (files, places) = mock.find().unwrap();
        assert_eq!(files.len(), 1002);
        assert_eq!(files[0], Path::new("/s/a"));
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::ffi::OsStrExt::as_bytes(files[1].as_os_str()),
            b"/s/\xff"
        );
        assert_eq!(files[1001], Path::new("/many/999"));
        assert_eq!(places, [Path::new("/s/dir")]);
        let calls = mock.calls();
        assert_eq!(calls[..2], ["init", "search /s *"]);
        assert_eq!(calls.last().unwrap(), "finalize");
        assert!(!calls.contains(&"stop".to_owned()));
        // Again, in a new process.
        assert_eq!(mock.find().unwrap().0.len(), 1002);
    }
    assert!(mock(&acts(&[Act::Null])).find().unwrap().0.is_empty());
}

#[test]
fn the_record_says_what_is_wanted() {
    let mock = mock(&acts(&[Act::Null]));
    let query = IndexQuery {
        start: "/s p/ä".into(),
        mask: "*.txt".into(),
        attributes: " d+".into(),
        modified_from: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(86_400 * 365)),
        modified_to: None,
        size_min: Some(5),
        size_max: Some(u64::MAX),
        text: Some("grün".into()),
        case_sensitive: true,
        not_containing: true,
    };
    mock.plugin
        .search(&query, &Control::new(), &mut |_| true)
        .unwrap();
    let call = &mock.calls()[1];
    let (start, end) = call.split_once(" from ").unwrap();
    assert_eq!(
        start,
        "search /s p/ä *.txt case not grün >=5 <=9223372036854775807"
    );
    let (days, attributes) = end.split_once(' ').unwrap();
    // 1971-01-01, give or take the time zone.
    assert!(
        (days.parse::<f64>().unwrap() - 25934.0).abs() < 1.0,
        "{days}"
    );
    assert_eq!(attributes, "d+");
}

#[test]
fn a_search_can_be_stopped() {
    for thread in [false, true] {
        // It listens: in a callback, as upstream, or once it has returned.
        let mock = mock(&Script {
            thread,
            ..acts(&[file("/s/a"), Act::UntilStopped, file("")])
        });
        let (result, _) = mock.cancel();
        assert!(matches!(result, Err(PluginError::Cancelled)), "{result:?}");
        let calls = mock.calls();
        assert_eq!(calls.iter().filter(|call| *call == "stop").count(), 1);
        assert_eq!(calls.last().unwrap(), "finalize", "{calls:?}");
        assert_eq!(calls.contains(&"returned".to_owned()), !thread);

        // The same when the caller has enough.
        let enough = mock
            .plugin
            .search(&query(), &Control::new(), &mut |_| false);
        enough.unwrap();
    }

    // Upstream's own plugin frees what it still uses.
    let mock_ = mock(&Script {
        crash_on_stop: true,
        ..acts(&[file("/s/a"), Act::UntilStopped])
    });
    assert!(matches!(mock_.cancel().0, Err(PluginError::Cancelled)));

    // Deaf: it is killed.
    for thread in [false, true] {
        let mock = mock(&Script {
            thread,
            ..acts(&[file("/s/a"), Act::Endless])
        });
        let (result, time) = mock.cancel();
        assert!(matches!(result, Err(PluginError::Cancelled)), "{result:?}");
        assert!(time < Duration::from_secs(5), "{time:?}");
    }
}

#[test]
fn failures_are_reported() {
    let mock_ = mock(&acts(&[file("/s/a"), Act::Crash]));
    let err = mock_.find().unwrap_err();
    assert!(matches!(err, PluginError::Crashed { .. }), "{err}");

    let dir = tempfile::tempdir().unwrap();
    for (path, text) in [
        (example("libmock_wdx_ansi.so"), "not a DSX plugin"),
        (dir.path().join("none.dsx"), "none.dsx"),
    ] {
        let plugin = DsxPlugin::new(path, dir.path().to_owned()).with_helper(helper());
        let err = plugin
            .search(&query(), &Control::new(), &mut |_| true)
            .unwrap_err();
        assert!(matches!(err, PluginError::Load { .. }));
        assert!(err.to_string().contains(text), "{err}");
    }
}

/// With the checks of Find Files.
#[test]
fn what_it_finds_is_checked() {
    let mock = mock(&acts(&[Act::Folder]));
    let dir = tempfile::tempdir().unwrap();
    for (name, size) in [("a.txt", 1), ("b.txt", 100), ("c.md", 100), ("d", 100)] {
        fs::write(dir.path().join(name), vec![b'x'; size]).unwrap();
    }
    let searcher = Searcher::new(SearchQuery {
        start: dir.path().to_owned(),
        masks: "*.txt;*.md".into(),
        size_min: Some(50),
        ..SearchQuery::default()
    })
    .unwrap();
    let mut names = Vec::new();
    let stats = searcher
        .run_index(&mock.plugin, true, &Control::new(), &mut |event| {
            if let SearchEvent::Found { entry, .. } = event {
                names.push(entry.name);
            }
        })
        .unwrap();
    assert_eq!(names, ["b.txt", "c.md"]);
    assert_eq!((stats.scanned, stats.found), (3, 2));
}

#[test]
fn a_file_can_be_checked() {
    let good = mock(&acts(&[]));
    good.plugin.check(&Control::new()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("text.dsx");
    std::fs::write(&path, "no library").unwrap();
    let bad = DsxPlugin::new(path, dir.path().to_owned()).with_helper(helper());
    let err = bad.check(&Control::new()).unwrap_err();
    assert!(matches!(err, PluginError::Load { .. }), "{err:?}");
}
