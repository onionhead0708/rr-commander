// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! `cm_DoAnyCmCommand` (Shift+F12): every command by name; typing narrows
//! the list (ADR-000114; upstream `TfrmMainCommandsDlg`,
//! `doublecmd/src/fmaincommandsdlg.pas`).

use gpui::{
    ClickEvent, Context, KeyDownEvent, ScrollStrategy, UniformListScrollHandle, Window, div,
    prelude::*, px, uniform_list,
};
use gpui_component::ActiveTheme as _;

use crate::{
    actions::COMMANDS, context_menu::keys_of, dialog::Dialog, i18n::tr, toolbar::command_hint,
    workspace::Workspace,
};

/// The list as it is shown.
pub(crate) struct CommandList {
    typed: String,
    /// Name, description and keys of all commands.
    all: Vec<(&'static str, String, String)>,
    /// Those that fit what was typed.
    shown: Vec<usize>,
    selected: usize,
    scroll: UniformListScrollHandle,
}

impl CommandList {
    /// Every word typed is in the name, the description or the keys.
    fn narrow(&mut self) {
        let typed = self.typed.to_lowercase();
        let words: Vec<&str> = typed.split_whitespace().collect();
        self.shown = (0..self.all.len())
            .filter(|&at| {
                let (name, hint, keys) = &self.all[at];
                let text = format!("{name} {hint} {keys}").to_lowercase();
                words.iter().all(|word| text.contains(word))
            })
            .collect();
        self.selected = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn select(&mut self, row: usize) {
        self.selected = row.min(self.shown.len().saturating_sub(1));
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Nearest);
    }
}

impl Workspace {
    pub(crate) fn open_command_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut all: Vec<_> = COMMANDS
            .iter()
            .filter(|command| **command != "cm_DoAnyCmCommand")
            .map(|command| (*command, command_hint(command), keys_of(command, cx)))
            .collect();
        all.sort_by_key(|(name, ..)| name.to_lowercase());
        let mut list = CommandList {
            typed: String::new(),
            all,
            shown: Vec::new(),
            selected: 0,
            scroll: UniformListScrollHandle::new(),
        };
        list.narrow();
        self.dialog = Some(Dialog::Commands(list));
        window.focus(&self.dialog_focus, cx);
        // The main menu gives the focus back after it closed.
        let focus = self.dialog_focus.clone();
        window.on_next_frame(move |window, cx| window.focus(&focus, cx));
        cx.notify();
    }

    pub(crate) fn on_command_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Dialog::Commands(list)) = &mut self.dialog else {
            return;
        };
        let now = list.selected;
        match event.keystroke.key.as_str() {
            "escape" => {
                self.cancel_dialog(window, cx);
            }
            "enter" => self.run_listed_command(now, window, cx),
            "up" => list.select(now.saturating_sub(1)),
            "down" => list.select(now + 1),
            "pageup" => list.select(now.saturating_sub(10)),
            "pagedown" => list.select(now + 10),
            "home" => list.select(0),
            "end" => list.select(usize::MAX),
            "backspace" => {
                list.typed.pop();
                list.narrow();
            }
            _ => {
                let modifiers = event.keystroke.modifiers;
                if !modifiers.control
                    && !modifiers.alt
                    && !modifiers.platform
                    && let Some(text) = &event.keystroke.key_char
                {
                    list.typed.push_str(text);
                    list.narrow();
                }
            }
        }
        cx.notify();
    }

    fn run_listed_command(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Commands(list)) = &self.dialog else {
            return;
        };
        let Some(command) = list.shown.get(row).map(|at| list.all[*at].0) else {
            return;
        };
        self.dialog = None;
        self.run_tool_command(command, &[], window, cx);
        cx.notify();
    }

    pub(crate) fn render_commands(
        &self,
        list: &CommandList,
        body: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = cx.theme().clone();
        let rows: Vec<_> = list.shown.iter().map(|at| list.all[*at].clone()).collect();
        let (selected, count) = (list.selected, rows.len());
        let typed = match list.typed.is_empty() {
            true => div()
                .text_color(theme.muted_foreground)
                .child(tr("Type a part of the name, the description or the keys")),
            false => div().child(format!("{}▏", list.typed)),
        };
        body.w(px(760.0))
            .child(tr("Commands"))
            .child(
                typed
                    .px_2()
                    .py_1()
                    .border_1()
                    .border_color(theme.border)
                    .rounded_sm(),
            )
            .child(
                uniform_list(
                    "commands",
                    count,
                    cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                        let theme = cx.theme().clone();
                        range
                            .map(|row| {
                                let (name, hint, keys) = &rows[row];
                                let part = |width: f32| {
                                    div()
                                        .w(px(width))
                                        .flex_none()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                };
                                div()
                                    .id(("command", row))
                                    .h(px(22.0))
                                    .px_2()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .cursor_pointer()
                                    .when(row == selected, |line| line.bg(theme.list_active))
                                    .when(row != selected, |line| {
                                        line.hover(|line| line.bg(theme.list_hover))
                                    })
                                    .child(part(230.0).child(*name))
                                    .child(part(330.0).child(hint.clone()))
                                    .child(
                                        part(130.0)
                                            .text_color(theme.muted_foreground)
                                            .child(keys.clone()),
                                    )
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.run_listed_command(row, window, cx)
                                        },
                                    ))
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&list.scroll)
                .h(px(400.0)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_narrows_the_list() {
        let entry = |name, hint: &str, keys: &str| (name, hint.to_owned(), keys.to_owned());
        let mut list = CommandList {
            typed: String::new(),
            all: vec![
                entry("cm_Copy", "Copy", "F5"),
                entry("cm_CopyNamesToClip", "Copy Filename(s)", "Ctrl+Shift+X"),
                entry("cm_Delete", "Delete", "F8"),
            ],
            shown: Vec::new(),
            selected: 2,
            scroll: UniformListScrollHandle::new(),
        };
        let mut shown = |typed: &str| {
            list.typed = typed.into();
            list.narrow();
            (list.shown.clone(), list.selected)
        };
        assert_eq!(shown(""), (vec![0, 1, 2], 0));
        assert_eq!(shown("COPY clip"), (vec![1], 0));
        assert_eq!(shown("f8"), (vec![2], 0));
        assert_eq!(shown("nothing"), (vec![], 0));
        list.select(5);
        assert_eq!(list.selected, 0);
    }
}
