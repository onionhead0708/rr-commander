// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The content functions of a loaded plugin (upstream `TPluginWDX`,
//! `doublecmd/src/uwdxmodule.pas`): a WDX plugin, or a WFX plugin that has
//! them as `FsContent…`. Only ever used in the helper process.

use std::{
    ffi::c_char,
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use libloading::Library;

use crate::{
    host,
    module::{load_library, symbol},
    turns::lock,
    wdx::{
        abi::*,
        buffer::{MAX_LEN, ValueBuffer},
        decode,
        wire::{FieldKind, RawValue, WdxField, WdxInfo},
    },
    wfx::module::{ansi, default_params, until_null, wide},
    wire::{Failure, RawText},
};

/// The size plugins are told for names and for units.
const NAME_LEN: usize = 256;
/// For the detect string.
const DETECT_LEN: usize = 2048;
/// Plugins have some hundred fields at most; one with more does not end its
/// list.
pub const MAX_FIELDS: usize = 4096;
/// How often a plugin is told again to stop. Once is not enough: plugins
/// forget it if it comes before they have really started.
const STOP_AGAIN: Duration = Duration::from_millis(50);

/// The functions of a plugin.
pub struct Module {
    /// What their names start with before `Content…`.
    prefix: &'static str,
    set_params: Option<ContentSetDefaultParams>,
    field: Option<ContentGetSupportedField>,
    value: Option<ContentGetValue>,
    value_w: Option<ContentGetValueW>,
    unloading: Option<ContentPluginUnloading>,
    stop: Arc<Stop>,
    info: WdxInfo,
}

/// A file name in the forms it has: one that is no Unicode only the first.
#[derive(Clone)]
pub struct FileName {
    ansi: Option<Vec<u8>>,
    wide: Option<Vec<u16>>,
}

impl FileName {
    pub fn new(path: &RawText) -> Self {
        Self {
            ansi: ansi(path).ok(),
            wide: wide(path).ok(),
        }
    }
}

/// Stops calls from another thread.
struct Stop {
    ansi: Option<ContentStopGetValue>,
    wide: Option<ContentStopGetValueW>,
    /// The file of the running call. Locked while the plugin is told, so
    /// that this never reaches the next call.
    running: Mutex<Option<FileName>>,
}

impl Stop {
    /// `TPluginWDX.CallContentStopGetValue`, if a call runs.
    fn call(&self) {
        let running = lock(&self.running);
        // A copy every time, as the plugin may write to it.
        let Some(mut name) = running.clone() else {
            return;
        };
        if let (Some(stop), Some(name)) = (self.wide, &mut name.wide) {
            // SAFETY: a terminated string that outlives the call. The SDK
            // has this called from another thread while a call runs.
            unsafe { stop(name.as_mut_ptr()) }
        } else if let (Some(stop), Some(name)) = (self.ansi, &mut name.ansi) {
            // SAFETY: as above.
            unsafe { stop(name.as_mut_ptr().cast()) }
        }
    }

    /// On a thread of its own for as long as the process lives.
    fn watch(&self) {
        loop {
            host::wait_for_cancel();
            self.call();
            std::thread::sleep(STOP_AGAIN);
        }
    }
}

/// Where a call runs that may be stopped.
struct Running<'a>(&'a Stop);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut running: MutexGuard<'_, _> = lock(&self.0.running);
        *running = None;
    }
}

impl Module {
    /// Loads and initialises `path` (`TPluginWDX.LoadModule`). It must have
    /// `ContentGetSupportedField`, and `ContentGetValue` in one of its
    /// forms.
    pub fn load(path: &Path, config_dir: &Path) -> Result<Self, Failure> {
        let (_, library) = load_library(path)?;
        let mut module = Self::new(&library, "");
        if !module.has_values() {
            return Err(Failure::Load("not a WDX plugin".into()));
        }
        module.set_default_params(config_dir);
        module.read_info(&library)?;
        // Never unloaded, as in `crate::module`.
        std::mem::forget(library);
        Ok(module)
    }

    /// The content functions of `library`, whose names start with `prefix`.
    /// Calls none of them.
    pub fn new(library: &Library, prefix: &'static str) -> Self {
        let name = |name: &str| format!("{prefix}{name}");
        // SAFETY: the types are those of the SDK for these names, with
        // either prefix.
        unsafe {
            Self {
                prefix,
                set_params: symbol(library, &name("ContentSetDefaultParams")),
                field: symbol(library, &name("ContentGetSupportedField")),
                value: symbol(library, &name("ContentGetValue")),
                value_w: symbol(library, &name("ContentGetValueW")),
                unloading: symbol(library, &name("ContentPluginUnloading")),
                stop: Arc::new(Stop {
                    ansi: symbol(library, &name("ContentStopGetValue")),
                    wide: symbol(library, &name("ContentStopGetValueW")),
                    running: Mutex::default(),
                }),
                info: WdxInfo::default(),
            }
        }
    }

    /// Whether it has what it takes to give values.
    pub fn has_values(&self) -> bool {
        self.field.is_some() && (self.value.is_some() || self.value_w.is_some())
    }

    /// `TPluginWDX.CallContentSetDefaultParams`
    pub fn set_default_params(&self, config_dir: &Path) {
        if let Some(set) = self.set_params {
            let params = default_params(&config_dir.join("wdx.ini"), 1, 50);
            // SAFETY: a valid structure, as large as the largest a plugin
            // may copy, that lives as long as the process.
            unsafe { set(params) };
        }
    }

    /// Asks for the fields and the detect string, and gets ready to stop
    /// calls. Once, before the first value.
    pub fn read_info(&mut self, library: &Library) -> Result<(), Failure> {
        let Some(field) = self.field else {
            return Ok(());
        };
        self.info = WdxInfo {
            fields: read_fields(field)?,
            detect: read_detect(library, self.prefix),
        };
        self.read_field_numbers(library);
        if self.stop.ansi.is_some() || self.stop.wide.is_some() {
            let stop = self.stop.clone();
            std::thread::Builder::new()
                .name("plugin-helper-stop".into())
                .spawn(move || stop.watch())
                .map_err(|err| Failure::Load(err.to_string()))?;
        }
        Ok(())
    }

    /// Sort orders and flags. The field -1 tells whether there are flags.
    fn read_field_numbers(&mut self, library: &Library) {
        let name = |name: &str| format!("{}{name}", self.prefix);
        // SAFETY: the types are those of the SDK for these names.
        let (order, flags) = unsafe {
            (
                symbol::<ContentFieldNumber>(library, &name("ContentGetDefaultSortOrder")),
                symbol::<ContentFieldNumber>(library, &name("ContentGetSupportedFieldFlags")),
            )
        };
        // SAFETY: the function takes a number.
        let flags = flags.filter(|flags| unsafe { flags(-1) } != 0);
        for (index, field) in (0..).zip(&mut self.info.fields) {
            // SAFETY: as above, of a field it has.
            field.descending = order.is_some_and(|order| unsafe { order(index) } == -1);
            // SAFETY: as above.
            field.flags = flags.map_or(0, |flags| unsafe { flags(index) });
        }
    }

    pub fn info(&self) -> &WdxInfo {
        &self.info
    }

    /// Asks for a value, or a part of a full text. The result code, and
    /// whether it came from the Unicode function; `None` if the app has
    /// cancelled already.
    pub fn value(
        &self,
        path: &RawText,
        name: &FileName,
        field: i32,
        unit: i32,
        buffer: &mut ValueBuffer,
    ) -> Result<Option<(i32, bool)>, Failure> {
        *lock(&self.stop.running) = Some(name.clone());
        let _running = Running(&self.stop);
        // After this a cancel finds the call.
        if host::is_cancelled() {
            return Ok(None);
        }
        self.call(path, name, field, unit, buffer).map(Some)
    }

    /// The values of some fields of a file, by index and unit; `None` if the
    /// app has cancelled.
    pub fn values(
        &self,
        path: &RawText,
        fields: &[(i32, i32)],
    ) -> Result<Option<Vec<RawValue>>, Failure> {
        let name = FileName::new(path);
        let mut buffer = ValueBuffer::new();
        let mut values = Vec::with_capacity(fields.len().min(host::BATCH));
        for &(field, unit) in fields {
            let Some((code, wide)) = self.value(path, &name, field, unit, &mut buffer)? else {
                return Ok(None);
            };
            // Only the start was wanted.
            if matches!(code, FT_FULLTEXT | FT_FULLTEXTW) {
                self.close_text(path, &name, field);
            }
            values.push(buffer.value(code, wide));
        }
        Ok(Some(values))
    }

    /// Lets the plugin close the file of a full text.
    pub fn close_text(&self, path: &RawText, name: &FileName, field: i32) {
        let mut buffer = ValueBuffer::new();
        // Whatever it returns.
        let _ = self.call(path, name, field, CLOSE_FULLTEXT, &mut buffer);
    }

    fn call(
        &self,
        path: &RawText,
        name: &FileName,
        field: i32,
        unit: i32,
        buffer: &mut ValueBuffer,
    ) -> Result<(i32, bool), Failure> {
        let (value, len) = (buffer.clear(), MAX_LEN as i32);
        if let (Some(get), Some(name)) = (self.value_w, &name.wide) {
            let mut name = name.clone();
            // SAFETY: a terminated string and a zeroed, aligned buffer
            // larger than the size given; both outlive the call.
            let code = unsafe { get(name.as_mut_ptr(), field, unit, value, len, 0) };
            Ok((code, true))
        } else if let (Some(get), Some(name)) = (self.value, &name.ansi) {
            let mut name = name.clone();
            // SAFETY: as above.
            let code = unsafe { get(name.as_mut_ptr().cast(), field, unit, value, len, 0) };
            Ok((code, false))
        } else {
            Err(Failure::Path(path.clone()))
        }
    }

    /// `ContentPluginUnloading`, before the process ends.
    pub fn finalize(&self) {
        if let Some(unloading) = self.unloading {
            // SAFETY: the function takes nothing, and no call runs.
            unsafe { unloading() };
        }
    }
}

/// What a plugin wrote to `buffer`, of which it was told `len` bytes.
fn name_text(buffer: &[u8], len: usize) -> String {
    decode::text(until_null(&buffer[..len]))
}

/// `TPluginWDX.CallContentGetSupportedField`
fn read_fields(get: ContentGetSupportedField) -> Result<Vec<WdxField>, Failure> {
    let mut fields = Vec::new();
    // Plugins that do not look at the size get away with it, mostly.
    let (mut name, mut units) = ([0u8; 16 * NAME_LEN], [0u8; 16 * NAME_LEN]);
    for index in 0..MAX_FIELDS {
        name.fill(0);
        units.fill(0);
        let [name_at, units_at] = [&mut name, &mut units].map(|b| b.as_mut_ptr().cast::<c_char>());
        // SAFETY: two buffers larger than the size given.
        let kind = unsafe { get(index as i32, name_at, units_at, NAME_LEN as i32) };
        if kind <= FT_NOMOREFIELDS {
            return Ok(fields);
        }
        let units = name_text(&units, NAME_LEN);
        fields.push(WdxField {
            name: name_text(&name, NAME_LEN),
            units: match &*units {
                "" => Vec::new(),
                units => units.split('|').map(str::to_owned).collect(),
            },
            kind: FieldKind::from(kind),
            descending: false,
            flags: 0,
        });
    }
    Err(Failure::Load("its list of fields does not end".into()))
}

/// `TPluginWDX.CallContentGetDetectString`
fn read_detect(library: &Library, prefix: &str) -> String {
    // SAFETY: the type is that of the SDK for this name.
    let get = unsafe {
        let name = format!("{prefix}ContentGetDetectString");
        symbol::<ContentGetDetectString>(library, &name)
    };
    let Some(get) = get else {
        return String::new();
    };
    let mut text = vec![0u8; 8 * DETECT_LEN];
    // SAFETY: a buffer larger than the size given.
    unsafe { get(text.as_mut_ptr().cast(), DETECT_LEN as i32) };
    name_text(&text, DETECT_LEN).trim().to_owned()
}
