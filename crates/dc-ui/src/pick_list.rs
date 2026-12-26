// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A long list to choose from; typing narrows it.

use std::rc::Rc;

use gpui::{
    ClickEvent, Context, KeyDownEvent, ScrollStrategy, UniformListScrollHandle, Window, div,
    prelude::*, px, uniform_list,
};
use gpui_component::ActiveTheme as _;

use crate::{dialog::Dialog, i18n::tr, workspace::Workspace};

/// What to do with the chosen row, or with what was typed.
pub(crate) type OnPick =
    Rc<dyn Fn(&mut Workspace, Picked, &mut Window, &mut Context<Workspace>) + 'static>;

/// What was chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Picked {
    Row(usize),
    /// The last row, which is always there, with what was typed.
    Other(String),
}

/// The list as it is shown.
pub(crate) struct PickList {
    title: String,
    /// Name and details.
    rows: Vec<(String, String)>,
    /// The last row.
    other: String,
    typed: String,
    /// Those that fit what was typed.
    shown: Vec<usize>,
    selected: usize,
    scroll: UniformListScrollHandle,
    on_pick: OnPick,
}

/// The rows with every word of `typed` in them.
fn fitting(rows: &[(String, String)], typed: &str) -> Vec<usize> {
    let typed = typed.to_lowercase();
    let words: Vec<&str> = typed.split_whitespace().collect();
    let fits = |(name, detail): &(String, String)| {
        let text = format!("{name} {detail}").to_lowercase();
        words.iter().all(|word| text.contains(word))
    };
    let rows = rows.iter().enumerate();
    rows.filter(|(_, row)| fits(row))
        .map(|(at, _)| at)
        .collect()
}

impl PickList {
    fn narrow(&mut self) {
        self.shown = fitting(&self.rows, &self.typed);
        self.select(0);
    }

    fn select(&mut self, row: usize) {
        // One more than `shown` for the last row.
        self.selected = row.min(self.shown.len());
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Nearest);
    }
}

impl Workspace {
    pub(crate) fn open_pick_list(
        &mut self,
        title: String,
        rows: Vec<(String, String)>,
        other: &str,
        on_pick: impl Fn(&mut Self, Picked, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut list = PickList {
            title,
            rows,
            other: other.to_owned(),
            typed: String::new(),
            shown: Vec::new(),
            selected: 0,
            scroll: UniformListScrollHandle::new(),
            on_pick: Rc::new(on_pick),
        };
        list.narrow();
        self.dialog = Some(Dialog::Pick(list));
        window.focus(&self.dialog_focus, cx);
        cx.notify();
    }

    pub(crate) fn on_pick_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Dialog::Pick(list)) = &mut self.dialog else {
            return;
        };
        let now = list.selected;
        match event.keystroke.key.as_str() {
            "escape" => {
                self.cancel_dialog(window, cx);
            }
            "enter" => self.pick(now, window, cx),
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

    fn pick(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Pick(list)) = &self.dialog else {
            return;
        };
        let picked = match list.shown.get(row) {
            Some(row) => Picked::Row(*row),
            None => Picked::Other(list.typed.trim().to_owned()),
        };
        let on_pick = list.on_pick.clone();
        self.dialog = None;
        self.focus_active(window, cx);
        on_pick(self, picked, window, cx);
        cx.notify();
    }

    pub(crate) fn render_pick_list(
        &self,
        list: &PickList,
        body: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = cx.theme().clone();
        let rows: Vec<_> = list
            .shown
            .iter()
            .map(|row| list.rows[*row].clone())
            .chain([(list.other.clone(), String::new())])
            .collect();
        let (selected, count) = (list.selected, rows.len());
        let typed = match list.typed.is_empty() {
            true => div()
                .text_color(theme.muted_foreground)
                .child(tr("Type a part of the name")),
            false => div().child(format!("{}▏", list.typed)),
        };
        body.child(list.title.clone())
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
                    "pick",
                    count,
                    cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                        let theme = cx.theme().clone();
                        range
                            .map(|row| {
                                let (name, detail) = &rows[row];
                                let part = |text: &str| {
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .child(text.to_owned())
                                };
                                div()
                                    .id(("pick", row))
                                    .h(px(22.0))
                                    .w_full()
                                    .px_2()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_3()
                                    .whitespace_nowrap()
                                    .cursor_pointer()
                                    .when(row == selected, |line| line.bg(theme.list_active))
                                    .when(row != selected, |line| {
                                        line.hover(|line| line.bg(theme.list_hover))
                                    })
                                    .child(part(name).flex_1())
                                    .when(!detail.is_empty(), |line| {
                                        line.child(
                                            part(detail)
                                                .max_w(gpui::relative(0.7))
                                                .text_color(theme.muted_foreground),
                                        )
                                    })
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.pick(row, window, cx)
                                        },
                                    ))
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&list.scroll)
                .h(px(22.0 * count.clamp(4, 14) as f32)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_narrows_the_list() {
        let row = |name: &str, detail: &str| (name.to_owned(), detail.to_owned());
        let rows = [
            row("main", ""),
            row("fix/Login", "a repair"),
            row("login-page", "only on the server origin"),
        ];
        assert_eq!(fitting(&rows, ""), [0, 1, 2]);
        assert_eq!(fitting(&rows, "login"), [1, 2]);
        assert_eq!(fitting(&rows, "ORIGIN log"), [2]);
        assert_eq!(fitting(&rows, "new"), [0; 0]);
    }
}
