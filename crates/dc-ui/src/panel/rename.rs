// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Renaming in the row (ADR-000120; upstream `edtRename` of
//! `doublecmd/src/fileviews/ufileviewwithmainctrl.pas`): a text field in
//! the place of the name.

use std::{ffi::OsString, ops::Range, time::Duration};

use dc_config::PanelView;
use gpui::{
    AnyElement, Context, Entity, Focusable as _, MouseButton, MouseDownEvent, Pixels, Point,
    Subscription, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Sizable as _,
    input::{Input, InputEvent, InputState},
};

use super::{FilePanel, PanelEvent, Shown};
use crate::{config::Config, model::RowRef};

/// How long a click on the file under the cursor waits for a second one
/// (upstream `tmRenameFile.Interval`).
const CLICK_WAIT: Duration = Duration::from_secs(1);

/// The name being edited.
pub(super) struct Renaming {
    /// The entry's name in the list: a relative path in a flat view.
    name: OsString,
    /// The file name the field began with.
    old: String,
    input: Entity<InputState>,
    /// Left out of the field and put back after (`extension=false`).
    ext: Option<String>,
    is_dir: bool,
    /// What F2 selected last, and in which text.
    selected: Option<(Part, Range<usize>, String)>,
    /// Losing the focus ends it. Not in the first moment: a menu that
    /// closes gives the focus back to the panel.
    settled: bool,
    _events: [Subscription; 2],
}

/// What F2 selects in turn (upstream `TRenameFileActionType`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Name,
    Ext,
    Full,
    Word,
}

/// Where the extension's dot is; none in `.profile`.
fn dot(text: &str) -> Option<usize> {
    text.rfind('.').filter(|at| *at > 0)
}

/// What to select when the field opens (`ShowRenameFileEditInitSelect`).
fn first_part(text: &str, name_only: bool, is_dir: bool) -> (Part, Range<usize>) {
    match dot(text) {
        Some(dot) if name_only && !is_dir => (Part::Name, 0..dot),
        _ if name_only => (Part::Name, 0..text.len()),
        _ => (Part::Full, 0..text.len()),
    }
}

/// What F2 selects next: the name and the extension first, then word after
/// word. `last` is what it selected before, if that is still selected;
/// else the word at `selection` comes first.
fn next_part(
    text: &str,
    selection: Range<usize>,
    last: Option<Part>,
    name_only: bool,
) -> (Part, Range<usize>) {
    if let Some(dot) = dot(text) {
        let ext = (Part::Ext, dot + 1..text.len());
        match (last, name_only) {
            (Some(Part::Full), false) => return (Part::Name, 0..dot),
            (Some(Part::Name), true) => return (Part::Full, 0..text.len()),
            (Some(Part::Name), false) | (Some(Part::Full), true) => return ext,
            _ => {}
        }
    }
    let words = words(text);
    let found = match last {
        Some(_) => words.iter().find(|word| word.start >= selection.end),
        None => words.iter().find(|word| word.end >= selection.start),
    };
    let word = found.or(words.first()).cloned();
    (Part::Word, word.unwrap_or(0..text.len()))
}

/// The parts between upstream's separators.
fn words(text: &str) -> Vec<Range<usize>> {
    let mut words = Vec::new();
    let mut start = 0;
    for part in text.split([' ', '-', '_', '.']) {
        if !part.is_empty() {
            words.push(start..start + part.len());
        }
        // The separators are one byte long.
        start += part.len() + 1;
    }
    words
}

impl FilePanel {
    /// `cm_RenameOnly`: a field for the name under the cursor. When there
    /// is one, selects the next part of the name.
    pub(crate) fn rename_cursor(
        &mut self,
        with_ext: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.renaming.is_some() {
            self.select_next_part(cx);
        } else if !self.loading {
            self.open_rename(with_ext, window, cx);
        }
    }

    fn open_rename(&mut self, with_ext: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.rename_click = None;
        let Some(row) = self.model.cursor_row() else {
            return;
        };
        let name = row.entry.name.clone();
        let is_dir = row.entry.is_dir_like();
        // Only the file's own name in a flat view.
        let old = match std::path::Path::new(&name).file_name() {
            Some(file) => file.to_string_lossy().into_owned(),
            None => return,
        };
        let (text, ext) = match dot(&old) {
            Some(dot) if !with_ext && !is_dir => {
                (old[..dot].to_owned(), Some(old[dot + 1..].to_owned()))
            }
            _ => (old.clone(), None),
        };
        let name_only = Config::get(cx).settings.files_view.rename_selects_name;
        let (part, range) = first_part(&text, name_only, is_dir);
        let input = cx.new(|cx| InputState::new(window, cx));
        input.update(cx, |input, cx| {
            input.set_value(text.clone(), window, cx);
            input.set_selected_range(range.clone(), cx);
            input.focus(window, cx);
        });
        let events = [
            cx.subscribe_in(&input, window, Self::on_rename_event),
            // The panel is a cached view: it draws the field only when it is
            // told to.
            cx.observe(&input, |_, _, cx| cx.notify()),
        ];
        self.renaming = Some(Renaming {
            name,
            old,
            input: input.clone(),
            ext,
            is_dir,
            selected: Some((part, range, text)),
            settled: false,
            _events: events,
        });
        self.quick = self.quick.take().filter(|quick| quick.filter);
        self.scroll_to_cursor();
        cx.on_next_frame(window, move |this, window, cx| {
            if let Some(renaming) = this.renaming.as_mut().filter(|r| r.input == input) {
                renaming.settled = true;
                input.update(cx, |input, cx| input.focus(window, cx));
            }
        });
        cx.notify();
    }

    fn select_next_part(&mut self, cx: &mut Context<Self>) {
        let Some(renaming) = self.renaming.as_mut().filter(|r| !r.is_dir) else {
            return;
        };
        let name_only = Config::get(cx).settings.files_view.rename_selects_name;
        renaming.input.update(cx, |input, cx| {
            let text = input.value().to_string();
            let selection = input.selected_range();
            let last = match &renaming.selected {
                Some((part, range, then)) if *range == selection && *then == text => Some(*part),
                _ => None,
            };
            let (part, range) = next_part(&text, selection, last, name_only);
            input.set_selected_range(range.clone(), cx);
            renaming.selected = Some((part, range, text));
        });
    }

    fn on_rename_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::PressEnter { .. } => {
                self.finish_rename(true, cx);
                window.focus(&self.focus, cx);
            }
            InputEvent::Blur => {
                // Another window in front: the field still has the focus
                // in this one.
                let away = !input.focus_handle(cx).is_focused(window);
                if away && self.renaming.as_ref().is_some_and(|r| r.settled) {
                    self.renaming = None;
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    /// Ends the editing and asks the workspace to rename.
    fn finish_rename(&mut self, follow: bool, cx: &mut Context<Self>) {
        let Some(renaming) = self.renaming.take() else {
            return;
        };
        cx.notify();
        let mut to = renaming.input.read(cx).value().to_string();
        if to.is_empty() {
            return;
        }
        if let Some(ext) = &renaming.ext {
            to = format!("{to}.{ext}");
        }
        if to != renaming.old {
            cx.emit(PanelEvent::Rename {
                name: renaming.name,
                to,
                follow,
            });
        }
    }

    /// Escape, the wheel, another folder.
    pub(super) fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.rename_click = None;
        if self.renaming.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// Up and Down: renames, and on to the next file
    /// (`edtRenameOnKeySwitch`).
    pub(super) fn rename_neighbour(
        &mut self,
        down: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(renaming) = &self.renaming else {
            return;
        };
        let with_ext = renaming.ext.is_none();
        let cursor = self.model.cursor();
        let next = match down {
            true => cursor.checked_add(1),
            false => cursor.checked_sub(1),
        };
        let Some(next) = next.filter(|row| self.model.entry_row(*row).is_some()) else {
            return;
        };
        self.finish_rename(false, cx);
        self.model.set_cursor(next);
        self.anchor = next;
        self.open_rename(with_ext, window, cx);
    }

    /// A mouse button went down beside the field: what is typed counts, if
    /// the user wants that (`gRenameConfirmMouse`). Else losing the focus
    /// ends it.
    pub(super) fn mouse_ends_rename(&mut self, cx: &mut Context<Self>) {
        self.rename_click = None;
        if Config::get(cx).settings.files_view.rename_mouse_confirms {
            self.finish_rename(false, cx);
        }
    }

    /// A click on the file that was under the cursor before: the field
    /// opens if no second click or drag follows (`gInplaceRename`).
    pub(super) fn click_may_rename(
        &mut self,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !Config::get(cx).settings.files_view.rename_on_click {
            return;
        }
        self.rename_click = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(CLICK_WAIT).await;
            this.update_in(cx, |this, window, cx| {
                let away = window.mouse_position() - at;
                let near = f32::from(away.x).hypot(f32::from(away.y)) < 8.0;
                if near && this.press.is_none() && this.focus.is_focused(window) {
                    this.rename_cursor(true, window, cx);
                }
            })
            .ok();
        }));
    }

    /// Before drawing: the file may have gone from the list.
    pub(super) fn check_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(renaming) = &self.renaming else {
            return;
        };
        let there = (0..self.model.len()).any(|row| self.is_renamed(row, renaming));
        if !there {
            cx.defer_in(window, |this, window, cx| this.cancel_rename(window, cx));
        }
    }

    fn is_renamed(&self, row: usize, renaming: &Renaming) -> bool {
        matches!(self.model.row(row), Some(RowRef::Entry(row)) if row.entry.name == renaming.name)
    }

    /// The field, if row `index` is being renamed. It fills what it is
    /// put into.
    pub(super) fn rename_field(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let renaming = self.renaming.as_ref()?;
        if !self.is_renamed(index, renaming) {
            return None;
        }
        let theme = cx.theme();
        let height = match self.view {
            PanelView::Thumbnails => 18.0,
            _ => self.row_height() - 2.0,
        };
        let field = div()
            .id("rename")
            .w_full()
            .h(px(height))
            .flex()
            .items_center()
            .overflow_hidden()
            .bg(theme.background)
            .text_color(theme.foreground)
            .border_1()
            .border_color(theme.list_active_border)
            .cursor_text()
            .child(
                Input::new(&renaming.input)
                    .xsmall()
                    .appearance(false)
                    .h(px(height - 2.0))
                    .px_0p5()
                    .text_size(self.font.size),
            );
        // The row must not take the click.
        let field = [MouseButton::Left, MouseButton::Right, MouseButton::Middle]
            .into_iter()
            .fold(field, |field, button| {
                field.on_mouse_down(
                    button,
                    cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
                )
            });
        Some(field.into_any_element())
    }
}

/// The columns the field covers, and their width: the name, and the
/// extension beside it (`UpdateRenameFileEditPosition`).
pub(super) fn field_columns(shown: &[Shown]) -> (Range<usize>, f32) {
    let first = shown
        .iter()
        .position(|shown| shown.column.shows_name())
        .unwrap_or(0);
    let mut end = (first + 1).min(shown.len());
    if shown.get(end).is_some_and(|shown| shown.column.shows_ext()) {
        end += 1;
    }
    let width = shown[first..end].iter().map(|shown| shown.width).sum();
    (first..end, width)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The texts F2 selects one after the other.
    fn cycle(text: &str, name_only: bool, times: usize) -> Vec<&str> {
        let (mut part, mut range) = first_part(text, name_only, false);
        let mut out = vec![&text[range.clone()]];
        for _ in 0..times {
            (part, range) = next_part(text, range, Some(part), name_only);
            out.push(&text[range.clone()]);
        }
        out
    }

    #[test]
    fn f2_selects_part_after_part() {
        let text = "my-long name.tar.gz";
        assert_eq!(
            cycle(text, false, 5),
            [text, "my-long name.tar", "gz", "my", "long", "name"]
        );
        assert_eq!(cycle(text, true, 3), ["my-long name.tar", text, "gz", "my"]);
        // No extension: word after word at once.
        assert_eq!(cycle("a b", false, 3), ["a b", "a", "b", "a"]);
        assert_eq!(cycle(".profile", true, 1), [".profile", "profile"]);
        assert_eq!(cycle("---", false, 1), ["---", "---"]);
    }

    #[test]
    fn f2_after_moving_selects_the_word_there() {
        let text = "één-twee.txt";
        let at = text.find("wee").unwrap();
        assert_eq!(
            next_part(text, at..at, None, false),
            (
                Part::Word,
                text.find("twee").unwrap()..text.find('.').unwrap()
            )
        );
        assert_eq!(first_part("my.dir", true, true).1, 0..6);
    }
}
