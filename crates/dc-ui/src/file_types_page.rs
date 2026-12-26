// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Options ▸ File associations (ADR-000121; upstream
//! `TfrmOptionsFileAssoc`, `doublecmd/src/frames/foptionsfileassoc.pas`):
//! the user's own actions by file type. Not here: icons, drag and drop.

use dc_config::{
    FileAction, FileType,
    file_types::{FOLDER, parse_type_extensions},
};
use gpui::{
    AppContext as _, ClickEvent, Context, Entity, PathPromptOptions, Render, SharedString, Window,
    div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _,
    input::{Input, InputState},
};

use crate::{
    dialog::button,
    i18n::{tr, trf},
};

/// The fields: label, placeholder. The first two are the type's, the others
/// the action's.
const FIELDS: [(&str, &str); 6] = [
    ("Name", "Log files"),
    ("Extensions", "log; txt; tar.gz"),
    ("Action name", "open, view, edit, or a menu entry's text"),
    ("Command", "gedit, or a full path"),
    ("Parameters", "%p for the file"),
    ("Start path", "the file's folder"),
];
const COMMAND: usize = 3;

/// The page.
pub struct FileTypesPage {
    types: Vec<FileType>,
    /// The type and the action whose fields are shown.
    selected: Option<usize>,
    action: Option<usize>,
    fields: Vec<Entity<InputState>>,
    /// A type made by [`Self::show_for`]: not kept while it has no action.
    made: Option<String>,
    message: Option<String>,
}

impl FileTypesPage {
    pub fn new(types: Vec<FileType>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let fields = FIELDS
            .iter()
            .map(|(_, hint)| cx.new(|cx| InputState::new(window, cx).placeholder(*hint)))
            .collect();
        let first = (!types.is_empty()).then_some(0);
        let mut page = Self {
            types,
            selected: None,
            action: None,
            fields,
            made: None,
            message: None,
        };
        page.show(first, Some(0), window, cx);
        page
    }

    /// The types with what the fields hold now; an error names what is
    /// missing.
    pub fn value(&mut self, cx: &mut Context<Self>) -> Result<Vec<FileType>, String> {
        self.store(cx);
        for file_type in &self.types {
            for action in &file_type.actions {
                if action.name.is_empty() {
                    return Err(trf!(
                        "File associations: an action of {} has no name",
                        file_type.name
                    ));
                }
                if action.command.is_empty() {
                    return Err(trf!(
                        "File associations: \"{}\" of {} has no command",
                        action.name,
                        file_type.name
                    ));
                }
            }
        }
        let unused = |t: &FileType| t.actions.is_empty() && self.made.as_ref() == Some(&t.name);
        Ok(self.types.iter().filter(|t| !unused(t)).cloned().collect())
    }

    /// Shows the type for the file `name`, or begins one for its extension
    /// (`word`).
    pub fn show_for(
        &mut self,
        name: &str,
        word: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.store(cx);
        let is_dir = word == FOLDER;
        if let Some(at) = self.types.iter().position(|t| t.fits(name, is_dir)) {
            return self.show(Some(at), Some(0), window, cx);
        }
        if word.is_empty() {
            return;
        }
        let name = match is_dir {
            true => tr("Folders").to_owned(),
            false => trf!("{} files", word),
        };
        self.made = Some(name.clone());
        self.types.push(FileType {
            name,
            extensions: vec![word.to_owned()],
            actions: Vec::new(),
        });
        self.show(Some(self.types.len() - 1), None, window, cx);
    }

    fn current(&mut self) -> Option<&mut FileType> {
        self.selected.and_then(|i| self.types.get_mut(i))
    }

    /// Copies the fields into the type and the action shown.
    fn store(&mut self, cx: &mut Context<Self>) {
        let texts: Vec<String> = self
            .fields
            .iter()
            .map(|input| input.read(cx).value().trim().to_owned())
            .collect();
        let at = self.action;
        let Some(file_type) = self.current() else {
            return;
        };
        file_type.extensions = parse_type_extensions(&texts[1]);
        file_type.name = match texts[0].is_empty() {
            true => file_type.extensions.join(", "),
            false => texts[0].clone(),
        };
        if let Some(action) = at.and_then(|i| file_type.actions.get_mut(i)) {
            action.name = texts[2].clone();
            action.command = texts[COMMAND].clone();
            action.params = texts[4].clone();
            action.start_path = texts[5].clone();
        }
    }

    fn show(
        &mut self,
        selected: Option<usize>,
        action: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected = selected.filter(|&i| i < self.types.len());
        let file_type = self.current().cloned().unwrap_or_default();
        self.action = action.filter(|&i| i < file_type.actions.len());
        let action = self
            .action
            .map(|i| file_type.actions[i].clone())
            .unwrap_or_default();
        let texts = [
            file_type.name,
            file_type.extensions.join("; "),
            action.name,
            action.command,
            action.params,
            action.start_path,
        ];
        for (input, text) in self.fields.iter().zip(texts) {
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        self.message = None;
        cx.notify();
    }

    fn add_type(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.store(cx);
        self.types.push(FileType {
            name: tr("New").to_owned(),
            ..FileType::default()
        });
        self.show(Some(self.types.len() - 1), None, window, cx);
        self.fields[0].update(cx, |input, cx| {
            input.select_all(window, cx);
            input.focus(window, cx);
        });
    }

    fn delete_type(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.selected else { return };
        self.types.remove(at);
        let next = self.types.len().checked_sub(1).map(|last| at.min(last));
        self.show(next, Some(0), window, cx);
    }

    /// The first type that has an action wins, so the order counts.
    fn move_type(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.store(cx);
        if let Some(at) = self.selected
            && let Some(to) = neighbour(at, up, self.types.len())
        {
            self.types.swap(at, to);
            self.show(Some(to), self.action, window, cx);
        }
    }

    /// `name` is empty for a menu entry.
    fn add_action(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.store(cx);
        let selected = self.selected;
        let Some(file_type) = self.current() else {
            return;
        };
        let there = (file_type.actions.iter())
            .position(|a| !name.is_empty() && a.name.eq_ignore_ascii_case(name));
        let at = there.unwrap_or_else(|| {
            file_type.actions.push(FileAction {
                name: name.to_owned(),
                params: "%p".to_owned(),
                ..FileAction::default()
            });
            file_type.actions.len() - 1
        });
        self.show(selected, Some(at), window, cx);
        let first = if name.is_empty() { 2 } else { COMMAND };
        self.fields[first].update(cx, |input, cx| input.focus(window, cx));
    }

    fn delete_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.store(cx);
        let (selected, action) = (self.selected, self.action);
        if let Some(at) = action
            && let Some(file_type) = self.current()
        {
            file_type.actions.remove(at);
            let next = file_type
                .actions
                .len()
                .checked_sub(1)
                .map(|last| at.min(last));
            self.show(selected, next, window, cx);
        }
    }

    fn move_action(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.store(cx);
        let (selected, action) = (self.selected, self.action);
        if let Some(at) = action
            && let Some(file_type) = self.current()
            && let Some(to) = neighbour(at, up, file_type.actions.len())
        {
            file_type.actions.swap(at, to);
            self.show(selected, Some(to), window, cx);
        }
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("Choose").into()),
        });
        let for_action = (self.selected, self.action);
        cx.spawn_in(window, async move |this, cx| {
            let chosen = chosen.await;
            this.update_in(cx, |this, window, cx| match chosen {
                Ok(Ok(Some(paths))) => {
                    // Another action may have been chosen meanwhile.
                    if let Some(path) = paths.first()
                        && for_action == (this.selected, this.action)
                    {
                        let text = path.display().to_string();
                        this.fields[COMMAND]
                            .update(cx, |input, cx| input.set_value(text, window, cx));
                    }
                }
                Ok(Err(err)) => {
                    tracing::warn!("file chooser: {err}");
                    this.message =
                        Some(tr("No file chooser here: type the program's path.").into());
                    cx.notify();
                }
                _ => {}
            })
            .ok();
        })
        .detach();
    }
}

/// The place above or below `at` in a list of `len`.
fn neighbour(at: usize, up: bool, len: usize) -> Option<usize> {
    match up {
        true => at.checked_sub(1),
        false => Some(at + 1).filter(|at| *at < len),
    }
}

impl Render for FileTypesPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let small =
            |id: &'static str, label: &'static str| button(&theme, id.into(), label.into(), false);
        let line = |id: (&'static str, usize), text: SharedString, current: bool| {
            div()
                .id(id)
                .h(px(22.0))
                .flex_none()
                .px_2()
                .flex()
                .items_center()
                .overflow_hidden()
                .whitespace_nowrap()
                .when(current, |line| line.bg(theme.list_active))
                .child(text)
        };
        let frame = |id: &'static str, height: f32| {
            div()
                .id(id)
                .h(px(height))
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .border_1()
                .border_color(theme.border)
                .rounded_md()
        };
        let row = |i: usize| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(div().w(px(100.0)).flex_none().child(tr(FIELDS[i].0)))
                .child(div().flex_1().child(Input::new(&self.fields[i])))
        };
        let buttons = || div().flex().flex_row().flex_wrap().gap_1();
        let types = self.types.iter().enumerate().map(|(i, file_type)| {
            line(
                ("file-type", i),
                file_type.name.clone().into(),
                self.selected == Some(i),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.store(cx);
                this.show(Some(i), Some(0), window, cx)
            }))
        });
        let left =
            div()
                .w(px(180.0))
                .flex_none()
                .flex()
                .flex_col()
                .gap_2()
                .child(frame("file-types", 340.0).children(types))
                .child(
                    buttons()
                        .child(small("type-add", tr("Add")).on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| this.add_type(window, cx),
                        )))
                        .child(small("type-delete", tr("Delete")).on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| this.delete_type(window, cx),
                        )))
                        .child(small("type-up", tr("Up")).on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| this.move_type(true, window, cx),
                        )))
                        .child(small("type-down", tr("Down")).on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| this.move_type(false, window, cx),
                        ))),
                );
        let actions = self
            .selected
            .and_then(|i| self.types.get(i))
            .map(|file_type| file_type.actions.as_slice())
            .unwrap_or_default();
        let actions = actions.iter().enumerate().map(|(i, action)| {
            let key = match action.name.to_lowercase().as_str() {
                "open" => " (Enter)",
                "view" => " (F3)",
                "edit" => " (F4)",
                _ => "",
            };
            let text = format!("{}{key}: {} {}", action.name, action.command, action.params);
            line(("file-action", i), text.into(), self.action == Some(i)).on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| {
                    this.store(cx);
                    this.show(this.selected, Some(i), window, cx)
                },
            ))
        });
        let add = |id: &'static str, label: &'static str, name: &'static str| {
            small(id, label).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.add_action(name, window, cx)
            }))
        };
        let add = [
            add("action-open", tr("Open"), "open"),
            add("action-view", tr("View"), "view"),
            add("action-edit", tr("Edit"), "edit"),
            add("action-menu", tr("Menu entry"), ""),
        ];
        let hint = |text: &'static str| div().text_color(theme.muted_foreground).child(text);
        let right = div().flex_1().min_w_0().flex().flex_col().gap_1();
        let right = match self.selected {
            None => right.child(hint(tr("No file type chosen: Add makes one."))),
            Some(_) => right
                .children((0..2).map(row))
                .child(
                    buttons()
                        .pt_2()
                        .items_center()
                        .child(tr("Add an action:"))
                        .children(add),
                )
                .child(frame("file-actions", 92.0).children(actions))
                .child(
                    buttons()
                        .child(small("action-delete", tr("Delete")).on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| this.delete_action(window, cx),
                        )))
                        .child(small("action-up", tr("Up")).on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| this.move_action(true, window, cx),
                        )))
                        .child(small("action-down", tr("Down")).on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| this.move_action(false, window, cx),
                        ))),
                )
                .when(self.action.is_some(), |right| {
                    right
                        .child(row(2))
                        .child(
                            row(COMMAND).child(small("action-browse", tr("Browse…")).on_click(
                                cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.browse(window, cx)
                                }),
                            )),
                        )
                        .children((4..6).map(row))
                }),
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(hint(tr(
                "What Enter (open), F3 (view) and F4 (edit) do with your files, and entries \
                 of your own for the right-click menu. Without an action everything stays as \
                 it is.",
            )))
            .child(div().flex().flex_row().gap_3().child(left).child(right))
            .child(hint(tr(
                "Extensions can also be: folder (directories), file (menu entries for every \
                 file), default (open, view and edit of all other files). In the parameters \
                 %p is the file with its folder, %f its name, %D the folder; %t1 runs the \
                 command in a terminal that stays open. Commands can be cm_ commands, \
                 {!VIEWER} or {!EDITOR} too.",
            )))
            .when_some(self.message.clone(), |page, message| {
                page.child(div().text_color(theme.muted_foreground).child(message))
            })
    }
}
