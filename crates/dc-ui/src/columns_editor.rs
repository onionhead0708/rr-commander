// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Column sets in the panels: the header's right-click menu, `cm_ColumnsView`
//! and the column set editor (upstream's options page "Custom columns",
//! `doublecmd/src/frames/foptionscustomcolumns.pas`, as its own window).
//! The editor works on a copy of all sets; Save writes them back.

use std::rc::Rc;

use dc_config::{Align, Column, ColumnSet};
use gpui::{
    App, AppContext as _, ClickEvent, Context, Entity, FocusHandle, KeyDownEvent, Render,
    SharedString, Subscription, UniformListScrollHandle, WeakEntity, Window, div, prelude::*, px,
    size, uniform_list,
};
use gpui_component::{
    ActiveTheme as _, IndexPath, Root, TitleBar,
    button::Button,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    select::{Select, SelectEvent, SelectState},
};

use crate::{
    buttons::{ButtonIcon, ButtonRow, icon_button},
    columns::{self, FS_GENERAL, FUNCTIONS, FileFunction, SIZE_PARAMS},
    config::Config,
    content,
    dialog::{MenuAt, button},
    i18n::{tr, trf},
    panel::FilePanel,
    workspace::{SideId, Workspace},
};

const ALIGNS: [&str; 3] = ["Left", "Right", "Center"];

type Choice = Entity<SelectState<Vec<SharedString>>>;

impl Workspace {
    /// Right click on a panel's column header (upstream
    /// `TDrawGridEx.MouseUp`, `pmColumnsMenu`): the sets for every location
    /// with the shown one checked, then "Configure custom columns".
    pub(crate) fn columns_menu(
        &mut self,
        panel: Entity<FilePanel>,
        at: MenuAt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let config = Config::get(cx);
        let shown = panel.read(cx).shown_column_set(cx);
        let mut names: Vec<String> = config
            .settings
            .column_sets
            .iter()
            .filter(|s| s.file_system.eq_ignore_ascii_case(FS_GENERAL) && !s.columns.is_empty())
            .map(|s| s.name.clone())
            .collect();
        if names.is_empty() {
            names.push(columns::default_set().name);
        }
        // What the plugin the panel is in proposes.
        names.extend(panel.read(cx).proposed_column_set().map(str::to_owned));
        let selected = names.iter().position(|n| *n == shown).unwrap_or(0);
        let mut rows: Vec<(String, String)> = names
            .iter()
            .map(|name| {
                let mark = if *name == shown { "✓ " } else { "    " };
                (format!("{mark}{name}"), String::new())
            })
            .collect();
        rows.push(("-".to_owned(), String::new()));
        rows.push((tr("Configure custom columns").to_owned(), String::new()));
        rows.push(("-".to_owned(), String::new()));
        rows.push((tr("Reset view of this folder").to_owned(), String::new()));
        let weak = panel.downgrade();
        self.open_menu_with(
            tr("Columns"),
            rows,
            selected,
            Some(at),
            false,
            Box::new(move |this, index, window, cx| {
                if let Some(name) = names.get(index) {
                    let name = name.clone();
                    weak.update(cx, |panel, cx| panel.choose_column_set(name, cx))
                        .ok();
                } else if index == names.len() + 3 {
                    weak.update(cx, |panel, cx| panel.reset_folder_view(false, cx))
                        .ok();
                } else {
                    let shown = weak
                        .upgrade()
                        .map(|p| p.read(cx).shown_column_set(cx))
                        .unwrap_or_default();
                    this.open_columns_editor(&shown, window, cx);
                }
            }),
            window,
            cx,
        );
    }

    /// `cm_ColumnsView columnset=<name>` and its left and right forms:
    /// `side` shows its files with columns, in that set or, without a name,
    /// the one it had.
    pub(crate) fn columns_view(&mut self, side: SideId, params: &[String], cx: &mut Context<Self>) {
        let name = crate::actions::param(params, "columnset").map(str::to_owned);
        self.side_panel(side).clone().update(cx, |panel, cx| {
            if let Some(name) = name {
                panel.set_column_set(name, cx);
            }
            panel.choose_view(dc_config::PanelView::Columns, cx);
        });
        cx.notify();
    }

    /// `cm_BriefView` for `side`.
    pub(crate) fn brief_view(&mut self, side: SideId, cx: &mut Context<Self>) {
        self.side_panel(side).clone().update(cx, |panel, cx| {
            panel.choose_view(dc_config::PanelView::Brief, cx)
        });
        cx.notify();
    }

    /// `cm_ThumbnailsView` for `side`: there and back.
    pub(crate) fn thumbnails_view(&mut self, side: SideId, cx: &mut Context<Self>) {
        self.side_panel(side)
            .clone()
            .update(cx, |panel, cx| panel.toggle_thumbnails(cx));
        cx.notify();
    }

    /// Panels showing a renamed set show it under its new name.
    pub(crate) fn rename_column_sets(
        &mut self,
        renames: &[(String, String)],
        cx: &mut Context<Self>,
    ) {
        if renames.is_empty() {
            return;
        }
        for panel in self.all_panels() {
            panel.update(cx, |panel, cx| {
                panel.rename_column_sets(renames, cx);
            });
        }
    }

    /// Opens the column set editor on the set `name` (or raises it).
    pub(crate) fn open_columns_editor(
        &mut self,
        name: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((handle, editor)) = &self.columns_editor
            && let Some(editor) = editor.upgrade()
        {
            let handle = *handle;
            let name = name.to_owned();
            handle
                .update(cx, |_, window, cx| {
                    editor.update(cx, |editor, cx| editor.show_set_named(&name, window, cx));
                    window.activate_window();
                })
                .ok();
            return;
        }
        let mut sets = Config::get(cx).settings.column_sets.clone();
        sets.retain(|s| !s.columns.is_empty());
        if sets.is_empty() {
            sets.push(columns::default_set());
        }
        // Columns a plugin proposes are saved once they were edited.
        let proposed = (self.all_panels().iter())
            .filter_map(|panel| panel.read(cx).unsaved_column_set(cx))
            .find(|set| set.name == name);
        sets.extend(proposed);
        let bounds = gpui::Bounds::centered(None, size(px(940.0), px(600.0)), cx);
        let name = name.to_owned();
        let workspace = cx.entity().downgrade();
        let mut editor = None;
        let opened = cx.open_window(
            crate::chrome::window_options(bounds, size(px(700.0), px(420.0))),
            |window, cx| {
                window.set_window_title(tr("Custom columns — RR Commander"));
                let view = cx.new(|cx| ColumnsEditor::new(sets, workspace, window, cx));
                view.update(cx, |editor, cx| editor.show_set_named(&name, window, cx));
                editor = Some(view.downgrade());
                cx.new(|cx| Root::new(view, window, cx))
            },
        );
        match (opened, editor) {
            (Ok(handle), Some(editor)) => self.columns_editor = Some((handle.into(), editor)),
            (Err(err), _) => tracing::error!("cannot open the Custom columns window: {err:#}"),
            _ => {}
        }
    }
}

/// The column set editor window.
pub struct ColumnsEditor {
    focus: FocusHandle,
    sets: Vec<ColumnSet>,
    /// Each set's name when the window opened (`None`: new), so panels
    /// follow a rename (upstream `evcrUpdateColumns`).
    original: Vec<Option<String>>,
    workspace: WeakEntity<Workspace>,
    /// The set shown.
    current: usize,
    /// The selected column of it.
    selected: Option<usize>,
    set_choice: Choice,
    set_name: Entity<InputState>,
    file_system: Entity<InputState>,
    title: Entity<InputState>,
    func: Entity<InputState>,
    width: Entity<InputState>,
    align: Choice,
    loading: bool,
    changed: bool,
    status: Option<String>,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl ColumnsEditor {
    fn new(
        sets: Vec<ColumnSet>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Their fields are in the "Add function" menu.
        drop(content::preload());
        let mut subscriptions = Vec::new();
        let mut input = |cx: &mut Context<Self>| {
            let state = cx.new(|cx| InputState::new(window, cx));
            subscriptions.push(cx.subscribe_in(
                &state,
                window,
                |this: &mut Self, state, event: &InputEvent, window, cx| {
                    if let InputEvent::Change = event {
                        this.store_fields(cx);
                        if *state == this.set_name {
                            this.refresh_names(window, cx);
                        }
                    }
                },
            ));
            state
        };
        let set_name = input(cx);
        let file_system = input(cx);
        let title = input(cx);
        let func = input(cx);
        let width = input(cx);
        let names: Vec<SharedString> = sets.iter().map(|s| s.name.clone().into()).collect();
        let set_choice = cx.new(|cx| SelectState::new(names, Some(IndexPath::new(0)), window, cx));
        subscriptions.push(cx.subscribe_in(
            &set_choice,
            window,
            |this: &mut Self, state, _: &SelectEvent<Vec<SharedString>>, window, cx| {
                if this.loading {
                    return;
                }
                if let Some(index) = state.read(cx).selected_index(cx).map(|i| i.row) {
                    this.show_set(index, window, cx);
                }
            },
        ));
        let align = cx.new(|cx| {
            SelectState::new(
                ALIGNS.iter().map(|s| tr(s).into()).collect(),
                Some(IndexPath::new(0)),
                window,
                cx,
            )
        });
        subscriptions.push(cx.subscribe(
            &align,
            |this: &mut Self, _, _: &SelectEvent<Vec<SharedString>>, cx| this.store_fields(cx),
        ));
        Self {
            focus: cx.focus_handle(),
            original: sets.iter().map(|s| Some(s.name.clone())).collect(),
            sets,
            workspace,
            current: 0,
            selected: None,
            set_choice,
            set_name,
            file_system,
            title,
            func,
            width,
            align,
            loading: false,
            changed: false,
            status: None,
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    fn set(&self) -> &ColumnSet {
        &self.sets[self.current]
    }

    fn set_mut(&mut self) -> &mut ColumnSet {
        &mut self.sets[self.current]
    }

    pub(crate) fn show_set_named(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = self.sets.iter().position(|s| s.name == name).unwrap_or(0);
        self.show_set(index, window, cx);
    }

    fn show_set(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.current = index.min(self.sets.len().saturating_sub(1));
        self.loading = true;
        let names: Vec<SharedString> = self.sets.iter().map(|s| s.name.clone().into()).collect();
        let current = self.current;
        self.set_choice.update(cx, |s, cx| {
            s.set_items(names, window, cx);
            s.set_selected_index(Some(IndexPath::new(current)), window, cx);
        });
        let (name, fs) = (self.set().name.clone(), self.set().file_system.clone());
        self.set_name
            .update(cx, |i, cx| i.set_value(name, window, cx));
        self.file_system
            .update(cx, |i, cx| i.set_value(fs, window, cx));
        self.loading = false;
        let first = (!self.set().columns.is_empty()).then_some(0);
        self.select(first, window, cx);
    }

    fn select(&mut self, column: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = column.filter(|&i| i < self.set().columns.len());
        let column = self
            .selected
            .map(|i| self.set().columns[i].clone())
            .unwrap_or_else(|| Column {
                title: String::new(),
                func: String::new(),
                width: 0,
                align: Align::Left,
            });
        self.loading = true;
        let width = if self.selected.is_some() {
            column.width.to_string()
        } else {
            String::new()
        };
        for (input, value) in [
            (&self.title, column.title),
            (&self.func, column.func),
            (&self.width, width),
        ] {
            input.update(cx, |i, cx| i.set_value(value, window, cx));
        }
        let align = match column.align {
            Align::Left => 0,
            Align::Right => 1,
            Align::Center => 2,
        };
        self.align.update(cx, |s, cx| {
            s.set_selected_index(Some(IndexPath::new(align)), window, cx)
        });
        self.loading = false;
        if let Some(index) = self.selected {
            self.scroll
                .scroll_to_item(index, gpui::ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// Writes the fields back into the set and the selected column.
    fn store_fields(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let value = |input: &Entity<InputState>| input.read(cx).value().to_string();
        let name = value(&self.set_name);
        let fs = value(&self.file_system);
        let fs = if fs.trim().is_empty() {
            FS_GENERAL.to_owned()
        } else {
            fs
        };
        let set = self.set().clone();
        if !name.trim().is_empty() && name != set.name {
            self.set_mut().name = name;
            self.changed = true;
        }
        if fs != set.file_system {
            self.set_mut().file_system = fs;
            self.changed = true;
        }
        if let Some(index) = self.selected {
            let title = value(&self.title);
            let func = value(&self.func);
            let old = set.columns[index].clone();
            let width = value(&self.width)
                .trim()
                .parse::<u32>()
                .map_or(old.width, |w| w.clamp(10, 2000));
            let align = match self.align.read(cx).selected_index(cx).map(|i| i.row) {
                Some(1) => Align::Right,
                Some(2) => Align::Center,
                _ => Align::Left,
            };
            let new = Column {
                title,
                func,
                width,
                align,
            };
            if new != old {
                self.set_mut().columns[index] = new;
                self.changed = true;
            }
        }
        cx.notify();
    }

    /// The sets' names, for the chooser, after a rename.
    fn refresh_names(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let names: Vec<SharedString> = self.sets.iter().map(|s| s.name.clone().into()).collect();
        let current = self.current;
        self.loading = true;
        self.set_choice.update(cx, |s, cx| {
            s.set_items(names, window, cx);
            s.set_selected_index(Some(IndexPath::new(current)), window, cx);
        });
        self.loading = false;
    }

    /// A name no set has yet: `base`, `base 2`, …
    fn unique_name(&self, base: &str) -> String {
        let taken = |n: &str| self.sets.iter().any(|s| s.name == n);
        if !taken(base) {
            return base.to_owned();
        }
        (2..)
            .map(|i| format!("{base} {i}"))
            .find(|n| !taken(n))
            .expect("some number is free")
    }

    /// Upstream "New": a set with the default columns.
    fn new_set(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut set = columns::default_set();
        set.name = self.unique_name(tr("New columns"));
        self.sets.push(set);
        self.original.push(None);
        self.changed = true;
        self.show_set(self.sets.len() - 1, window, cx);
        self.set_name.update(cx, |i, cx| i.focus(window, cx));
    }

    /// Upstream "Save as": a copy of the shown set under a new name.
    fn copy_set(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut set = self.set().clone();
        set.name = self.unique_name(&format!("{} copy", set.name));
        self.sets.insert(self.current + 1, set);
        self.original.insert(self.current + 1, None);
        self.changed = true;
        self.show_set(self.current + 1, window, cx);
        self.set_name.update(cx, |i, cx| i.focus(window, cx));
    }

    fn delete_set(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sets.len() <= 1 {
            self.status = Some(tr("The last set cannot be deleted").into());
            cx.notify();
            return;
        }
        self.sets.remove(self.current);
        self.original.remove(self.current);
        self.changed = true;
        let index = self.current.saturating_sub(1);
        self.show_set(index, window, cx);
    }

    fn add_column(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.selected.map_or(self.set().columns.len(), |i| i + 1);
        self.set_mut().columns.insert(
            at,
            Column {
                title: String::new(),
                func: String::new(),
                width: 100,
                align: Align::Left,
            },
        );
        self.changed = true;
        self.select(Some(at), window, cx);
        self.title.update(cx, |i, cx| i.focus(window, cx));
    }

    fn delete_column(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.selected else {
            return;
        };
        if self.set().columns.len() <= 1 {
            self.status = Some(tr("A set needs at least one column").into());
            cx.notify();
            return;
        }
        self.set_mut().columns.remove(index);
        self.changed = true;
        let next = index.min(self.set().columns.len() - 1);
        self.select(Some(next), window, cx);
    }

    fn move_column(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.selected else {
            return;
        };
        let other = if up {
            index.checked_sub(1)
        } else {
            Some(index + 1).filter(|&i| i < self.set().columns.len())
        };
        let Some(other) = other else {
            return;
        };
        self.set_mut().columns.swap(index, other);
        self.changed = true;
        self.select(Some(other), window, cx);
    }

    /// A function chosen from the menu (upstream `MenuFieldsClick`):
    /// appended to the function string, and the caption becomes the title
    /// when it is empty.
    fn add_function(
        &mut self,
        function: FileFunction,
        param: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let caption = FUNCTIONS
            .iter()
            .find(|(f, _, _)| *f == function)
            .map_or("", |e| tr(e.2));
        self.add_text(
            &columns::function_string(function, param),
            caption,
            window,
            cx,
        );
    }

    /// Appends the function `text`, which is about `caption`.
    fn add_text(&mut self, text: &str, caption: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_none() {
            self.add_column(window, cx);
        }
        let old = self.func.read(cx).value().to_string();
        let new = if old.is_empty() {
            text.to_owned()
        } else if old.ends_with(' ') {
            format!("{old}{text}")
        } else {
            format!("{old} {text}")
        };
        self.func.update(cx, |i, cx| i.set_value(new, window, cx));
        if self.title.read(cx).value().is_empty() {
            self.title
                .update(cx, |i, cx| i.set_value(caption.to_owned(), window, cx));
        }
        // `set_value` does not emit `Change`.
        self.store_fields(cx);
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.store_fields(cx);
        let mut names = std::collections::HashSet::new();
        if let Some(dup) = self.sets.iter().find(|s| !names.insert(s.name.clone())) {
            self.status = Some(trf!("Two sets are called \"{}\"", dup.name));
            cx.notify();
            return;
        }
        let sets = self.sets.clone();
        let result = cx.update_global::<Config, _>(|config, _| {
            config.set_column_sets(sets);
            config.save()
        });
        let renames: Vec<(String, String)> = self
            .original
            .iter()
            .zip(&self.sets)
            .filter_map(|(old, set)| Some((old.clone()?, set.name.clone())))
            .filter(|(old, new)| old != new)
            .collect();
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.rename_column_sets(&renames, cx)
            })
            .ok();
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
        let count = self.set().columns.len();
        let in_list = self.focus.is_focused(window);
        match (ks.key.as_str(), ks.modifiers.control, ks.modifiers.alt) {
            ("escape", _, _) => window.remove_window(),
            ("s", true, _) => self.save(window, cx),
            ("up", false, true) => self.move_column(true, window, cx),
            ("down", false, true) => self.move_column(false, window, cx),
            ("up", false, false) if in_list => {
                let index = self.selected.map_or(0, |i| i.saturating_sub(1));
                self.select(Some(index), window, cx);
            }
            ("down", false, false) if in_list => {
                let index = self
                    .selected
                    .map_or(0, |i| (i + 1).min(count.saturating_sub(1)));
                self.select(Some(index), window, cx);
            }
            ("delete", false, false) if in_list => self.delete_column(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Render for ColumnsEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let count = self.set().columns.len();
        let label = |text: &'static str| {
            div()
                .w(px(90.0))
                .flex_none()
                .text_color(theme.muted_foreground)
                .child(text)
        };
        let row = || div().flex().flex_row().items_center().gap_2();
        let field = |input: &Entity<InputState>| div().flex_1().child(Input::new(input));
        let tool =
            |id: &'static str, text: &'static str| button(&theme, id.into(), text.into(), false);

        let header = |text: &'static str, w: Option<f32>| {
            let d = div()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(theme.muted_foreground)
                .child(text);
            match w {
                Some(w) => d.w(px(w)).flex_none(),
                None => d.flex_1(),
            }
        };
        let list_head = row()
            .px_2()
            .h(px(24.0))
            .border_b_1()
            .border_color(theme.border)
            .child(header(tr("Title"), Some(150.0)))
            .child(header(tr("Function"), None))
            .child(header(tr("Width"), Some(50.0)))
            .child(header(tr("Align"), Some(50.0)));
        let list = uniform_list(
            "columns",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                let theme = cx.theme();
                range
                    .filter_map(|index| {
                        let column = this.set().columns.get(index)?.clone();
                        let current = this.selected == Some(index);
                        let text = |t: String, w: Option<f32>| {
                            let d = div()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(t);
                            match w {
                                Some(w) => d.w(px(w)).flex_none(),
                                None => d.flex_1(),
                            }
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
                                .gap_2()
                                .cursor_pointer()
                                .when(current, |r| {
                                    r.bg(theme.list_active)
                                        .border_1()
                                        .border_color(theme.list_active_border)
                                })
                                .when(!current, |r| r.hover(|r| r.bg(theme.list_hover)))
                                .child(text(column.title, Some(150.0)))
                                .child(text(column.func, None))
                                .child(text(column.width.to_string(), Some(50.0)))
                                .child(text(
                                    tr(ALIGNS[match column.align {
                                        Align::Left => 0,
                                        Align::Right => 1,
                                        Align::Center => 2,
                                    }])
                                    .to_owned(),
                                    Some(50.0),
                                ))
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.select(Some(index), window, cx);
                                    window.focus(&this.focus, cx);
                                })),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1();

        let weak: WeakEntity<Self> = cx.entity().downgrade();
        let functions = Button::new("functions")
            .label(tr("Add function ▾"))
            .compact()
            .outline()
            .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |mut menu, window, cx| {
                let plugins = content::plugins();
                for plugin in &plugins {
                    let plugin = plugin.clone();
                    let weak = weak.clone();
                    let label = trf!("Plugin {}", plugin.name);
                    menu = menu.submenu(label, window, cx, move |sub, window, cx| {
                        let weak = weak.clone();
                        let add = move |name: &content::FieldName,
                                        window: &mut Window,
                                        cx: &mut App| {
                            let (text, title) = (name.to_string(), name.field.clone());
                            weak.update(cx, |this, cx| this.add_text(&text, &title, window, cx))
                                .ok();
                        };
                        content::menu::fields(sub, &plugin, Rc::new(add), window, cx)
                    });
                }
                if !plugins.is_empty() {
                    menu = menu.separator();
                }
                for (function, name, caption) in FUNCTIONS {
                    let label = format!("{}  ({name})", tr(caption));
                    let params: Vec<(String, &str)> = match function {
                        FileFunction::Size => std::iter::once(("<Default>".to_owned(), ""))
                            .chain(SIZE_PARAMS.iter().map(|(p, c)| (tr(c).to_owned(), *p)))
                            .collect(),
                        FileFunction::Attr => {
                            vec![
                                ("<Default>".to_owned(), ""),
                                (tr("Octal").to_owned(), "OCTAL"),
                            ]
                        }
                        _ => Vec::new(),
                    };
                    if params.is_empty() {
                        let weak = weak.clone();
                        menu =
                            menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                                weak.update(cx, |this, cx| {
                                    this.add_function(function, "", window, cx)
                                })
                                .ok();
                            }));
                    } else {
                        let weak = weak.clone();
                        menu = menu.submenu(label, window, cx, move |mut sub, _, _| {
                            for (caption, param) in &params {
                                let weak = weak.clone();
                                let param = *param;
                                sub = sub.item(PopupMenuItem::new(caption.clone()).on_click(
                                    move |_, window, cx| {
                                        weak.update(cx, |this, cx| {
                                            this.add_function(function, param, window, cx)
                                        })
                                        .ok();
                                    },
                                ));
                            }
                            sub
                        });
                    }
                }
                crate::main_menu_bar::scroll_if_needed(menu, window)
            });

        let fields = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(row().child(label(tr("Title"))).child(field(&self.title)))
            .child(
                row()
                    .child(label(tr("Function")))
                    .child(field(&self.func))
                    .child(functions),
            )
            .child(
                row()
                    .child(label(tr("Width")))
                    .child(div().w(px(90.0)).child(Input::new(&self.width)))
                    .child(div().w(px(20.0)))
                    .child(div().text_color(theme.muted_foreground).child(tr("Align")))
                    .child(div().w(px(110.0)).child(Select::new(&self.align))),
            )
            .child(div().text_color(theme.muted_foreground).child(tr(
                "Text and functions in brackets, e.g. [DC().GETFILETIME{YYYY-MM-DD HH:NN}]. \
                     Drag the right border of a column header to resize it.",
            )));

        let tools = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap_2()
            .child(tool("add", tr("Add column")).on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.add_column(window, cx)),
            ))
            .child(tool("up", tr("Move up (Alt+↑)")).on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.move_column(true, window, cx)),
            ))
            .child(tool("down", tr("Move down (Alt+↓)")).on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.move_column(false, window, cx)),
            ))
            .child(tool("delete", tr("Delete column")).on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.delete_column(window, cx)),
            ));

        let sets =
            row()
                .child(label(tr("Columns view")))
                .child(div().w(px(220.0)).child(Select::new(&self.set_choice)))
                .child(tool("new-set", tr("New")).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.new_set(window, cx)),
                ))
                .child(tool("copy-set", tr("Save as copy")).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.copy_set(window, cx)),
                ))
                .child(tool("delete-set", tr("Delete")).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.delete_set(window, cx)),
                ));
        let names = row()
            .child(label(tr("Name")))
            .child(div().w(px(220.0)).child(Input::new(&self.set_name)))
            .child(div().w(px(10.0)))
            .child(
                div()
                    .text_color(theme.muted_foreground)
                    .child(tr("File system")),
            )
            .child(div().w(px(160.0)).child(Input::new(&self.file_system)));

        let status = self.status.clone().unwrap_or_else(|| {
            if self.changed {
                tr("Changed: Save (Ctrl+S) keeps the changes, Esc drops them").into()
            } else {
                String::new()
            }
        });

        div()
            .id("columns-editor")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.0))
            .when(crate::chrome::own_title_bar(window), |this| {
                this.child(
                    TitleBar::new().child(div().flex_1().text_center().child(tr("Custom columns"))),
                )
            })
            .child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(sets)
                    .child(names),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .px_3()
                    .flex()
                    .flex_col()
                    .border_1()
                    .mx_3()
                    .border_color(theme.border)
                    .bg(theme.colors.list)
                    .child(list_head)
                    .child(list),
            )
            .child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(fields)
                    .child(tools),
            )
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
