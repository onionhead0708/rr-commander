// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Options ▸ Keyboard ▸ Hot keys (upstream `TfrmOptionsHotkeys`,
//! `doublecmd/src/frames/foptionshotkeys.pas`): the commands with their
//! keys in the main window, a filter, and the keys of the chosen command
//! to add, change or delete. Other forms' keys (viewer, editor, …) are
//! kept as they are.

use dc_config::Hotkey;
use gpui::{
    AppContext as _, ClickEvent, Context, Entity, Render, Subscription, Window, div, prelude::*,
    px, uniform_list,
};
use gpui_component::{
    ActiveTheme as _,
    checkbox::Checkbox,
    input::{Input, InputState},
};

use crate::{
    dialog::button,
    i18n::{tr, trf},
    keymap,
};

/// Upstream's control name for keys that work only in the file panels.
const FILES_PANEL: &str = "Files Panel";

/// The page.
pub struct HotkeysPage {
    /// All keys, of every form.
    hotkeys: Vec<Hotkey>,
    filter: Entity<InputState>,
    /// The chosen command and, of its keys, the chosen one (index into
    /// `hotkeys`).
    command: Option<&'static str>,
    key: Option<usize>,
    /// The key's fields.
    shortcut: Entity<InputState>,
    params: Entity<InputState>,
    panel_only: bool,
    message: Option<String>,
    _subscriptions: Vec<Subscription>,
}

/// The commands whose name, caption or keys hold `filter`.
fn matching(hotkeys: &[Hotkey], filter: &str) -> Vec<&'static str> {
    let filter = filter.trim().to_lowercase();
    let mut commands: Vec<&'static str> = crate::actions::COMMANDS.to_vec();
    commands.sort_unstable_by_key(|c| c.to_lowercase());
    commands.retain(|command| {
        filter.is_empty()
            || command.to_lowercase().contains(&filter)
            || crate::toolbar::command_hint(command)
                .to_lowercase()
                .contains(&filter)
            || keys_of(hotkeys, command).to_lowercase().contains(&filter)
    });
    commands
}

/// The main window's keys of `command`, for the list.
fn keys_of(hotkeys: &[Hotkey], command: &str) -> String {
    hotkeys
        .iter()
        .filter(|h| h.form == "Main" && h.command == command)
        .map(|h| h.shortcuts.join(" "))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The shortcut typed in the field, as upstream stores it (chords split
/// by spaces), or what is wrong with it.
fn parse_keys(text: &str) -> Result<Vec<String>, String> {
    let keys: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
    if keys.is_empty() {
        return Err(tr("Type a key, e.g. Ctrl+Shift+F5").into());
    }
    match keys.iter().find(|k| keymap::parse_shortcut(k).is_none()) {
        Some(bad) => Err(format!("{bad} is not a key RR Commander knows")),
        None => Ok(keys),
    }
}

impl HotkeysPage {
    pub fn new(hotkeys: &[Hotkey], window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hotkeys = if hotkeys.is_empty() {
            keymap::default_hotkeys()
        } else {
            hotkeys.to_vec()
        };
        let mut input = |hint: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(hint))
        };
        let filter = input(tr("Filter: command, description or key"), cx);
        let shortcut = input(tr("Ctrl+Shift+F5 (chords: Ctrl+K Ctrl+C)"), cx);
        let params = input("parameters, separated by ;", cx);
        let subscriptions = vec![cx.observe(&filter, |_, _, cx| cx.notify())];
        Self {
            hotkeys,
            filter,
            command: None,
            key: None,
            shortcut,
            params,
            panel_only: false,
            message: None,
            _subscriptions: subscriptions,
        }
    }

    /// What to store: an empty list while the keys are upstream's
    /// defaults, so later defaults still arrive.
    pub fn value(&self) -> Vec<Hotkey> {
        if self.hotkeys == keymap::default_hotkeys() {
            Vec::new()
        } else {
            self.hotkeys.clone()
        }
    }

    fn choose_command(
        &mut self,
        command: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.command = Some(command);
        let first = self
            .hotkeys
            .iter()
            .position(|h| h.form == "Main" && h.command == command);
        self.choose_key(first, window, cx);
    }

    fn choose_key(&mut self, key: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.key = key;
        self.message = None;
        let hotkey = key.and_then(|i| self.hotkeys.get(i));
        let shortcut = hotkey.map(|h| h.shortcuts.join(" ")).unwrap_or_default();
        let params = hotkey.map(|h| h.params.join(";")).unwrap_or_default();
        self.panel_only = hotkey.is_some_and(|h| h.controls.iter().any(|c| c == FILES_PANEL));
        self.shortcut
            .update(cx, |input, cx| input.set_value(shortcut, window, cx));
        self.params
            .update(cx, |input, cx| input.set_value(params, window, cx));
        cx.notify();
    }

    /// The key the fields describe, for the chosen command.
    fn field_key(&self, cx: &gpui::App) -> Result<Hotkey, String> {
        let command = self.command.ok_or(tr("Choose a command first"))?;
        let shortcuts = parse_keys(&self.shortcut.read(cx).value())?;
        let params = self.params.read(cx).value();
        Ok(Hotkey {
            form: "Main".into(),
            shortcuts,
            command: command.into(),
            params: params
                .split(';')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_owned)
                .collect(),
            controls: if self.panel_only {
                vec![FILES_PANEL.into()]
            } else {
                Vec::new()
            },
        })
    }

    /// Adds the fields as a new key (`None`) or puts them in place of key
    /// `at`; another command's same key is taken away from it, as
    /// upstream asks to.
    fn store(&mut self, at: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let hotkey = match self.field_key(cx) {
            Ok(hotkey) => hotkey,
            Err(message) => {
                self.message = Some(message);
                cx.notify();
                return;
            }
        };
        let taken: Vec<usize> = (self.hotkeys.iter().enumerate())
            .filter(|(i, h)| {
                Some(*i) != at
                    && h.form == "Main"
                    && h.shortcuts == hotkey.shortcuts
                    && h.controls == hotkey.controls
            })
            .map(|(i, _)| i)
            .collect();
        let from: Vec<String> = taken
            .iter()
            .map(|&i| self.hotkeys[i].command.clone())
            .collect();
        let mut index = match at {
            Some(at) => {
                self.hotkeys[at] = hotkey;
                at
            }
            None => {
                self.hotkeys.push(hotkey);
                self.hotkeys.len() - 1
            }
        };
        for &i in taken.iter().rev() {
            self.hotkeys.remove(i);
            if i < index {
                index -= 1;
            }
        }
        self.choose_key(Some(index), window, cx);
        if !from.is_empty() {
            self.message = Some(trf!("The key was taken from {}.", from.join(", ")));
        }
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.key else { return };
        self.hotkeys.remove(at);
        if let Some(command) = self.command {
            self.choose_command(command, window, cx);
        }
    }

    fn restore_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let others = self.hotkeys.iter().filter(|h| h.form != "Main").cloned();
        let mut hotkeys = keymap::default_hotkeys();
        hotkeys.extend(others);
        self.hotkeys = hotkeys;
        match self.command {
            Some(command) => self.choose_command(command, window, cx),
            None => cx.notify(),
        }
    }
}

impl Render for HotkeysPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let commands = matching(&self.hotkeys, &self.filter.read(cx).value());
        let list = uniform_list(
            "hotkey-commands",
            commands.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                let theme = cx.theme().clone();
                let commands = matching(&this.hotkeys, &this.filter.read(cx).value());
                range
                    .filter_map(|index| {
                        let command = *commands.get(index)?;
                        let current = this.command == Some(command);
                        let cell = |width: f32| {
                            div()
                                .w(px(width))
                                .flex_none()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                        };
                        Some(
                            div()
                                .id(index)
                                .h(px(22.0))
                                .w_full()
                                .px_2()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_3()
                                .cursor_pointer()
                                .when(current, |r| r.bg(theme.list_active))
                                .when(!current, |r| r.hover(|r| r.bg(theme.list_hover)))
                                .child(cell(190.0).child(command))
                                .child(cell(130.0).child(keys_of(&this.hotkeys, command)))
                                .child(
                                    div()
                                        .flex_1()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_color(theme.muted_foreground)
                                        .child(crate::toolbar::command_hint(command)),
                                )
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.choose_command(command, window, cx)
                                })),
                        )
                    })
                    .collect()
            }),
        )
        .h(px(240.0))
        .border_1()
        .border_color(theme.border);

        let mut keys = div().flex().flex_col();
        if let Some(command) = self.command {
            for (index, hotkey) in (self.hotkeys.iter().enumerate())
                .filter(|(_, h)| h.form == "Main" && h.command == command)
            {
                let current = self.key == Some(index);
                let mut text = hotkey.shortcuts.join(" ");
                if !hotkey.params.is_empty() {
                    text.push_str(&format!("   ({})", hotkey.params.join(";")));
                }
                if !hotkey.controls.is_empty() {
                    text.push_str("   in the file panels");
                }
                keys = keys.child(
                    div()
                        .id(("key", index))
                        .h(px(22.0))
                        .px_2()
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .when(current, |r| r.bg(theme.list_active))
                        .when(!current, |r| r.hover(|r| r.bg(theme.list_hover)))
                        .child(text)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.choose_key(Some(index), window, cx)
                        })),
                );
            }
        }
        let act =
            |id: &'static str, text: &'static str| button(&theme, id.into(), text.into(), false);
        let label = |text: &'static str| div().w(px(90.0)).flex_none().child(text);
        let editor = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(match self.command {
                        Some(command) => trf!("Keys of {command}", command),
                        None => tr("Choose a command above").to_owned(),
                    }),
            )
            .child(keys)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(label(tr("Key")))
                    .child(div().flex_1().child(Input::new(&self.shortcut))),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(label(tr("Parameters")))
                    .child(div().flex_1().child(Input::new(&self.params))),
            )
            .child(
                Checkbox::new("panel-only")
                    .label(tr("Only in the file panels"))
                    .checked(self.panel_only)
                    .on_click(cx.listener(|this, _: &bool, _, cx| {
                        this.panel_only = !this.panel_only;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(act("key-add", tr("Add key")).on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.store(None, window, cx)
                        }),
                    ))
                    .child(act("key-change", tr("Change key")).on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            if let Some(at) = this.key {
                                this.store(Some(at), window, cx)
                            }
                        },
                    )))
                    .child(act("key-delete", tr("Delete key")).on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.delete(window, cx)),
                    ))
                    .child(div().flex_1())
                    .child(
                        act("key-defaults", tr("Restore defaults")).on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| this.restore_defaults(window, cx),
                        )),
                    ),
            )
            .children(
                self.message
                    .clone()
                    .map(|m| div().text_color(theme.danger).child(m)),
            )
            .child(
                div()
                    .text_color(theme.muted_foreground)
                    .child(tr("Changed keys work after RR Commander is started again.")),
            );
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(Input::new(&self.filter))
            .child(list)
            .child(editor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_typed() {
        assert_eq!(
            parse_keys(" Ctrl+Shift+F5 "),
            Ok(vec!["Ctrl+Shift+F5".into()])
        );
        assert_eq!(
            parse_keys("Ctrl+K Ctrl+C"),
            Ok(vec!["Ctrl+K".into(), "Ctrl+C".into()])
        );
        assert!(parse_keys("").is_err());
        assert!(parse_keys("Ctrl+Nonsense").is_err());
    }

    #[test]
    fn filter_by_key_and_name() {
        let keys = keymap::default_hotkeys();
        assert!(matching(&keys, "cm_copy").contains(&"cm_Copy"));
        assert!(matching(&keys, "F5").contains(&"cm_Copy"));
        assert_eq!(matching(&keys, "").len(), crate::actions::COMMANDS.len());
    }
}
