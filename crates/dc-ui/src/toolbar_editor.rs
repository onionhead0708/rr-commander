// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The toolbar editor (`cm_ConfigToolbars`): upstream's options page
//! `doublecmd/src/frames/foptionstoolbarbase.pas` as its own window. The
//! items are a tree (menus hold items); a working copy is saved with Save.

use dc_config::{
    Button, SeparatorStyle, ToolItem, Toolbar,
    toolbar::{self as tree, ItemPath},
};
use gpui::{
    AppContext as _, ClickEvent, Context, Entity, FocusHandle, KeyDownEvent, Render, SharedString,
    Subscription, UniformListScrollHandle, Window, div, prelude::*, px, size, uniform_list,
};
use gpui_component::{
    ActiveTheme as _, IndexPath, Root, TitleBar,
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
    select::{Select, SelectEvent, SelectState},
};

use crate::{
    buttons::{ButtonIcon, ButtonRow, icon_button},
    config::Config,
    dialog::button,
    i18n::{tr, trf},
    toolbar,
    workspace::Workspace,
};

const STYLES: [&str; 3] = ["Gap", "Line", "New row"];
const ICON_SIZES: [u32; 6] = [16, 20, 24, 32, 40, 48];
const BUTTON_SIZES: [u32; 8] = [16, 20, 24, 28, 32, 40, 48, 56];

type Choice = Entity<SelectState<Vec<SharedString>>>;

impl Workspace {
    /// `cm_ConfigToolbars`: opens the editor (or raises it), with `select`
    /// chosen.
    pub(crate) fn open_toolbar_editor(
        &mut self,
        select: Option<ItemPath>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((handle, editor)) = &self.toolbar_editor
            && let Some(editor) = editor.upgrade()
        {
            let handle = *handle;
            handle
                .update(cx, |_, window, cx| {
                    if select.is_some() {
                        editor.update(cx, |editor, cx| editor.select(select, window, cx));
                    }
                    window.activate_window();
                })
                .ok();
            return;
        }
        let bar = Config::get(cx).settings.toolbar.clone();
        let bounds = gpui::Bounds::centered(None, size(px(900.0), px(620.0)), cx);
        let mut editor = None;
        let opened = cx.open_window(
            crate::chrome::window_options(bounds, size(px(640.0), px(420.0))),
            |window, cx| {
                window.set_window_title(tr("Toolbar — RR Commander"));
                let view = cx.new(|cx| ToolbarEditor::new(bar, window, cx));
                let first = select.or_else(|| Some(vec![0]));
                view.update(cx, |editor, cx| editor.select(first, window, cx));
                editor = Some(view.downgrade());
                cx.new(|cx| Root::new(view, window, cx))
            },
        );
        match (opened, editor) {
            (Ok(handle), Some(editor)) => self.toolbar_editor = Some((handle.into(), editor)),
            (Err(err), _) => tracing::error!("cannot open the Toolbar window: {err:#}"),
            _ => {}
        }
    }

    /// Right click on a toolbar button: Edit, Delete (upstream `pmToolBar`).
    pub(crate) fn toolbar_context_menu(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = crate::dialog::MenuAt::below(window.mouse_position());
        let rows = vec![
            (tr("&Edit").to_owned(), String::new()),
            (tr("&Delete").to_owned(), String::new()),
        ];
        self.open_menu_with(
            tr("Toolbar"),
            rows,
            0,
            Some(at),
            true,
            Box::new(move |this, row, window, cx| match row {
                0 => this.open_toolbar_editor(Some(vec![index]), window, cx),
                _ => {
                    let result = cx.update_global::<Config, _>(|config, _| {
                        tree::remove(&mut config.settings.toolbar.items, &[index]);
                        config.save()
                    });
                    if let Err(err) = result {
                        this.show_message(trf!("Toolbar not saved: {err}", err), cx);
                    }
                }
            }),
            window,
            cx,
        );
    }
}

/// Shell-style text of command parameters, one per word.
fn join_params(params: &[String]) -> String {
    params
        .iter()
        .map(|p| {
            if p.is_empty() || p.contains([' ', '"', '\'', '\\']) {
                format!("\"{}\"", p.replace('\\', "\\\\").replace('"', "\\\""))
            } else {
                p.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The toolbar editor window.
pub struct ToolbarEditor {
    focus: FocusHandle,
    bar: Toolbar,
    selected: Option<ItemPath>,
    text: Entity<InputState>,
    icon: Entity<InputState>,
    hint: Entity<InputState>,
    command: Entity<InputState>,
    params: Entity<InputState>,
    start_path: Entity<InputState>,
    style: Choice,
    icon_size: Choice,
    button_size: Choice,
    loading: bool,
    changed: bool,
    status: Option<String>,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl ToolbarEditor {
    fn new(bar: Toolbar, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = Vec::new();
        let mut input = |cx: &mut Context<Self>| {
            let state = cx.new(|cx| InputState::new(window, cx));
            subscriptions.push(cx.subscribe_in(
                &state,
                window,
                |this: &mut Self, state, event: &InputEvent, window, cx| {
                    if let InputEvent::Change = event {
                        if *state == this.command {
                            this.follow_command_icon(window, cx);
                        }
                        this.store_fields(cx);
                    }
                },
            ));
            state
        };
        let text = input(cx);
        let icon = input(cx);
        let hint = input(cx);
        let command = input(cx);
        let params = input(cx);
        let start_path = input(cx);
        let mut choice = |items: Vec<SharedString>, selected: usize, cx: &mut Context<Self>| {
            let state =
                cx.new(|cx| SelectState::new(items, Some(IndexPath::new(selected)), window, cx));
            subscriptions.push(cx.subscribe(
                &state,
                |this: &mut Self, _, _: &SelectEvent<Vec<SharedString>>, cx| this.store_fields(cx),
            ));
            state
        };
        let names = |sizes: &[u32]| sizes.iter().map(|s| format!("{s} px").into()).collect();
        let position = |sizes: &[u32], value: u32| {
            sizes
                .iter()
                .position(|&s| s >= value)
                .unwrap_or(sizes.len() - 1)
        };
        let style = choice(STYLES.iter().map(|s| tr(s).into()).collect(), 0, cx);
        let icon_size = choice(names(&ICON_SIZES), position(&ICON_SIZES, bar.icon_size), cx);
        let button_size = choice(
            names(&BUTTON_SIZES),
            position(&BUTTON_SIZES, bar.button_size),
            cx,
        );
        Self {
            focus: cx.focus_handle(),
            bar,
            selected: None,
            text,
            icon,
            hint,
            command,
            params,
            start_path,
            style,
            icon_size,
            button_size,
            loading: false,
            changed: false,
            status: None,
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    fn rows(&self) -> Vec<(ItemPath, String, String)> {
        tree::flatten(&self.bar.items)
            .into_iter()
            .map(|(path, item)| {
                let (label, detail) = match item {
                    ToolItem::Separator { style } => (
                        match style {
                            SeparatorStyle::Separator => "── gap ──",
                            SeparatorStyle::Divider => "── line ──",
                            SeparatorStyle::LineBreak => "── new row ──",
                        }
                        .to_owned(),
                        String::new(),
                    ),
                    ToolItem::Command {
                        command, params, ..
                    } => {
                        let mut detail = command.clone();
                        if !params.is_empty() {
                            detail = format!("{detail} {}", join_params(params));
                        }
                        if !toolbar::implemented(command) {
                            detail.push_str("  (not available yet)");
                        }
                        (toolbar::label(item), detail)
                    }
                    ToolItem::Program {
                        command, params, ..
                    } => (toolbar::label(item), format!("{command} {params}")),
                    ToolItem::Menu { .. } => {
                        (format!("▾ {}", toolbar::label(item)), "menu".to_owned())
                    }
                };
                (path, label, detail)
            })
            .collect()
    }

    pub(crate) fn select(
        &mut self,
        path: Option<ItemPath>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected = path.filter(|p| tree::get(&self.bar.items, p).is_some());
        let item = self
            .selected
            .as_ref()
            .and_then(|p| tree::get(&self.bar.items, p))
            .cloned();
        let button = item.as_ref().and_then(ToolItem::button).cloned();
        let button = button.unwrap_or_default();
        let (command, params, start, style) = match &item {
            Some(ToolItem::Command {
                command, params, ..
            }) => (command.clone(), join_params(params), String::new(), 0),
            Some(ToolItem::Program {
                command,
                params,
                start_path,
                ..
            }) => (command.clone(), params.clone(), start_path.clone(), 0),
            Some(ToolItem::Separator { style }) => (
                String::new(),
                String::new(),
                String::new(),
                match style {
                    SeparatorStyle::Separator => 0,
                    SeparatorStyle::Divider => 1,
                    SeparatorStyle::LineBreak => 2,
                },
            ),
            _ => Default::default(),
        };
        self.loading = true;
        for (input, value) in [
            (&self.text, button.text),
            (&self.icon, button.icon),
            (&self.hint, button.hint),
            (&self.command, command),
            (&self.params, params),
            (&self.start_path, start),
        ] {
            input.update(cx, |i, cx| i.set_value(value, window, cx));
        }
        self.style.update(cx, |s, cx| {
            s.set_selected_index(Some(IndexPath::new(style)), window, cx)
        });
        self.loading = false;
        if let Some(index) = self
            .selected
            .as_ref()
            .and_then(|p| self.rows().iter().position(|(q, _, _)| q == p))
        {
            self.scroll
                .scroll_to_item(index, gpui::ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// Writes the fields back into the selected item and the sizes into the
    /// bar.
    fn store_fields(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let size = |choice: &Choice, sizes: &[u32], cx: &Context<Self>| {
            choice
                .read(cx)
                .selected_index(cx)
                .and_then(|i| sizes.get(i.row).copied())
        };
        if let Some(n) = size(&self.icon_size, &ICON_SIZES, cx)
            && n != self.bar.icon_size
        {
            self.bar.icon_size = n;
            self.changed = true;
        }
        if let Some(n) = size(&self.button_size, &BUTTON_SIZES, cx)
            && n != self.bar.button_size
        {
            self.bar.button_size = n;
            self.changed = true;
        }
        let value = |input: &Entity<InputState>| input.read(cx).value().to_string();
        let button = Button {
            text: value(&self.text),
            icon: value(&self.icon),
            hint: value(&self.hint),
            id: String::new(),
        };
        let command = value(&self.command);
        let params = value(&self.params);
        let start_path = value(&self.start_path);
        let style = match self.style.read(cx).selected_index(cx).map(|i| i.row) {
            Some(1) => SeparatorStyle::Divider,
            Some(2) => SeparatorStyle::LineBreak,
            _ => SeparatorStyle::Separator,
        };
        let Some(item) = self
            .selected
            .as_ref()
            .and_then(|p| tree::get_mut(&mut self.bar.items, p))
        else {
            cx.notify();
            return;
        };
        let id = item.button().map(|b| b.id.clone()).unwrap_or_default();
        let keep_id = || Button {
            id: id.clone(),
            ..button.clone()
        };
        let new = match &*item {
            ToolItem::Separator { .. } => ToolItem::Separator { style },
            ToolItem::Command { .. } => ToolItem::Command {
                button: keep_id(),
                command,
                params: dc_core::params::split_args(&params).unwrap_or_else(|| vec![params]),
            },
            ToolItem::Program { .. } => ToolItem::Program {
                button: keep_id(),
                command,
                params,
                start_path,
            },
            ToolItem::Menu { items, .. } => ToolItem::Menu {
                button: keep_id(),
                items: items.clone(),
            },
        };
        if *item != new {
            *item = new;
            self.changed = true;
        }
        cx.notify();
    }

    /// A command button whose icon is the automatic one (its command,
    /// lowercased, or none) gets the new command's icon.
    fn follow_command_icon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some(ToolItem::Command {
            button, command, ..
        }) = self
            .selected
            .as_ref()
            .and_then(|p| tree::get(&self.bar.items, p))
        else {
            return;
        };
        let icon = self.icon.read(cx).value().to_string();
        if icon.is_empty() || icon == button.icon && button.icon == command.to_lowercase() {
            let new = self.command.read(cx).value().to_lowercase();
            self.loading = true;
            self.icon.update(cx, |i, cx| i.set_value(new, window, cx));
            self.loading = false;
        }
    }

    /// After the selected item, or at the end; inside a selected menu.
    fn insert_point(&self) -> ItemPath {
        match &self.selected {
            Some(path) => {
                let mut after = path.clone();
                *after.last_mut().expect("non-empty") += 1;
                after
            }
            None => vec![self.bar.items.len()],
        }
    }

    fn insert(&mut self, item: ToolItem, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.insert_point();
        if tree::insert(&mut self.bar.items, &at, item) {
            self.changed = true;
            self.select(Some(at), window, cx);
            self.text.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// Adds an item into the selected menu (upstream: a menu button's own
    /// sub-toolbar).
    fn insert_into_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        let Some(ToolItem::Menu { items, .. }) = tree::get(&self.bar.items, &path) else {
            return;
        };
        let mut at = path.clone();
        at.push(items.len());
        if tree::insert(&mut self.bar.items, &at, ToolItem::command("cm_")) {
            self.changed = true;
            self.select(Some(at), window, cx);
            self.command.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    fn clone_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self
            .selected
            .as_ref()
            .and_then(|p| tree::get(&self.bar.items, p))
            .cloned()
        else {
            return;
        };
        let mut item = item;
        if let Some(button) = item.button_mut() {
            button.id.clear();
        }
        self.insert(item, window, cx);
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        if tree::remove(&mut self.bar.items, &path).is_none() {
            return;
        }
        self.changed = true;
        let next = if tree::get(&self.bar.items, &path).is_some() {
            Some(path)
        } else if path.last().is_some_and(|&i| i > 0) {
            let mut prev = path.clone();
            *prev.last_mut().expect("non-empty") -= 1;
            Some(prev)
        } else {
            Some(path[..path.len() - 1].to_vec()).filter(|p| !p.is_empty())
        };
        self.select(next, window, cx);
    }

    fn move_selected(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        if let Some(new) = tree::move_item(&mut self.bar.items, &path, up) {
            self.changed = true;
            self.select(Some(new), window, cx);
        }
    }

    fn toggle(&mut self, which: fn(&mut Toolbar) -> &mut bool, cx: &mut Context<Self>) {
        let flag = which(&mut self.bar);
        *flag = !*flag;
        self.changed = true;
        cx.notify();
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.bar.items = dc_config::toolbar::default_items();
        self.changed = true;
        self.select(Some(vec![0]), window, cx);
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.store_fields(cx);
        let bar = self.bar.clone();
        let result = cx.update_global::<Config, _>(|config, _| {
            config.settings.toolbar = bar;
            config.save()
        });
        match result {
            Ok(()) => {
                cx.refresh_windows();
                window.remove_window();
            }
            Err(err) => {
                self.status = Some(trf!("Not saved: {err}", err));
                cx.notify();
            }
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let rows = self.rows();
        let current = self
            .selected
            .as_ref()
            .and_then(|p| rows.iter().position(|(q, _, _)| q == p));
        let go = |index: usize| rows.get(index).map(|(p, _, _)| p.clone());
        let in_list = self.focus.is_focused(window);
        match (ks.key.as_str(), ks.modifiers.control, ks.modifiers.alt) {
            ("escape", _, _) => window.remove_window(),
            ("s", true, _) => self.save(window, cx),
            ("up", false, true) => self.move_selected(true, window, cx),
            ("down", false, true) => self.move_selected(false, window, cx),
            ("up", false, false) if in_list => {
                let index = current.map_or(0, |i| i.saturating_sub(1));
                self.select(go(index), window, cx);
            }
            ("down", false, false) if in_list => {
                let index = current.map_or(0, |i| (i + 1).min(rows.len().saturating_sub(1)));
                self.select(go(index), window, cx);
            }
            ("delete", false, false) if in_list => self.delete(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Render for ToolbarEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let rows = self.rows();
        let item = self
            .selected
            .as_ref()
            .and_then(|p| tree::get(&self.bar.items, p))
            .cloned();
        let label = |text: &'static str| {
            div()
                .w(px(100.0))
                .flex_none()
                .text_color(theme.muted_foreground)
                .child(text)
        };
        let row = || div().flex().flex_row().items_center().gap_2();
        let field = |input: &Entity<InputState>| div().flex_1().child(Input::new(input));
        let list = uniform_list(
            "toolbar-items",
            rows.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                let theme = cx.theme();
                let rows = this.rows();
                range
                    .filter_map(|index| {
                        let (path, label, detail) = rows.get(index)?.clone();
                        let current = this.selected.as_ref() == Some(&path);
                        let depth = path.len() - 1;
                        Some(
                            div()
                                .id(index)
                                .h(px(22.0))
                                .w_full()
                                .pl(px(8.0 + 18.0 * depth as f32))
                                .pr_2()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_3()
                                .cursor_pointer()
                                .when(current, |r| {
                                    r.bg(theme.list_active)
                                        .border_1()
                                        .border_color(theme.list_active_border)
                                })
                                .when(!current, |r| r.hover(|r| r.bg(theme.list_hover)))
                                .child(
                                    div()
                                        .w(px(180.0))
                                        .flex_none()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(label),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_color(theme.muted_foreground)
                                        .child(detail),
                                )
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.select(Some(path.clone()), window, cx);
                                    window.focus(&this.focus, cx);
                                })),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1();

        let mut fields = div().flex().flex_col().gap_2();
        match &item {
            Some(ToolItem::Separator { .. }) => {
                fields = fields.child(
                    row()
                        .child(label(tr("Style")))
                        .child(div().w(px(200.0)).child(Select::new(&self.style))),
                );
            }
            Some(item) => {
                fields = fields
                    .child(row().child(label(tr("Text"))).child(field(&self.text)))
                    .child(row().child(label(tr("Icon"))).child(field(&self.icon)))
                    .child(row().child(label(tr("Tooltip"))).child(field(&self.hint)));
                match item {
                    ToolItem::Command { .. } => {
                        fields = fields
                            .child(
                                row()
                                    .child(label(tr("Command")))
                                    .child(field(&self.command)),
                            )
                            .child(
                                row()
                                    .child(label(tr("Parameters")))
                                    .child(field(&self.params)),
                            );
                    }
                    ToolItem::Program { .. } => {
                        fields = fields
                            .child(
                                row()
                                    .child(label(tr("Program")))
                                    .child(field(&self.command)),
                            )
                            .child(
                                row()
                                    .child(label(tr("Parameters")))
                                    .child(field(&self.params)),
                            )
                            .child(
                                row()
                                    .child(label(tr("Start path")))
                                    .child(field(&self.start_path)),
                            );
                    }
                    _ => {}
                }
            }
            None => {}
        }
        let hint = match &item {
            Some(ToolItem::Command { .. }) => tr(
                "An internal command (cm_…) and its parameters, e.g. trashcan=1. Empty tooltip: the command's description.",
            ),
            Some(ToolItem::Program { .. }) => tr(
                "Program, parameters and start path take %p, %f, %D, %Dt, %L, %[prompt;default]… An icon is a theme name, a cm_ name or a file.",
            ),
            Some(ToolItem::Menu { .. }) => {
                tr("A button that opens a menu; its items are indented below it.")
            }
            Some(ToolItem::Separator { .. }) => tr("Space, a line, or the start of a new row."),
            None => tr("Empty toolbar: add a button."),
        };
        fields = fields.child(div().text_color(theme.muted_foreground).child(hint));

        let tool =
            |id: &'static str, text: &'static str| button(&theme, id.into(), text.into(), false);
        let is_menu = matches!(item, Some(ToolItem::Menu { .. }));
        let tools =
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap_2()
                .child(tool("add-command", tr("Add command")).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.insert(ToolItem::command("cm_"), window, cx);
                        this.command.update(cx, |input, cx| input.focus(window, cx));
                    },
                )))
                .child(tool("add-program", tr("Add program")).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.insert(
                            ToolItem::Program {
                                button: Button::default(),
                                command: String::new(),
                                params: String::new(),
                                start_path: String::new(),
                            },
                            window,
                            cx,
                        )
                    },
                )))
                .child(tool("add-menu", tr("Add menu")).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.insert(
                            ToolItem::Menu {
                                button: Button {
                                    text: tr("Menu").into(),
                                    ..Button::default()
                                },
                                items: Vec::new(),
                            },
                            window,
                            cx,
                        )
                    },
                )))
                .child(
                    tool("add-separator", tr("Add separator")).on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            this.insert(
                                ToolItem::Separator {
                                    style: SeparatorStyle::Separator,
                                },
                                window,
                                cx,
                            )
                        },
                    )),
                )
                .when(is_menu, |t| {
                    t.child(
                        tool("add-inside", tr("Add into menu")).on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| this.insert_into_menu(window, cx),
                        )),
                    )
                })
                .child(tool("clone", tr("Clone")).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.clone_selected(window, cx)),
                ))
                .child(tool("up", tr("Move up (Alt+↑)")).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| this.move_selected(true, window, cx),
                )))
                .child(tool("down", tr("Move down (Alt+↓)")).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| this.move_selected(false, window, cx),
                )))
                .child(tool("delete", tr("Delete")).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.delete(window, cx)),
                ));

        let check = |id: &'static str,
                     text: &'static str,
                     checked: bool,
                     which: fn(&mut Toolbar) -> &mut bool| {
            Checkbox::new(id)
                .label(text)
                .checked(checked)
                .on_click(cx.listener(move |this, _: &bool, _, cx| this.toggle(which, cx)))
        };
        let options = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                row()
                    .flex_wrap()
                    .gap_4()
                    .child(check(
                        "enabled",
                        tr("Show toolbar"),
                        self.bar.enabled,
                        |b| &mut b.enabled,
                    ))
                    .child(check("flat", tr("Flat buttons"), self.bar.flat, |b| {
                        &mut b.flat
                    }))
                    .child(check(
                        "captions",
                        tr("Show captions"),
                        self.bar.show_captions,
                        |b| &mut b.show_captions,
                    ))
                    .child(check(
                        "report",
                        tr("Report errors of programs"),
                        self.bar.report_errors,
                        |b| &mut b.report_errors,
                    )),
            )
            .child(
                row()
                    .child(label(tr("Button size")))
                    .child(div().w(px(110.0)).child(Select::new(&self.button_size)))
                    .child(div().w(px(20.0)))
                    .child(label(tr("Icon size")))
                    .child(div().w(px(110.0)).child(Select::new(&self.icon_size))),
            );

        let status = self.status.clone().unwrap_or_else(|| {
            if self.changed {
                tr("Changed: Save (Ctrl+S) keeps the changes, Esc drops them").into()
            } else {
                String::new()
            }
        });

        div()
            .id("toolbar-editor")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.0))
            .when(crate::chrome::own_title_bar(window), |this| {
                this.child(TitleBar::new().child(div().flex_1().text_center().child(tr("Toolbar"))))
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p_3()
                    .gap_3()
                    .flex()
                    .flex_row()
                    .child(
                        div()
                            .w_1_2()
                            .flex()
                            .flex_col()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.colors.list)
                            .child(list),
                    )
                    .child(
                        div()
                            .w_1_2()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(fields)
                            .child(tools),
                    ),
            )
            .child(div().px_3().child(options))
            .child(
                row()
                    .p_3()
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(if self.status.is_some() {
                                theme.danger
                            } else {
                                theme.muted_foreground
                            })
                            .child(status),
                    )
                    .child(
                        ButtonRow::new()
                            .other(
                                icon_button(
                                    &theme,
                                    "defaults",
                                    ButtonIcon::Again,
                                    tr("Default buttons"),
                                    false,
                                )
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, window, cx| this.reset(window, cx),
                                )),
                            )
                            .accept(
                                icon_button(&theme, "save", ButtonIcon::Save, tr("Save"), true)
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.save(window, cx)
                                    })),
                            )
                            .cancel(
                                icon_button(
                                    &theme,
                                    "cancel",
                                    ButtonIcon::Cross,
                                    tr("Cancel"),
                                    false,
                                )
                                .on_click(cx.listener(
                                    |_, _: &ClickEvent, window, _| window.remove_window(),
                                )),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parameters_round_trip_through_the_line() {
        let params = vec![
            "trashcan=1".to_owned(),
            "path=/a b".to_owned(),
            String::new(),
        ];
        let line = super::join_params(&params);
        assert_eq!(line, "trashcan=1 \"path=/a b\" \"\"");
        // Empty words are dropped by the splitter, as upstream's.
        assert_eq!(
            dc_core::params::split_args(&line).unwrap(),
            vec!["trashcan=1", "path=/a b"]
        );
    }
}
