// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A mock file system plugin with its files in a temporary directory.
#![allow(dead_code)] // not every test binary uses everything

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use dc_core::{Control, FileSource as _, source::SourceError};
use dc_plugins::wfx::{LogKind, WfxFileSource, WfxPlugin, WfxSession};
use tempfile::TempDir;

use crate::{
    common::{example, helper},
    script::{Act, Script},
};

pub const GRACE: Duration = Duration::from_millis(300);

pub struct Mock {
    pub dir: TempDir,
    pub session: WfxSession,
    pub script: Script,
    pub logged: Arc<Mutex<Vec<(LogKind, String)>>>,
}

/// With the Unicode functions, and all of them.
pub fn wide() -> Mock {
    Mock::new("libmock_wfx_wide.so")
}

/// With the ANSI functions, and not all of them.
pub fn ansi() -> Mock {
    Mock::new("libmock_wfx_ansi.so")
}

/// The same without content fields, columns and icons.
pub fn plain() -> Mock {
    Mock::new("libmock_wfx_plain.so")
}

pub fn names(names: &[&str]) -> Vec<OsString> {
    names.iter().map(Into::into).collect()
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
        for sub in ["config/root", "here"] {
            fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        let session = WfxSession::new(Self::plugin(plugin, dir.path()));
        let logged = Arc::new(Mutex::new(Vec::new()));
        session.set_log({
            let logged = logged.clone();
            Arc::new(move |kind, text: &str| {
                logged.lock().unwrap().push((kind, text.to_owned()));
            })
        });
        Self {
            dir,
            session,
            script: Script::default(),
            logged,
        }
    }

    fn plugin(name: &str, dir: &Path) -> WfxPlugin {
        WfxPlugin::new(example(name), dir.join("config"), "Mock")
            .with_helper(helper())
            .with_grace(GRACE)
    }

    /// A file of the plugin as it is on disk.
    pub fn there(&self, path: &str) -> PathBuf {
        self.dir.path().join("config/root").join(path)
    }

    /// A local file.
    pub fn here(&self, path: &str) -> PathBuf {
        self.dir.path().join("here").join(path)
    }

    pub fn write(&self) {
        write_script(self.dir.path(), &self.script);
    }

    /// What happens in a call from now on: `get /a`.
    pub fn act(&mut self, call: &str, acts: &[Act]) {
        self.script.acts.insert(call.to_owned(), acts.to_vec());
        self.write();
    }

    /// The calls so far, and forgets them.
    pub fn calls(&self) -> Vec<String> {
        let path = self.dir.path().join("config/calls");
        let calls = fs::read_to_string(&path).unwrap_or_default();
        let _ = fs::remove_file(path);
        calls.lines().map(str::to_owned).collect()
    }

    /// The same, only those that start with one of `what`.
    pub fn calls_of(&self, what: &[&str]) -> Vec<String> {
        let mut calls = self.calls();
        calls.retain(|call| what.iter().any(|what| call.starts_with(what)));
        calls
    }

    pub fn has_called(&self, call: &str) -> bool {
        let path = self.dir.path().join("config/calls");
        fs::read_to_string(path).is_ok_and(|calls| calls.lines().any(|line| line == call))
    }

    /// The calls for content fields and columns at the start and the end.
    pub fn content_calls(&self) -> Vec<String> {
        let path = self.dir.path().join("config/content-calls");
        let calls = fs::read_to_string(&path).unwrap_or_default();
        let _ = fs::remove_file(path);
        calls.lines().map(str::to_owned).collect()
    }

    pub fn source(&self) -> WfxFileSource {
        WfxFileSource::new(self.session.clone())
    }

    /// The names in a folder.
    pub fn list(&self, path: &str) -> Result<Vec<String>, SourceError> {
        self.list_with(path, &Control::new())
    }

    pub fn list_with(&self, path: &str, control: &Control) -> Result<Vec<String>, SourceError> {
        let mut names = Vec::new();
        for batch in self.source().list_with(Path::new(path), 100, control)? {
            names.extend(batch?.into_iter().map(|e| e.name.into_string().unwrap()));
        }
        Ok(names)
    }

    /// What is in the local directory, with hidden files.
    pub fn local(&self) -> Vec<String> {
        tree(&self.here(""))
    }

    /// What is in the plugin.
    pub fn remote(&self) -> Vec<String> {
        tree(&self.there(""))
    }
}

pub fn write_script(dir: &Path, script: &Script) {
    // Renamed: the plugin may read it at any time.
    let path = dir.join("config/script.json");
    let new = dir.join("script.new");
    fs::write(&new, serde_json::to_vec(script).unwrap()).unwrap();
    fs::rename(new, path).unwrap();
}

/// All paths below `dir`, sorted; files with their contents.
pub fn tree(dir: &Path) -> Vec<String> {
    fn add(base: &Path, dir: &Path, found: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path.strip_prefix(base).unwrap();
            let rel = dc_core::slashes(rel);
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                found.push(format!("{rel}/"));
                add(base, &path, found);
            } else if meta.is_symlink() {
                found.push(format!(
                    "{rel} -> {}",
                    fs::read_link(&path).unwrap().display()
                ));
            } else {
                found.push(format!("{rel}={}", fs::read_to_string(&path).unwrap()));
            }
        }
    }
    let mut found = Vec::new();
    add(dir, dir, &mut found);
    found.sort();
    found
}
