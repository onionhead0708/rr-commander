// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The part of the protocol ([`crate::wire`]) for scripts run as commands.

use serde::{Deserialize, Serialize};

use crate::wire::RawText;

/// Run a script; once per helper.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct ScriptCall {
    pub script: RawText,
    pub args: Vec<String>,
}

/// It ended, perhaps with an error.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct ScriptReply {
    pub error: Option<String>,
}

/// What a script wants from the main window.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Request {
    /// `Clipbrd.GetAsText`. → `Text`
    ClipboardText,
    /// `Clipbrd.SetAsText` and `Clear` (`None`). → `Done`
    SetClipboard(Option<RawText>),
    /// `Dialogs.InputListBox`. → `Choice`
    Choose {
        caption: String,
        prompt: String,
        items: Vec<String>,
        /// The item to start with.
        selected: Option<usize>,
    },
    /// `DC.CurrentPanel`: 0 is left, 1 is right. → `Panel`, as it was
    Panel { activate: Option<i64> },
    /// `DC.ExecuteCommand`. → `Bool`: whether there is such a command
    Command { name: String, params: Vec<String> },
    /// `DC.ExpandVar`. → `Text`
    Expand(RawText),
    /// `DC.GetPluginField`. → `Value`
    PluginField {
        path: RawText,
        plugin: String,
        field: i64,
        unit: i64,
    },
    /// `DC.GoToFile`. → `Done`
    GoTo { path: RawText, active: bool },
}

/// The reply to a [`Request`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Response {
    /// Nothing to tell, or nobody is there.
    #[default]
    Done,
    Text(RawText),
    Bool(bool),
    /// The position in the list; `None` if it was closed.
    Choice(Option<usize>),
    Panel(i64),
    Value(ScriptValue),
}

/// The value of a content plugin's field, as Lua gets it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScriptValue {
    /// `nil`
    #[default]
    Nil,
    /// `true` or `false`
    Bool(bool),
    /// A whole number, or seconds since 1970.
    Int(i64),
    /// Another number.
    Float(f64),
    /// A text.
    Text(String),
}
