// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A DSX plugin as the app sees it.

use std::{
    cell::Cell,
    io,
    path::PathBuf,
    time::{Duration, SystemTime},
};

use dc_core::Control;
use dc_vfs_local::search::{FileIndex, IndexEvent, IndexQuery};
use jiff::{Timestamp, civil, tz::TimeZone};

use crate::{
    dsx::{
        abi::{ATTRIBUTES_LEN, TEXT_LEN},
        wire::{DsxCall, DsxReply, DsxSearch},
    },
    helper::{Caller, Helper, Waiter},
    plugin::{PluginError, PluginFile},
    wire::{FromHelper, RawText, ToHelper},
};

/// Longer than any batch of files.
const MAX_MESSAGE: u64 = 64 * 1024 * 1024;

/// A DSX plugin file. Cheap to clone; nothing is loaded until it is used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DsxPlugin {
    file: PluginFile,
}

impl DsxPlugin {
    /// The plugin `path` (`*.dsx`), which keeps its settings in
    /// `config_dir`. The directory should exist.
    pub fn new(path: PathBuf, config_dir: PathBuf) -> Self {
        let mut file = PluginFile::new(path, config_dir);
        file.max_message = MAX_MESSAGE;
        Self { file }
    }

    /// Uses `program` as helper instead of this one. It must call
    /// [`crate::host::run_if_requested`] first in its `main`.
    pub fn with_helper(mut self, program: PathBuf) -> Self {
        self.file.helper = Some(program);
        self
    }

    /// How long a cancelled plugin may take to stop before it is killed
    /// (default: 2 seconds).
    pub fn with_grace(mut self, grace: Duration) -> Self {
        self.file.grace = grace;
        self
    }

    /// Its file name, for messages.
    pub fn name(&self) -> String {
        self.file.name()
    }

    /// Loads the plugin in a helper of its own. An error if it is not a
    /// usable DSX plugin. Blocking.
    pub fn check(&self, control: &Control) -> Result<(), PluginError> {
        self.load(&mut Waiter(&|| control.is_cancelled())).map(drop)
    }

    fn load(&self, caller: &mut dyn Caller) -> Result<Helper, PluginError> {
        let load = ToHelper::Dsx(DsxCall::Load {
            plugin: RawText::from_path(&std::path::absolute(&self.file.path)?),
            config_dir: RawText::from_path(&std::path::absolute(&self.file.config_dir)?),
        });
        let mut helper = Helper::start(&self.file, None, caller)?;
        match helper.call(load, caller)? {
            FromHelper::Dsx(DsxReply::Loaded) => Ok(helper),
            other => Err(helper.unexpected(&other)),
        }
    }

    /// Searches in a helper process of its own. `on_event` gets what the
    /// plugin reports, unchecked, until it returns `false`. Blocking.
    pub fn search(
        &self,
        query: &IndexQuery,
        control: &Control,
        on_event: &mut dyn FnMut(IndexEvent) -> bool,
    ) -> Result<(), PluginError> {
        let search = ToHelper::Dsx(DsxCall::Search(self.encode(query)?));
        let enough = Cell::new(false);
        let cancelled = || enough.get() || control.is_cancelled();
        let caller = &mut Waiter(&cancelled);
        let mut helper = self.load(caller)?;
        let reply = helper.call_with(search, caller, &mut |part| {
            let FromHelper::DsxFound(found) = part else {
                return;
            };
            let current = found.current.map(|c| IndexEvent::Current(c.into_path()));
            let files = found.files.into_iter().map(RawText::into_path).collect();
            for event in current.into_iter().chain([IndexEvent::Files(files)]) {
                if cancelled() {
                    return;
                }
                enough.set(!on_event(event));
            }
        });
        match reply {
            // However a plugin ends that nobody needs any more.
            _ if control.is_cancelled() => Err(PluginError::Cancelled),
            _ if enough.get() => Ok(()),
            Ok(FromHelper::Dsx(DsxReply::Done)) => Ok(()),
            Ok(other) => Err(helper.unexpected(&other)),
            Err(err) => Err(err),
        }
    }

    /// The query for the plugin's record. What does not fit is an error:
    /// upstream cuts it off, which makes it another query.
    fn encode(&self, query: &IndexQuery) -> Result<DsxSearch, PluginError> {
        let check = |what: &str, text: &[u8], room: usize| {
            if text.len() < room && !text.contains(&0) {
                return Ok(text.to_vec());
            }
            Err(PluginError::Failed {
                plugin: self.name(),
                message: format!("{what} is too long for a search plugin"),
                kind: io::ErrorKind::InvalidInput,
            })
        };
        let size = |size: Option<u64>| size.map(|s| i64::try_from(s).unwrap_or(i64::MAX));
        let text = query.text.as_deref();
        Ok(DsxSearch {
            start: check(
                "the folder to search in",
                query.start.as_os_str().as_encoded_bytes(),
                TEXT_LEN,
            )?,
            mask: check("the file mask", query.mask.as_bytes(), TEXT_LEN)?,
            attributes: check(
                "the attributes",
                query.attributes.as_bytes(),
                ATTRIBUTES_LEN,
            )?,
            case_sensitive: query.case_sensitive,
            date_from: query.modified_from.and_then(date_time),
            date_to: query.modified_to.and_then(date_time),
            size_from: size(query.size_min),
            size_to: size(query.size_max),
            text: text
                .map(|text| check("the text to find", text.as_bytes(), TEXT_LEN))
                .transpose()?,
            not_containing: query.not_containing,
        })
    }
}

/// `time` as `TDateTime`: days since 1899-12-30 in local time.
fn date_time(time: SystemTime) -> Option<f64> {
    let local = Timestamp::try_from(time).ok()?.to_zoned(TimeZone::system());
    Some(days(local.datetime()))
}

fn days(time: civil::DateTime) -> f64 {
    let start = civil::date(1899, 12, 30).at(0, 0, 0, 0);
    time.duration_since(start).as_secs_f64() / 86_400.0
}

impl FileIndex for DsxPlugin {
    fn find(
        &self,
        query: &IndexQuery,
        control: &Control,
        on_event: &mut dyn FnMut(IndexEvent) -> bool,
    ) -> Result<(), String> {
        self.search(query, control, on_event)
            .map_err(|err| err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_days() {
        assert_eq!(days(civil::date(1899, 12, 31).at(12, 0, 0, 0)), 1.5);
        assert_eq!(days(civil::date(2026, 1, 2).at(18, 0, 0, 0)), 46024.75);
    }

    #[test]
    fn nothing_is_cut_off() {
        let plugin = DsxPlugin::new("/p/x.dsx".into(), "/c".into());
        let query = |mask: String| IndexQuery {
            mask,
            ..IndexQuery::default()
        };
        assert!(plugin.encode(&query("x".repeat(1023))).is_ok());
        let err = plugin.encode(&query("x".repeat(1024))).unwrap_err();
        assert!(err.to_string().contains("file mask"), "{err}");
        assert!(plugin.encode(&query("a\0b".into())).is_err());
    }
}
