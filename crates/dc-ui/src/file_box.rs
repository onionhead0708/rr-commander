// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The list of files in a question: scrolls both ways when they are many or
//! their names long.

use std::path::Path;

use gpui::{
    AnyElement, IntoElement as _, ListHorizontalSizingBehavior, ParentElement as _, Styled as _,
    UniformListScrollHandle, div, point, px, uniform_list,
};
use gpui_component::{
    Theme,
    scroll::{Scrollbar, ScrollbarMode},
};

const ROW: f32 = 22.0;
/// More rows than this scroll.
const ROWS: usize = 12;
/// Kept free for the horizontal scrollbar.
const BAR: f32 = 16.0;
const KIND: f32 = 90.0;

pub(crate) struct FileBox {
    /// What is said about a file, and its name.
    rows: std::rc::Rc<Vec<(&'static str, String)>>,
    longest: Option<usize>,
    scroll: UniformListScrollHandle,
}

/// Whether the box takes `key`.
pub(crate) fn is_key(key: &str) -> bool {
    matches!(
        key,
        "up" | "down" | "left" | "right" | "pageup" | "pagedown" | "home" | "end"
    )
}

impl FileBox {
    pub(crate) fn new<'a>(files: impl Iterator<Item = (&'static str, &'a Path)>) -> Self {
        let rows: Vec<_> = files
            .map(|(kind, path)| {
                // Each in one line.
                let name = path.display().to_string().replace(char::is_control, "�");
                (kind, name)
            })
            .collect();
        let longest = (0..rows.len()).max_by_key(|&i| rows[i].1.chars().count());
        Self {
            rows: rows.into(),
            longest,
            scroll: UniformListScrollHandle::new(),
        }
    }

    pub(crate) fn on_key(&self, key: &str) {
        let handle = self.scroll.0.borrow().base_handle.clone();
        let (offset, most) = (handle.offset(), handle.max_offset());
        let page = handle.bounds().size.height - px(ROW);
        let (x, y) = match key {
            "up" => (offset.x, offset.y + px(ROW)),
            "down" => (offset.x, offset.y - px(ROW)),
            "pageup" => (offset.x, offset.y + page),
            "pagedown" => (offset.x, offset.y - page),
            "home" => (offset.x, px(0.0)),
            "end" => (offset.x, -most.y),
            "left" => (offset.x + px(40.0), offset.y),
            "right" => (offset.x - px(40.0), offset.y),
            _ => return,
        };
        handle.set_offset(point(
            x.max(-most.x).min(px(0.0)),
            y.max(-most.y).min(px(0.0)),
        ));
    }

    pub(crate) fn render(&self, theme: &Theme) -> AnyElement {
        let rows = self.rows.clone();
        let muted = theme.muted_foreground;
        // Without kinds there is no column for them.
        let kinds = rows.iter().any(|(kind, _)| !kind.is_empty());
        let shown = rows.len().min(ROWS) as f32;
        // An empty row at the end, or the scrollbar would hide the last file.
        let count = rows.len() + usize::from(rows.len() > ROWS);
        div()
            .relative()
            .h(px(shown * ROW + BAR))
            .border_1()
            .border_color(theme.border)
            .rounded_sm()
            .bg(theme.background)
            .overflow_hidden()
            .child(
                uniform_list("files", count, move |range, _, _| {
                    range
                        .map(|index| {
                            let (kind, name) = rows.get(index).cloned().unwrap_or_default();
                            div()
                                .h(px(ROW))
                                .pl_2()
                                .pr(px(20.0))
                                .flex()
                                .items_center()
                                .whitespace_nowrap()
                                .children(kinds.then(|| {
                                    div().w(px(KIND)).flex_none().text_color(muted).child(kind)
                                }))
                                .child(div().flex_none().child(name))
                        })
                        .collect()
                })
                .track_scroll(&self.scroll)
                .with_width_from_item(self.longest)
                .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                .size_full(),
            )
            .child(Scrollbar::new(&self.scroll).mode(ScrollbarMode::Always))
            .into_any_element()
    }
}
