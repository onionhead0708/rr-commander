// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A content plugin written in Lua (upstream `TLuaWdx`,
//! `doublecmd/src/uwdxmodule.pas`, and `doublecmd/src/uluapas.pas`). Only
//! ever used in the helper process (ADR-000074).

pub(crate) mod sysutils;
mod text;

use std::{
    cell::RefCell,
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};

use mlua::{
    Error, FromLua, FromLuaMulti, Function, HookTriggers, IntoLuaMulti, Lua, Table, Value, VmState,
    chunk::{Chunk, ChunkMode},
};

use crate::{
    host,
    wdx::{
        abi::{CLOSE_FULLTEXT, FT_NOMOREFIELDS},
        decode,
        module::MAX_FIELDS,
        wire::{FieldKind, RawValue, WdxField, WdxInfo},
    },
    wfx::abi::MSGTYPE_IMPORTANTERROR,
    wire::{Failure, RawText},
};

/// A cancel is looked for after so many steps of a script.
const STEPS: u32 = 10_000;
/// Longer values are cut off, in bytes. Compiled plugins have 2 KiB.
const MAX_VALUE: usize = 32 * 1024;
/// Longer messages are cut off, in bytes.
const MAX_MESSAGE: usize = 4 * 1024;
/// So many different errors are reported.
const MAX_ERRORS: usize = 50;

/// Set once the script is told that it ends, when there is no call that
/// could be cancelled.
static ENDING: AtomicBool = AtomicBool::new(false);

/// Whether the script should stop.
fn is_cancelled() -> bool {
    !ENDING.load(Ordering::Relaxed) && host::is_cancelled()
}

/// Ends the script at the next chance.
fn check_cancel() -> mlua::Result<()> {
    match is_cancelled() {
        true => Err(Error::runtime("cancelled")),
        false => Ok(()),
    }
}

/// A string argument as `lua_tostring` gives it: numbers are converted, and
/// whatever else is no string is empty.
pub(crate) struct Bytes(pub Vec<u8>);

impl FromLua for Bytes {
    fn from_lua(value: Value, lua: &Lua) -> mlua::Result<Self> {
        let text = lua.coerce_string(value)?;
        Ok(Self(
            text.map(|text| text.as_bytes().to_vec())
                .unwrap_or_default(),
        ))
    }
}

impl Bytes {
    pub fn path(self) -> PathBuf {
        #[cfg(unix)]
        let text: std::ffi::OsString = std::os::unix::ffi::OsStringExt::from_vec(self.0);
        #[cfg(not(unix))]
        let text = self.text();
        text.into()
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0).into_owned()
    }
}

pub(crate) fn path_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    return std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()).to_owned();
    #[cfg(not(unix))]
    path.to_string_lossy().into_owned().into_bytes()
}

/// A number argument as `lua_tointeger` gives it: 0 for what is none.
pub(crate) struct Int(pub i64);

impl FromLua for Int {
    fn from_lua(value: Value, lua: &Lua) -> mlua::Result<Self> {
        Ok(Self(
            lua.coerce_number(value)?.map_or(0, |number| number as i64),
        ))
    }
}

/// An optional number argument: `None` if it is no number.
pub(crate) struct MaybeInt(pub Option<i64>);

impl FromLua for MaybeInt {
    fn from_lua(value: Value, lua: &Lua) -> mlua::Result<Self> {
        let number = lua.coerce_number(value)?;
        Ok(Self(number.map(|number| number as i64)))
    }
}

/// Looks for a cancel every `steps` steps. Once there is one, at every step:
/// otherwise a script that catches the error in a loop would go on forever.
fn watch(lua: &Lua, steps: u32) -> mlua::Result<()> {
    let triggers = HookTriggers::new().every_nth_instruction(steps);
    lua.set_global_hook(triggers, move |lua, _| {
        let wanted = if is_cancelled() { 1 } else { STEPS };
        if steps != wanted {
            watch(lua, wanted)?;
        }
        check_cancel().map(|()| VmState::Continue)
    })
}

/// What went wrong, without the list of functions it happened in.
pub(crate) fn message(error: &Error) -> String {
    if let Error::CallbackError { cause, .. } = error {
        return message(cause);
    }
    let text = error.to_string();
    let text = text.split("\nstack traceback:").next().unwrap_or_default();
    decode::text(&text.as_bytes()[..text.len().min(MAX_MESSAGE)])
}

/// The text of a script, without what is not Lua.
pub(crate) fn read(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut source = fs::read(path)?;
    if source.starts_with(b"\xef\xbb\xbf") {
        source.drain(..3);
    }
    // The line for the shell; its end stays, to count lines right.
    if source.starts_with(b"#") {
        let end = source.iter().position(|&byte| byte == b'\n');
        source.drain(..end.unwrap_or(source.len()));
    }
    Ok(source)
}

/// Lua for the script `path`, with our libraries: everything but `debug` and
/// modules in C.
pub(crate) fn state(path: &Path) -> mlua::Result<Lua> {
    let lua = Lua::new();
    watch(&lua, STEPS)?;
    prepare(&lua, path)?;
    Ok(lua)
}

pub(crate) fn chunk<'a>(lua: &Lua, path: &Path, source: Vec<u8>) -> Chunk<'a> {
    lua.load(source)
        .set_mode(ChunkMode::Text)
        .set_name(format!("@{}", path.display()))
}

/// A loaded script.
pub struct Script {
    lua: Lua,
    value: Function,
    info: WdxInfo,
    /// The errors reported so far: many files may have the same.
    errors: RefCell<HashSet<String>>,
}

impl Script {
    /// Runs `path`, which defines the functions, and initialises it
    /// (`TLuaWdx.LoadModule`).
    pub fn load(path: &Path, config_dir: &Path) -> Result<Self, Failure> {
        let failed = |err: Error| Failure::Load(message(&err));
        let source = read(path).map_err(|err| Failure::Load(err.to_string()))?;
        let lua = state(path).map_err(failed)?;
        chunk(&lua, path, source).exec().map_err(failed)?;

        let get = |name: &str| lua.globals().get::<Option<Function>>(name).ok().flatten();
        let (Some(fields), Some(value)) = (get("ContentGetSupportedField"), get("ContentGetValue"))
        else {
            return Err(Failure::Load("not a content plugin".into()));
        };
        let mut script = Self {
            value,
            info: WdxInfo::default(),
            errors: RefCell::default(),
            lua: lua.clone(),
        };
        if let Some(set) = get("ContentSetDefaultParams") {
            let ini = path_bytes(&config_dir.join("wdx.ini"));
            let ini = lua.create_string(ini).map_err(failed)?;
            script.try_call::<()>(&set, (ini, 1, 50));
        }
        script.info.fields = read_fields(&fields)?;
        if let Some(detect) = get("ContentGetDetectString")
            && let Some(Bytes(detect)) = script.try_call(&detect, ())
        {
            script.info.detect = decode::text(&detect).trim().to_owned();
        }
        let (order, flags) = (
            get("ContentGetDefaultSortOrder"),
            get("ContentGetSupportedFieldFlags"),
        );
        let number = |get: &Option<Function>, index: usize| {
            let value = get.as_ref().and_then(|get| script.try_call(get, index));
            value.map_or(0, |Int(number)| number as i32)
        };
        let numbers: Vec<_> = (0..script.info.fields.len())
            .map(|index| (number(&order, index) == -1, number(&flags, index)))
            .collect();
        for (field, (descending, flags)) in script.info.fields.iter_mut().zip(numbers) {
            (field.descending, field.flags) = (descending, flags);
        }
        Ok(script)
    }

    pub fn info(&self) -> &WdxInfo {
        &self.info
    }

    /// Calls a function of the script. Errors are reported, once each, and
    /// count as no answer, as upstream.
    fn try_call<R: FromLuaMulti>(&self, get: &Function, args: impl IntoLuaMulti) -> Option<R> {
        match get.call(args) {
            Ok(value) => Some(value),
            Err(_) if is_cancelled() => None,
            Err(err) => {
                let text = message(&err);
                let mut errors = self.errors.borrow_mut();
                if errors.len() < MAX_ERRORS && errors.insert(text.clone()) {
                    host::log(MSGTYPE_IMPORTANTERROR, text);
                }
                None
            }
        }
    }

    /// `ContentGetValue`; `None` if it was cancelled.
    fn get(&self, path: &RawText, field: i32, unit: i32) -> Option<Value> {
        if is_cancelled() {
            return None;
        }
        let name = path_bytes(&path.clone().into_path());
        let name = self.lua.create_string(name).ok();
        let value = self.try_call(&self.value, (name, field, unit, 0));
        // The value of a script that caught the error may be wrong.
        (!is_cancelled()).then(|| value.unwrap_or(Value::Nil))
    }

    fn kind(&self, field: i32) -> Option<FieldKind> {
        let field = usize::try_from(field).ok()?;
        self.info.fields.get(field).map(|field| field.kind)
    }

    /// The value of a field (`TLuaWdx.CallContentGetValueV`); `None` if it
    /// was cancelled. Of a full text only the start.
    pub fn value(&self, path: &RawText, field: i32, unit: i32) -> Option<RawValue> {
        let value = self.get(path, field, unit)?;
        if value.is_nil() {
            return Some(RawValue::Empty);
        }
        let number = |value| self.lua.coerce_number(value).ok().flatten();
        let value = match self.kind(field) {
            Some(FieldKind::Text | FieldKind::FullText | FieldKind::Choice) => {
                let text = self.lua.coerce_string(value).ok().flatten();
                text.map(|text| {
                    let bytes = text.as_bytes();
                    RawValue::Text(decode::text(&bytes[..bytes.len().min(MAX_VALUE)]))
                })
            }
            // Lua 5.1 has only floating point numbers.
            Some(FieldKind::Int) => number(value)
                .filter(|number| !number.is_nan())
                .map(|number| RawValue::Int(number as i64)),
            Some(FieldKind::Float) => number(value).map(|number| RawValue::Float {
                bits: number.to_bits(),
                text: None,
            }),
            // As everywhere in Lua, 0 is true.
            Some(FieldKind::Bool) => Some(RawValue::Bool(!matches!(value, Value::Boolean(false)))),
            Some(FieldKind::DateTime) => number(value)
                .filter(|number| *number > 0.0)
                .map(|number| RawValue::FileTime(number as u64)),
            // Upstream has no way to give these either.
            Some(FieldKind::Date | FieldKind::Time | FieldKind::Other(_)) | None => None,
        };
        Some(value.unwrap_or(RawValue::Empty))
    }

    /// The part of a full text at `offset`, empty at its end
    /// (`TLuaWdx.CallContentGetValue` with a `var UnitIndex`); `None` if it
    /// was cancelled.
    pub fn text(&self, path: &RawText, field: i32, offset: i32) -> Option<Vec<u8>> {
        let value = self.get(path, field, offset)?;
        let text = self.lua.coerce_string(value).ok().flatten();
        Some(text.map_or_else(Vec::new, |text| text.as_bytes().to_vec()))
    }

    /// No more of a full text is wanted.
    pub fn close_text(&self, path: &RawText, field: i32) {
        self.get(path, field, CLOSE_FULLTEXT);
    }

    /// `ContentPluginUnloading`, before the process ends.
    pub fn finalize(&self) {
        ENDING.store(true, Ordering::Relaxed);
        if let Ok(Some(end)) = self.lua.globals().get("ContentPluginUnloading") {
            let end: Function = end;
            self.try_call::<()>(&end, ());
        }
        sysutils::remove_temp_dir(&self.lua);
    }
}

/// `TLuaWdx.CallContentGetSupportedField`
fn read_fields(get: &Function) -> Result<Vec<WdxField>, Failure> {
    let mut fields = Vec::new();
    for index in 0..MAX_FIELDS {
        let (Bytes(name), Bytes(units), Int(kind)) = get
            .call(index)
            .map_err(|err| Failure::Load(message(&err)))?;
        if kind <= FT_NOMOREFIELDS.into() {
            return Ok(fields);
        }
        fields.push(WdxField {
            name: decode::text(&name),
            units: match &*decode::text(&units) {
                "" => Vec::new(),
                units => units.split('|').map(str::to_owned).collect(),
            },
            kind: FieldKind::from(kind as i32),
            descending: false,
            flags: 0,
        });
    }
    Err(Failure::Load("its list of fields does not end".into()))
}

/// `RegisterPackages` and `SetPackagePath`.
fn prepare(lua: &Lua, script: &Path) -> mlua::Result<()> {
    let globals = lua.globals();
    globals.set("SysUtils", sysutils::table(lua)?)?;
    globals.set("LazUtf8", text::utf8_table(lua)?)?;
    globals.set("Char", text::char_table(lua)?)?;
    for name in ["Clipbrd", "Stash", "Dialogs", "DC"] {
        let why = "cannot be used in a content plugin";
        globals.set(name, missing(lua, name, why)?)?;
    }
    let dc: Table = globals.get("DC")?;
    let log = |_: &Lua, (Bytes(text), Int(kind)): (Bytes, Int)| {
        let text = decode::text(&text[..text.len().min(MAX_MESSAGE)]);
        // `TLogMsgType`: information, success, error.
        let kind = if kind == 2 { MSGTYPE_IMPORTANTERROR } else { 0 };
        host::log(kind, text);
        Ok(())
    };
    dc.set("LogWrite", lua.create_function(log)?)?;
    sysutils::extend_os(lua)?;

    // `require` looks next to the script, not in the current directory.
    let package: Table = globals.get("package")?;
    let Bytes(path) = package.get("path")?;
    let mut dir = path_bytes(script.parent().unwrap_or(Path::new("")));
    dir.push(b'/');
    let path = match path.windows(2).position(|part| part == b"./") {
        Some(at) => [&path[..at], &dir, &path[at + 2..]].concat(),
        None => [&dir, &b"?.lua;"[..], &path].concat(),
    };
    package.set("path", lua.create_string(path)?)
}

/// A package whose functions, unless set, are an error that says `why`.
pub(crate) fn missing(lua: &Lua, package: &'static str, why: &'static str) -> mlua::Result<Table> {
    let index = move |lua: &Lua, (_, Bytes(name)): (Value, Bytes)| {
        let name = Rc::new(format!("{package}.{}", String::from_utf8_lossy(&name)));
        lua.create_function(move |_, ()| -> mlua::Result<()> {
            let text = format!("{name} {why}");
            Err(Error::runtime(text))
        })
    };
    let (table, meta) = (lua.create_table()?, lua.create_table()?);
    meta.set("__index", lua.create_function(index)?)?;
    table.set_metatable(Some(meta))?;
    Ok(table)
}
