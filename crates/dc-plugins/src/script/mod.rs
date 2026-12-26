// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Lua scripts run as commands (`cm_ExecuteScript`, ADR-000112; upstream
//! `ExecuteScript`, `doublecmd/src/uluapas.pas`).
//!
//! A script runs in a helper process of its own and gets the libraries of
//! content plugins in Lua (ADR-000074). What it wants from the main window
//! comes to a [`ScriptWindow`], on the thread that runs the script.

pub(crate) mod window;
pub(crate) mod wire;

use std::{path::PathBuf, time::Duration};

use dc_core::Control;

use crate::{
    helper::{Caller, Helper},
    plugin::{PluginError, PluginFile},
    prompts::PluginPrompts,
    wire::{Answer, Ask, FromHelper, RawText, ToHelper},
};
pub use wire::ScriptValue;
use wire::{Request, Response, ScriptCall};

/// The main window as a script sees it. Every call may block; one that is
/// cancelled should return soon, with whatever it likes.
pub trait ScriptWindow: PluginPrompts {
    /// The text on the clipboard, if there is any.
    fn clipboard(&self, control: &Control) -> Option<String>;
    /// Puts a text on the clipboard, or empties it.
    fn set_clipboard(&self, text: Option<String>, control: &Control);
    /// Lets the user pick one of `items`.
    fn choose(&self, list: ChooseList, control: &Control) -> Option<usize>;
    /// Which panel is active (0 is left, 1 is right), before `activate`
    /// becomes it.
    fn panel(&self, activate: Option<i64>, control: &Control) -> i64;
    /// Runs a command (`cm_*`); `false` if there is none of this name.
    fn command(&self, name: &str, params: Vec<String>, control: &Control) -> bool;
    /// Replaces the percent variables of `text`.
    fn expand(&self, text: &str, control: &Control) -> String;
    /// The value of a content plugin's field, both by number.
    fn plugin_field(&self, field: FieldOf, control: &Control) -> ScriptValue;
    /// Shows `path` in the active panel or in the other one.
    fn go_to(&self, path: PathBuf, active: bool, control: &Control);
}

/// A list to pick from (`InputListBox`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChooseList {
    /// The script's file name.
    pub script: String,
    /// The window title; may be empty.
    pub caption: String,
    /// What to pick.
    pub prompt: String,
    /// The list.
    pub items: Vec<String>,
    /// The item to start with.
    pub selected: Option<usize>,
}

/// A field of a file (`GetPluginField`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldOf {
    /// The file.
    pub path: PathBuf,
    /// The plugin's name in the settings, in any case.
    pub plugin: String,
    /// The number of the field.
    pub field: usize,
    /// The number of the unit.
    pub unit: i32,
}

/// A Lua script. Nothing is loaded until it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Script {
    file: PluginFile,
}

impl Script {
    /// The script `path`.
    pub fn new(path: PathBuf) -> Self {
        Self {
            file: PluginFile::new(path, PathBuf::new()),
        }
    }

    /// Uses `program` as helper instead of this one. It must call
    /// [`crate::host::run_if_requested`] first in its `main`.
    pub fn with_helper(mut self, program: PathBuf) -> Self {
        self.file.helper = Some(program);
        self
    }

    /// How long a cancelled script may take to stop before it is ended
    /// (default: 2 seconds).
    pub fn with_grace(mut self, grace: Duration) -> Self {
        self.file.grace = grace;
        self
    }

    /// Its file name, for messages.
    pub fn name(&self) -> String {
        self.file.name()
    }

    /// Runs the script to its end. Blocking.
    pub fn run(
        &self,
        args: Vec<String>,
        window: &dyn ScriptWindow,
        control: &Control,
    ) -> Result<(), PluginError> {
        let name = self.name();
        let log_name = name.clone();
        // `TLogMsgType` as `LogWrite` passes it on.
        let log = move |kind, text: String| match kind {
            0 => tracing::info!(script = log_name, "{text}"),
            _ => tracing::warn!(script = log_name, "{text}"),
        };
        let caller = &mut WindowCaller {
            script: &name,
            window,
            control,
        };
        let mut helper = Helper::start(&self.file, Some(Box::new(log)), caller)?;
        let call = ToHelper::Script(ScriptCall {
            script: RawText::from_path(&std::path::absolute(&self.file.path)?),
            args,
        });
        match helper.call(call, caller) {
            // However a script ends that nobody needs any more.
            _ if control.is_cancelled() => Err(PluginError::Cancelled),
            Ok(FromHelper::Script(reply)) => match reply.error {
                None => Ok(()),
                Some(message) => Err(PluginError::Script(message)),
            },
            Ok(other) => Err(helper.unexpected(&other)),
            // `os.exit()`
            Err(PluginError::Crashed { ending, .. }) if ending.code == Some(0) => Ok(()),
            Err(err) => Err(err),
        }
    }
}

struct WindowCaller<'a> {
    script: &'a str,
    window: &'a dyn ScriptWindow,
    control: &'a Control,
}

impl Caller for WindowCaller<'_> {
    fn cancelled(&self) -> bool {
        self.control.is_cancelled()
    }

    fn control(&self) -> Control {
        self.control.clone()
    }

    fn ask(&mut self, ask: Ask) -> Answer {
        // A paused script stops at its next question.
        let _ = self.control.check();
        match ask {
            Ask::Window(_) if self.control.is_cancelled() => Answer::Window(Response::Done),
            Ask::Window(request) => Answer::Window(self.answer(request)),
            ask => crate::prompts::answer(self.window, self.script, ask, self.control),
        }
    }
}

impl WindowCaller<'_> {
    fn answer(&self, request: Request) -> Response {
        let (window, control) = (self.window, self.control);
        match request {
            Request::ClipboardText => {
                Response::Text(RawText::Text(window.clipboard(control).unwrap_or_default()))
            }
            Request::SetClipboard(text) => {
                window.set_clipboard(text.map(|text| text.display()), control);
                Response::Done
            }
            Request::Choose {
                caption,
                prompt,
                items,
                selected,
            } => {
                let list = ChooseList {
                    script: self.script.to_owned(),
                    caption,
                    prompt,
                    items,
                    selected,
                };
                Response::Choice(window.choose(list, control))
            }
            Request::Panel { activate } => Response::Panel(window.panel(activate, control)),
            Request::Command { name, params } => {
                Response::Bool(window.command(&name, params, control))
            }
            // Text that is not Unicode has no variables we could find.
            Request::Expand(RawText::Text(text)) => {
                Response::Text(RawText::Text(window.expand(&text, control)))
            }
            Request::Expand(text) => Response::Text(text),
            Request::PluginField {
                path,
                plugin,
                field,
                unit,
            } => Response::Value(match (usize::try_from(field), i32::try_from(unit)) {
                (Ok(field), Ok(unit)) => {
                    let path = path.into_path();
                    window.plugin_field(
                        FieldOf {
                            path,
                            plugin,
                            field,
                            unit,
                        },
                        control,
                    )
                }
                _ => ScriptValue::Nil,
            }),
            Request::GoTo { path, active } => {
                window.go_to(path.into_path(), active, control);
                Response::Done
            }
        }
    }
}
