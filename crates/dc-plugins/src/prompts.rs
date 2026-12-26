// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What a plugin may ask the user (the extension API's dialogs,
//! `doublecmd/src/fdialogbox.pas`, and `ChangeVolProc`,
//! `doublecmd/src/uwcxmodule.pas`). As with operation questions
//! ([`dc_core::ask`]) the worker thread waits for the reply, never the UI.

use std::{fmt, path::PathBuf};

use dc_core::Control;

use crate::{abi, callbacks::cancel_button, secret::Secret, wfx::passwords, wire};

/// Asks for a line of text (`InputBox`).
#[derive(Clone, PartialEq, Eq)]
pub struct InputPrompt {
    /// The plugin's file name.
    pub plugin: String,
    /// The window title; may be empty.
    pub caption: String,
    /// What to type.
    pub prompt: String,
    /// Whether the text is a secret, to be shown as dots.
    pub masked: bool,
    /// The text to start with.
    pub value: String,
}

/// Without the text if it is a secret.
impl fmt::Debug for InputPrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = if self.masked { "…" } else { &self.value };
        f.debug_struct("InputPrompt")
            .field("plugin", &self.plugin)
            .field("caption", &self.caption)
            .field("prompt", &self.prompt)
            .field("masked", &self.masked)
            .field("value", &value)
            .finish()
    }
}

/// A button of a [`MessagePrompt`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Button {
    Ok,
    Cancel,
    Abort,
    Retry,
    Ignore,
    Yes,
    No,
}

impl Button {
    fn id(self) -> i32 {
        match self {
            Self::Ok => abi::ID_OK,
            Self::Cancel => abi::ID_CANCEL,
            Self::Abort => abi::ID_ABORT,
            Self::Retry => abi::ID_RETRY,
            Self::Ignore => abi::ID_IGNORE,
            Self::Yes => abi::ID_YES,
            Self::No => abi::ID_NO,
        }
    }
}

/// The symbol of a [`MessagePrompt`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Icon {
    None,
    Error,
    Question,
    Warning,
    Information,
}

/// A message with buttons (`MessageBox`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessagePrompt {
    /// The plugin's file name.
    pub plugin: String,
    /// The window title; may be empty.
    pub caption: String,
    /// The message.
    pub text: String,
    /// The symbol to show.
    pub icon: Icon,
    /// The buttons, in display order.
    pub buttons: Vec<Button>,
    /// The button for Enter.
    pub default: Button,
    /// The button that closing the dialog stands for.
    pub on_close: Button,
}

impl MessagePrompt {
    fn new(plugin: &str, caption: String, text: String, flags: i32) -> Self {
        use Button::*;
        let buttons = match flags & 0xf {
            abi::MB_OKCANCEL => vec![Ok, Cancel],
            abi::MB_ABORTRETRYIGNORE => vec![Abort, Retry, Ignore],
            abi::MB_YESNOCANCEL => vec![Yes, No, Cancel],
            abi::MB_YESNO => vec![Yes, No],
            abi::MB_RETRYCANCEL => vec![Retry, Cancel],
            _ => vec![Ok],
        };
        let default = buttons
            .get((flags >> 8 & 0xf) as usize)
            .unwrap_or(&buttons[0]);
        let close = cancel_button(flags);
        let on_close = buttons
            .iter()
            .find(|b| b.id() == close)
            .unwrap_or(&buttons[0]);
        Self {
            plugin: plugin.to_owned(),
            caption,
            text,
            icon: match flags & 0xf0 {
                0x10 => Icon::Error,
                0x20 => Icon::Question,
                0x30 => Icon::Warning,
                0x40 => Icon::Information,
                _ => Icon::None,
            },
            default: *default,
            on_close: *on_close,
            buttons,
        }
    }
}

/// A message with buttons the plugin names (`MsgChoiceBox`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoicePrompt {
    /// The plugin's file name.
    pub plugin: String,
    /// The window title; may be empty.
    pub caption: String,
    /// The message.
    pub text: String,
    /// The buttons' labels, in display order.
    pub buttons: Vec<String>,
    /// The index of the button for Enter.
    pub default: Option<usize>,
    /// The index of the button for Esc.
    pub on_close: Option<usize>,
}

/// Asks where the next part of a split archive is (`PK_VOL_ASK`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumePrompt {
    /// The plugin's file name.
    pub plugin: String,
    /// Where the plugin expects it.
    pub path: PathBuf,
}

/// Something that can ask the user for a plugin. Each method waits for the
/// reply, or until `control` is cancelled. The defaults answer as if the
/// user cancelled.
pub trait PluginPrompts: Send + Sync {
    /// The text typed, or `None`.
    fn input(&self, prompt: InputPrompt, control: &Control) -> Option<String> {
        let _ = (prompt, control);
        None
    }

    /// One of [`MessagePrompt::buttons`]; anything else counts as
    /// [`MessagePrompt::on_close`].
    fn message(&self, prompt: MessagePrompt, control: &Control) -> Button {
        let _ = control;
        prompt.on_close
    }

    /// The index of a button, or `None` for closing the dialog.
    fn choice(&self, prompt: ChoicePrompt, control: &Control) -> Option<usize> {
        let _ = (prompt, control);
        None
    }

    /// Where the volume is, or `None` to stop.
    fn next_volume(&self, prompt: VolumePrompt, control: &Control) -> Option<PathBuf> {
        let _ = (prompt, control);
        None
    }
}

/// Cancels everything: for tests, file promises and before the UI is there.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoPrompts;

impl PluginPrompts for NoPrompts {}

/// Has `prompts` answer a question of the plugin.
pub(crate) fn answer(
    prompts: &dyn PluginPrompts,
    plugin: &str,
    ask: wire::Ask,
    control: &Control,
) -> wire::Answer {
    use wire::{Answer, Ask, RawText};
    let cancelled = control.is_cancelled();
    let plugin = plugin.to_owned();
    match ask {
        Ask::Input {
            caption,
            prompt,
            masked,
            value,
        } => Answer::Text(if cancelled {
            None
        } else {
            let prompt = InputPrompt {
                plugin,
                caption,
                prompt,
                masked,
                value: value.into_inner(),
            };
            prompts.input(prompt, control).map(Secret::new)
        }),
        // Only scripts have a window (`crate::script`).
        Ask::Window(_) => Answer::Window(Default::default()),
        // A session with a place for them answers before it comes here.
        Ask::Password(request) => Answer::Password(passwords::answer(None, &request, control)),
        Ask::Message {
            caption,
            text,
            flags,
        } => {
            let prompt = MessagePrompt::new(&plugin, caption, text, flags);
            let (buttons, on_close) = (prompt.buttons.clone(), prompt.on_close);
            let button = if cancelled {
                on_close
            } else {
                prompts.message(prompt, control)
            };
            Answer::Button(
                if buttons.contains(&button) {
                    button
                } else {
                    on_close
                }
                .id(),
            )
        }
        Ask::Choice {
            caption,
            text,
            buttons,
            default,
            on_close,
        } => {
            let count = buttons.len();
            let index = |i: i32| usize::try_from(i).ok().filter(|i| *i < count);
            let choice = if cancelled {
                None
            } else {
                prompts.choice(
                    ChoicePrompt {
                        plugin,
                        caption,
                        text,
                        buttons,
                        default: index(default),
                        on_close: index(on_close),
                    },
                    control,
                )
            };
            Answer::Button(choice.filter(|i| *i < count).map_or(on_close, |i| i as i32))
        }
        Ask::Volume { path, notify: true } => {
            tracing::debug!(plugin, volume = path.display(), "next volume");
            Answer::Volume((!cancelled).then_some(path))
        }
        Ask::Volume {
            path,
            notify: false,
        } => Answer::Volume(if cancelled {
            None
        } else {
            prompts
                .next_volume(
                    VolumePrompt {
                        plugin,
                        path: path.into_path(),
                    },
                    control,
                )
                .map(|path| RawText::from_path(&path))
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_not_shown() {
        let mut prompt = InputPrompt {
            plugin: "p".into(),
            caption: String::new(),
            prompt: "Password:".into(),
            masked: true,
            value: "geheim".into(),
        };
        assert!(!format!("{prompt:?}").contains("geheim"));
        prompt.masked = false;
        assert!(format!("{prompt:?}").contains("geheim"));
    }

    #[test]
    fn message_flags() {
        let prompt = MessagePrompt::new("p", String::new(), "t".into(), 0x3 | 0x20 | 0x100);
        assert_eq!(
            prompt.buttons,
            [Button::Yes, Button::No, Button::Cancel],
            "MB_YESNOCANCEL"
        );
        assert_eq!(prompt.icon, Icon::Question);
        assert_eq!(prompt.default, Button::No);
        assert_eq!(prompt.on_close, Button::Cancel);
        // A default button that is not there.
        let prompt = MessagePrompt::new("p", String::new(), "t".into(), 0x300);
        assert_eq!(prompt.default, Button::Ok);
    }
}
