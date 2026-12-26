// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A mock content plugin with its settings in a temporary directory.
#![allow(dead_code)] // not every test binary uses everything

use std::{
    fs,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use dc_core::Control;
use dc_plugins::{
    PluginError,
    wdx::{Value, WdxInfo, WdxPlugin, WdxSession},
};
use tempfile::TempDir;

use crate::{
    common::{example, helper},
    script::{Act, Script},
};

pub const GRACE: Duration = Duration::from_millis(300);

/// `FT_FULLTEXT` field of the mock plugins.
pub const TEXT: usize = 2;

pub struct Mock {
    pub dir: TempDir,
    pub session: WdxSession,
    pub script: Script,
}

/// With all functions, the ANSI ones.
pub fn ansi() -> Mock {
    Mock::new("libmock_wdx_ansi.so")
}

/// With only the Unicode function for values.
pub fn wide() -> Mock {
    Mock::new("libmock_wdx_wide.so")
}

/// With both, and no way to stop it.
pub fn both() -> Mock {
    Mock::new("libmock_wdx_both.so")
}

pub fn text(text: &str) -> Value {
    Value::Text(text.to_owned())
}

/// Waits until `done`, for things that other threads or processes do.
pub fn wait_for(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

impl Mock {
    pub fn new(plugin: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        fs::create_dir(&config).unwrap();
        let plugin = WdxPlugin::new(example(plugin), config)
            .with_helper(helper())
            .with_grace(GRACE);
        Self {
            session: WdxSession::new(plugin),
            dir,
            script: Script::default(),
        }
    }

    pub fn write(&self) {
        // Renamed: the plugin may read it at any time.
        let new = self.dir.path().join("script.new");
        fs::write(&new, serde_json::to_vec(&self.script).unwrap()).unwrap();
        fs::rename(new, self.dir.path().join("config/script.json")).unwrap();
    }

    /// What happens from now on when it is asked for `song.mp3 0`.
    pub fn act(&mut self, call: &str, acts: &[Act]) {
        self.script.acts.insert(call.to_owned(), acts.to_vec());
        self.write();
    }

    /// A path, where there is no file: the mock does not look.
    pub fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub fn info(&self) -> Result<Arc<WdxInfo>, PluginError> {
        self.session.info(&Control::new())
    }

    pub fn value(&self, name: &str, field: usize, unit: i32) -> Result<Value, PluginError> {
        self.value_with(name, field, unit, &Control::new())
    }

    pub fn value_with(
        &self,
        name: &str,
        field: usize,
        unit: i32,
        control: &Control,
    ) -> Result<Value, PluginError> {
        self.session.value(&self.file(name), field, unit, control)
    }

    /// The pieces of a full text, up to `max` of them.
    pub fn full_text(&self, name: &str, max: usize) -> Result<Vec<String>, PluginError> {
        let mut parts = Vec::new();
        let part = &mut |part: &str| {
            parts.push(part.to_owned());
            parts.len() < max
        };
        self.session
            .full_text(&self.file(name), TEXT, &Control::new(), part)?;
        Ok(parts)
    }

    /// The calls so far, and forgets them.
    pub fn calls(&self) -> Vec<String> {
        let path = self.dir.path().join("config/calls");
        let calls = fs::read_to_string(&path).unwrap_or_default();
        let _ = fs::remove_file(path);
        calls.lines().map(str::to_owned).collect()
    }

    pub fn has_called(&self, call: &str) -> bool {
        let path = self.dir.path().join("config/calls");
        fs::read_to_string(path).is_ok_and(|calls| calls.lines().any(|line| line == call))
    }
}
