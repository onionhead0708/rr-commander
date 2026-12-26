// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The helper's side: `Clipbrd`, `Dialogs` and `DC` for scripts run as
//! commands (`doublecmd/src/uluapas.pas`). Each call is a question to the
//! app, and the script waits for the reply.

use mlua::{Error, FromLuaMulti, IntoLua, IntoLuaMulti, Lua, Table, Value, Variadic};

use crate::{
    abi::ID_CANCEL,
    host,
    script::wire::{Request, Response, ScriptCall, ScriptReply, ScriptValue},
    secret::Secret,
    wdx::lua::{self, Bytes, Int, MaybeInt},
    wire::{Answer, Ask, RawText},
};

/// Runs a script (`ExecuteScript`).
pub fn run(call: ScriptCall) -> ScriptReply {
    let path = call.script.into_path();
    let error = match lua::read(&path) {
        Err(err) => Some(format!("{}: {err}", path.display())),
        Ok(source) => execute(&path, source, call.args)
            .err()
            .map(|err| lua::message(&err)),
    };
    ScriptReply { error }
}

fn execute(path: &std::path::Path, source: Vec<u8>, args: Vec<String>) -> mlua::Result<()> {
    let lua = lua::state(path)?;
    let globals = lua.globals();
    globals.set("Clipbrd", clipboard(&lua)?)?;
    globals.set("Dialogs", dialogs(&lua)?)?;
    window(&lua, &globals.get("DC")?)?;
    let result = lua::chunk(&lua, path, source).call::<()>(Variadic::from_iter(args));
    lua::sysutils::remove_temp_dir(&lua);
    result
}

/// Asks the app.
fn request(request: Request) -> mlua::Result<Response> {
    match host::ask(Ask::Window(request)) {
        Some(Answer::Window(response)) => Ok(response),
        _ => Err(cancelled()),
    }
}

fn cancelled() -> Error {
    Error::runtime("cancelled")
}

fn raw(text: &Bytes) -> RawText {
    RawText::from_bytes(&text.0)
}

fn bytes(text: RawText) -> Vec<u8> {
    lua::path_bytes(&text.into_path())
}

fn add<A: FromLuaMulti, R: IntoLuaMulti>(
    lua: &Lua,
    table: &Table,
    name: &str,
    f: impl Fn(&Lua, A) -> mlua::Result<R> + 'static,
) -> mlua::Result<()> {
    table.set(name, lua.create_function(f)?)
}

fn clipboard(lua: &Lua) -> mlua::Result<Table> {
    let table = lua::missing(lua, "Clipbrd", "is not available")?;
    add(lua, &table, "Clear", |_, ()| {
        request(Request::SetClipboard(None)).map(drop)
    })?;
    add(lua, &table, "GetAsText", |lua, ()| {
        let text = match request(Request::ClipboardText)? {
            Response::Text(text) => bytes(text),
            _ => Vec::new(),
        };
        lua.create_string(text)
    })?;
    add(lua, &table, "SetAsText", |_, text: Bytes| {
        request(Request::SetClipboard(Some(raw(&text)))).map(drop)
    })?;
    Ok(table)
}

fn dialogs(lua: &Lua) -> mlua::Result<Table> {
    let table = lua::missing(lua, "Dialogs", "is not available")?;
    add(
        lua,
        &table,
        "MessageBox",
        |_, (text, caption, Int(flags)): (Bytes, Bytes, Int)| {
            let ask = Ask::Message {
                caption: caption.text(),
                text: text.text(),
                flags: flags as i32,
            };
            match host::ask(ask) {
                Some(Answer::Button(button)) => Ok(button),
                Some(_) => Ok(ID_CANCEL),
                None => Err(cancelled()),
            }
        },
    )?;
    add(
        lua,
        &table,
        "InputQuery",
        |_, (caption, prompt, masked, value): (Bytes, Bytes, Option<bool>, Bytes)| {
            let ask = Ask::Input {
                caption: caption.text(),
                prompt: prompt.text(),
                masked: masked == Some(true),
                value: Secret::new(value.text()),
            };
            match host::ask(ask) {
                Some(Answer::Text(Some(text))) => Ok((true, Some(text.into_inner()))),
                Some(_) => Ok((false, None)),
                None => Err(cancelled()),
            }
        },
    )?;
    add(
        lua,
        &table,
        "InputListBox",
        |lua, (caption, prompt, items, value): (Bytes, Bytes, Value, Option<Bytes>)| {
            let Value::Table(items) = items else {
                return Ok((Value::Nil, None));
            };
            let items: Vec<Bytes> = items.sequence_values().collect::<mlua::Result<_>>()?;
            let selected = value.and_then(|value| items.iter().position(|i| i.0 == value.0));
            let choice = request(Request::Choose {
                caption: caption.text(),
                prompt: prompt.text(),
                items: items.iter().map(Bytes::text).collect(),
                selected,
            })?;
            Ok(match choice {
                Response::Choice(Some(at)) if at < items.len() => (
                    Value::String(lua.create_string(&items[at].0)?),
                    Some(at + 1),
                ),
                _ => (Value::Nil, None),
            })
        },
    )?;
    Ok(table)
}

impl IntoLua for ScriptValue {
    fn into_lua(self, lua: &Lua) -> mlua::Result<Value> {
        match self {
            Self::Nil => Ok(Value::Nil),
            Self::Bool(value) => value.into_lua(lua),
            Self::Int(value) => value.into_lua(lua),
            Self::Float(value) => value.into_lua(lua),
            Self::Text(value) => value.into_lua(lua),
        }
    }
}

/// The functions of `DC` besides `LogWrite`.
fn window(lua: &Lua, table: &Table) -> mlua::Result<()> {
    add(lua, table, "CurrentPanel", |_, MaybeInt(activate)| {
        Ok(match request(Request::Panel { activate })? {
            Response::Panel(panel) => panel,
            _ => 0,
        })
    })?;
    add(
        lua,
        table,
        "ExecuteCommand",
        |_, (name, params): (Bytes, Variadic<Bytes>)| {
            let command = Request::Command {
                name: name.text(),
                params: params.iter().map(Bytes::text).collect(),
            };
            Ok(request(command)? == Response::Bool(true))
        },
    )?;
    add(lua, table, "ExpandVar", |lua, text: Bytes| {
        let text = match request(Request::Expand(raw(&text)))? {
            Response::Text(text) => bytes(text),
            _ => Vec::new(),
        };
        lua.create_string(text)
    })?;
    add(
        lua,
        table,
        "GetPluginField",
        |_, (path, plugin, Int(field), Int(unit)): (Bytes, Bytes, Int, Int)| {
            let field = Request::PluginField {
                path: raw(&path),
                plugin: plugin.text(),
                field,
                unit,
            };
            Ok(match request(field)? {
                Response::Value(value) => value,
                _ => ScriptValue::Nil,
            })
        },
    )?;
    add(
        lua,
        table,
        "GoToFile",
        |_, (path, active): (Bytes, Option<bool>)| {
            request(Request::GoTo {
                path: raw(&path),
                active: active != Some(false),
            })
            .map(drop)
        },
    )
}
