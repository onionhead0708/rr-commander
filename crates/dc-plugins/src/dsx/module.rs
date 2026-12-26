// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A loaded DSX plugin (upstream `TDsxModule`,
//! `doublecmd/src/udsxmodule.pas`) and its one search. Only ever used in the
//! helper process.

use std::{
    ffi::{CStr, c_char},
    path::{Path, PathBuf},
    sync::{Condvar, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use crate::{
    dsx::{
        abi::*,
        wire::{DsxCall, DsxFound, DsxReply, DsxSearch},
    },
    host,
    module::{load_library, symbol},
    turns::lock,
    wfx::module::default_params,
    wire::{Failure, FromHelper, RawText},
};

/// Files are sent together for this long, or until there are
/// [`host::BATCH`].
const INTERVAL: Duration = Duration::from_millis(50);

/// What the plugin has reported. It may do so from any thread.
static FOUND: Mutex<Found> = Mutex::new(Found {
    waiting: DsxFound {
        files: Vec::new(),
        current: None,
    },
    sent: None,
    finished: false,
});
static CHANGED: Condvar = Condvar::new();
/// How to stop the running search, until it was.
static STOP: Mutex<Option<(PluginCall, i32)>> = Mutex::new(None);

struct Found {
    waiting: DsxFound,
    sent: Option<Instant>,
    /// The plugin said that it is done.
    finished: bool,
}

impl Found {
    /// Sends what waits, if it is time.
    fn send(&mut self, now: bool) {
        let due = now || self.sent.is_none_or(|sent| sent.elapsed() >= INTERVAL);
        if !due && self.waiting.files.len() < host::BATCH {
            return;
        }
        if self.waiting.files.is_empty() && self.waiting.current.is_none() {
            return;
        }
        self.sent = Some(Instant::now());
        host::send_part(FromHelper::DsxFound(std::mem::take(&mut self.waiting)));
    }
}

/// `StopSearch`, once, if the search is cancelled. Nothing may be locked.
fn stop_if_cancelled() {
    if !host::is_cancelled() {
        return;
    }
    let stop = lock(&STOP).take();
    if let Some((stop, number)) = stop {
        // SAFETY: the function takes the number the plugin gave itself. This
        // is the thread that started the search, either in a callback, as
        // upstream, or after `StartSearch` returned.
        unsafe { stop(number) };
    }
}

/// # Safety
/// `text` must be null or a terminated string.
unsafe fn text<'a>(text: *const c_char) -> &'a [u8] {
    if text.is_null() {
        return &[];
    }
    // SAFETY: by the caller.
    unsafe { CStr::from_ptr(text) }.to_bytes()
}

/// After a callback has noted what it got.
fn called_back(mut found: MutexGuard<'_, Found>) {
    found.send(false);
    drop(found);
    CHANGED.notify_all();
    // Upstream's "Cancel" reaches a plugin that searches on our thread only
    // here (`Application.ProcessMessages` in `SAddFileProc`), and from no
    // other thread.
    if host::is_main_thread() {
        stop_if_cancelled();
    }
}

/// `SAddFileProc` (`doublecmd/src/fFindDlg.pas`)
unsafe extern "system" fn add_file(_: i32, file: *const c_char) {
    // SAFETY: the plugin gives a terminated string.
    let file = unsafe { text(file) };
    let mut found = lock(&FOUND);
    if file.is_empty() {
        found.finished = true;
    } else if !found.finished {
        found.waiting.files.push(RawText::from_bytes(file));
    }
    called_back(found);
}

/// `SUpdateStatusProc` (`doublecmd/src/fFindDlg.pas`)
unsafe extern "system" fn update_status(_: i32, file: *const c_char, _: i32) {
    // SAFETY: the plugin gives a terminated string.
    let file = unsafe { text(file) };
    let mut found = lock(&FOUND);
    if !file.is_empty() && !found.finished {
        found.waiting.current = Some(RawText::from_bytes(file));
    }
    called_back(found);
}

struct Module {
    init: Init,
    start: StartSearch,
    stop: Option<PluginCall>,
    finalize: Option<PluginCall>,
    config_dir: PathBuf,
}

/// The plugin of this process.
#[derive(Default)]
pub struct Server {
    module: Option<Module>,
    /// What it called itself.
    number: Option<i32>,
}

impl Module {
    /// `TDsxModule.LoadModule`. All functions are mandatory by the SDK;
    /// upstream does without those that are missing.
    fn load(path: &Path, config_dir: &Path) -> Result<Self, Failure> {
        let (_, library) = load_library(path)?;
        let get = &library;
        // SAFETY: the types are those of the SDK for these names.
        let (init, start, stop, finalize) = unsafe {
            (
                symbol::<Init>(get, "Init"),
                symbol::<StartSearch>(get, "StartSearch"),
                symbol::<PluginCall>(get, "StopSearch"),
                symbol::<PluginCall>(get, "Finalize"),
            )
        };
        let (Some(init), Some(start)) = (init, start) else {
            return Err(Failure::Load("not a DSX plugin".into()));
        };
        // Never unloaded, as in `crate::module`.
        std::mem::forget(library);
        Ok(Self {
            init,
            start,
            stop,
            finalize,
            config_dir: config_dir.to_owned(),
        })
    }
}

/// `to` is zeroed and stays terminated.
fn fill(to: &mut [u8], text: &[u8]) {
    let len = text.len().min(to.len() - 1);
    to[..len].copy_from_slice(&text[..len]);
}

/// `TfrmFindDlg.FindOptionsToDSXSearchRec` (`doublecmd/src/fFindDlg.pas`)
fn record(search: &DsxSearch) -> Box<SearchRecord> {
    let mut record = Box::new(SearchRecord {
        start_path: [0; TEXT_LEN],
        file_mask: [0; TEXT_LEN],
        attributes: ANY_FILE,
        attrib_str: [0; ATTRIBUTES_LEN],
        case_sensitive: search.case_sensitive.into(),
        is_date_from: search.date_from.is_some().into(),
        is_date_to: search.date_to.is_some().into(),
        is_time_from: search.date_from.is_some().into(),
        is_time_to: search.date_to.is_some().into(),
        date_time_from: search.date_from.unwrap_or(0.0),
        date_time_to: search.date_to.unwrap_or(0.0),
        is_file_size_from: search.size_from.is_some().into(),
        is_file_size_to: search.size_to.is_some().into(),
        file_size_from: search.size_from.unwrap_or(0),
        file_size_to: search.size_to.unwrap_or(0),
        is_find_text: search.text.is_some().into(),
        find_text: [0; TEXT_LEN],
        is_replace_text: 0,
        replace_text: [0; TEXT_LEN],
        not_containing_text: search.not_containing.into(),
    });
    fill(&mut record.start_path, &search.start);
    fill(&mut record.file_mask, &search.mask);
    fill(&mut record.attrib_str, &search.attributes);
    fill(
        &mut record.find_text,
        search.text.as_deref().unwrap_or_default(),
    );
    record
}

impl Server {
    /// Before the process ends.
    pub fn finish(&self) {
        let finalize = self.module.as_ref().and_then(|module| module.finalize);
        if let (Some(finalize), Some(number)) = (finalize, self.number) {
            // SAFETY: the function takes the number the plugin gave itself;
            // the search is over or was stopped.
            unsafe { finalize(number) };
        }
    }

    pub fn call(&mut self, call: DsxCall) -> Result<DsxReply, Failure> {
        match call {
            DsxCall::Load { plugin, config_dir } => {
                self.module = Some(Module::load(&plugin.into_path(), &config_dir.into_path())?);
                Ok(DsxReply::Loaded)
            }
            DsxCall::Search(search) => match &self.module {
                Some(module) if self.number.is_none() => {
                    self.number = Some(module.search(&search));
                    Ok(DsxReply::Done)
                }
                _ => Err(Failure::Load("no plugin was loaded".into())),
            },
        }
    }
}

impl Module {
    /// `TfrmFindDlg.cm_Start`: until the plugin says that it is done or the
    /// app cancels. The number of the plugin.
    fn search(&self, search: &DsxSearch) -> i32 {
        let params = default_params(&self.config_dir.join("dsx.ini"), 0, 10);
        // SAFETY: a valid structure that lives as long as the process, and
        // functions that can be called from any thread.
        let number = unsafe { (self.init)(params, add_file, update_status) };
        *lock(&STOP) = self.stop.map(|stop| (stop, number));
        // It may go on using the record on a thread of its own.
        let record = Box::into_raw(record(search));
        if !host::is_cancelled() {
            // SAFETY: the plugin's own number and a valid record that lives
            // as long as the process.
            unsafe { (self.start)(number, record) };
        }
        let mut found = lock(&FOUND);
        while !found.finished && !host::is_cancelled() {
            found.send(false);
            found = CHANGED
                .wait_timeout(found, INTERVAL / 2)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        found.send(true);
        drop(found);
        stop_if_cancelled();
        number
    }
}
