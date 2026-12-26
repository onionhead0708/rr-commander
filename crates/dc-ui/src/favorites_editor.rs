// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The Favorite Tabs editor (`cm_ConfigFavoriteTabs`): upstream's options
//! page `doublecmd/src/frames/foptionsfavoritetabs.pas` as its own window.
//! Works on a copy, saved with Save.

use dc_config::{
    FavoriteItem, FavoriteTabs, FavoriteWhere, TabsTarget,
    tree::{self, ItemPath},
};
use gpui::{
    AppContext as _, BorrowAppContext as _, ClickEvent, Context, Entity, FocusHandle, KeyDownEvent,
    Render, SharedString, Subscription, UniformListScrollHandle, WeakEntity, Window, div,
    prelude::*, px, size, uniform_list,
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
    workspace::Workspace,
};

/// Upstream's captions for `TTabsConfigLocation`.
const TARGETS: [&str; 6] = ["Left", "Right", "Active", "Inactive", "Both", "None"];
const PLACES: [&str; 3] = ["At the beginning", "At the end", "Alphabetical order"];

type Choice = Entity<SelectState<Vec<SharedString>>>;

impl Workspace {
    /// `cm_ConfigFavoriteTabs`: opens the editor (or raises it).
    pub(crate) fn open_favorites_editor(
        &mut self,
        select: Option<ItemPath>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((handle, editor)) = &self.favorites_editor
            && let Some(editor) = editor.upgrade()
        {
            let handle = *handle;
            handle
                .update(cx, |_, window, cx| {
                    editor.update(cx, |editor, cx| {
                        // Entries saved meanwhile show up in the editor.
                        editor.reload(select, window, cx)
                    });
                    window.activate_window();
                })
                .ok();
            return;
        }
        let workspace = cx.entity().downgrade();
        let main_window = window.window_handle();
        let fav = Config::get(cx).settings.favorite_tabs.clone();
        let select = select
            .or_else(|| fav.last())
            .or_else(|| (!fav.items.is_empty()).then(|| vec![0]));
        let bounds = gpui::Bounds::centered(None, size(px(860.0), px(600.0)), cx);
        let mut editor = None;
        let opened = cx.open_window(
            crate::chrome::window_options(bounds, size(px(620.0), px(420.0))),
            |window, cx| {
                window.set_window_title(tr("Favorite Tabs — RR Commander"));
                let view =
                    cx.new(|cx| FavoritesEditor::new(workspace, main_window, fav, window, cx));
                view.update(cx, |editor, cx| editor.select(select, window, cx));
                editor = Some(view.downgrade());
                cx.new(|cx| Root::new(view, window, cx))
            },
        );
        match (opened, editor) {
            (Ok(handle), Some(editor)) => self.favorites_editor = Some((handle.into(), editor)),
            (Err(err), _) => tracing::error!("cannot open the Favorite Tabs window: {err:#}"),
            _ => {}
        }
    }
}

/// The Favorite Tabs editor window.
pub struct FavoritesEditor {
    focus: FocusHandle,
    workspace: WeakEntity<Workspace>,
    main_window: gpui::AnyWindowHandle,
    fav: FavoriteTabs,
    selected: Option<ItemPath>,
    name: Entity<InputState>,
    left_to: Choice,
    right_to: Choice,
    keep: Choice,
    place: Choice,
    default_left: Choice,
    default_right: Choice,
    default_keep: Choice,
    loading: bool,
    changed: bool,
    status: Option<String>,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl FavoritesEditor {
    fn new(
        workspace: WeakEntity<Workspace>,
        main_window: gpui::AnyWindowHandle,
        fav: FavoriteTabs,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = Vec::new();
        let name = cx.new(|cx| InputState::new(window, cx));
        subscriptions.push(cx.subscribe_in(
            &name,
            window,
            |this: &mut Self, _, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    this.store_fields(cx);
                }
            },
        ));
        let mut choice = |items: &[&'static str], selected: usize, cx: &mut Context<Self>| {
            let items: Vec<SharedString> =
                items.iter().map(|s| SharedString::from(tr(s))).collect();
            let state =
                cx.new(|cx| SelectState::new(items, Some(IndexPath::new(selected)), window, cx));
            subscriptions.push(cx.subscribe(
                &state,
                |this: &mut Self, _, _: &SelectEvent<Vec<SharedString>>, cx| this.store_fields(cx),
            ));
            state
        };
        let left_to = choice(&TARGETS, 0, cx);
        let right_to = choice(&TARGETS, 1, cx);
        let keep = choice(&TARGETS, 5, cx);
        let place_index = match fav.where_to_add {
            FavoriteWhere::First => 0,
            FavoriteWhere::Last => 1,
            FavoriteWhere::Alphabetical => 2,
        };
        let place = choice(&PLACES, place_index, cx);
        let default_left = choice(&TARGETS, fav.default_left_to.index(), cx);
        let default_right = choice(&TARGETS, fav.default_right_to.index(), cx);
        let default_keep = choice(&TARGETS, fav.default_keep.index(), cx);
        Self {
            focus: cx.focus_handle(),
            workspace,
            main_window,
            fav,
            selected: None,
            name,
            left_to,
            right_to,
            keep,
            place,
            default_left,
            default_right,
            default_keep,
            loading: false,
            changed: false,
            status: None,
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    /// Takes over entries saved from the main window meanwhile, unless the
    /// copy here has unsaved changes.
    fn reload(&mut self, select: Option<ItemPath>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.changed {
            self.fav = Config::get(cx).settings.favorite_tabs.clone();
        }
        if select.is_some() {
            self.select(select, window, cx);
        }
        cx.notify();
    }

    fn rows(&self) -> Vec<(ItemPath, String, String)> {
        tree::flatten(&self.fav.items)
            .into_iter()
            .map(|(path, item)| {
                let (label, detail) = match item {
                    FavoriteItem::Tabs(s) => {
                        let check = if s.id == self.fav.last_loaded {
                            "✓ "
                        } else {
                            ""
                        };
                        (
                            format!("{check}{}", s.name),
                            format!(
                                "{} left, {} right tabs",
                                s.tabs.left.tabs.len(),
                                s.tabs.right.tabs.len()
                            ),
                        )
                    }
                    FavoriteItem::Separator => ("────────".to_owned(), String::new()),
                    FavoriteItem::Menu { name, .. } => (format!("▾ {name}"), String::new()),
                };
                (path, label, detail)
            })
            .collect()
    }

    fn select(&mut self, path: Option<ItemPath>, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = path.filter(|p| tree::get(&self.fav.items, p).is_some());
        let item = self
            .selected
            .as_ref()
            .and_then(|p| tree::get(&self.fav.items, p))
            .cloned();
        let (name, left, right, keep) = match &item {
            Some(FavoriteItem::Tabs(s)) => (
                s.name.clone(),
                s.left_to.index(),
                s.right_to.index(),
                s.keep.index(),
            ),
            Some(FavoriteItem::Menu { name, .. }) => (name.clone(), 0, 1, 5),
            _ => (String::new(), 0, 1, 5),
        };
        self.loading = true;
        self.name.update(cx, |i, cx| i.set_value(name, window, cx));
        for (choice, index) in [
            (&self.left_to, left),
            (&self.right_to, right),
            (&self.keep, keep),
        ] {
            choice.update(cx, |s, cx| {
                s.set_selected_index(Some(IndexPath::new(index)), window, cx)
            });
        }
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

    fn store_fields(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let target = |choice: &Choice, cx: &Context<Self>| {
            choice
                .read(cx)
                .selected_index(cx)
                .and_then(|i| TabsTarget::ALL.get(i.row).copied())
        };
        let place = match self.place.read(cx).selected_index(cx).map(|i| i.row) {
            Some(0) => FavoriteWhere::First,
            Some(2) => FavoriteWhere::Alphabetical,
            _ => FavoriteWhere::Last,
        };
        let defaults = (
            target(&self.default_left, cx),
            target(&self.default_right, cx),
            target(&self.default_keep, cx),
        );
        let before = self.fav.clone();
        self.fav.where_to_add = place;
        if let (Some(l), Some(r), Some(k)) = defaults {
            self.fav.default_left_to = l;
            self.fav.default_right_to = r;
            self.fav.default_keep = k;
        }
        let name = self.name.read(cx).value().to_string();
        let (left, right, keep) = (
            target(&self.left_to, cx),
            target(&self.right_to, cx),
            target(&self.keep, cx),
        );
        if let Some(item) = self
            .selected
            .as_ref()
            .and_then(|p| tree::get_mut(&mut self.fav.items, p))
        {
            match item {
                FavoriteItem::Tabs(s) => {
                    s.name = name;
                    s.left_to = left.unwrap_or(s.left_to);
                    s.right_to = right.unwrap_or(s.right_to);
                    s.keep = keep.unwrap_or(s.keep);
                }
                FavoriteItem::Menu { name: n, .. } => *n = name,
                FavoriteItem::Separator => {}
            }
        }
        if self.fav != before {
            self.changed = true;
        }
        cx.notify();
    }

    fn insert_point(&self) -> ItemPath {
        match &self.selected {
            Some(path) => {
                let mut after = path.clone();
                *after.last_mut().expect("non-empty") += 1;
                after
            }
            None => vec![self.fav.items.len()],
        }
    }

    fn insert(&mut self, item: FavoriteItem, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.insert_point();
        let is_menu = matches!(item, FavoriteItem::Menu { .. });
        if tree::insert(&mut self.fav.items, &at, item) {
            self.changed = true;
            self.select(Some(at), window, cx);
            if is_menu {
                self.name.update(cx, |input, cx| {
                    input.select_all(window, cx);
                    input.focus(window, cx)
                });
            }
        }
    }

    /// Moves the selected entry into the menu right above it (or out of its
    /// menu with `out`), as dragging does upstream.
    fn indent(&mut self, out: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        let target = if out {
            if path.len() < 2 {
                return;
            }
            let mut parent = path[..path.len() - 1].to_vec();
            *parent.last_mut().expect("non-empty") += 1;
            parent
        } else {
            let Some(&index) = path.last() else { return };
            let Some(above) = index.checked_sub(1) else {
                return;
            };
            let mut menu = path[..path.len() - 1].to_vec();
            menu.push(above);
            let Some(FavoriteItem::Menu { items, .. }) = tree::get(&self.fav.items, &menu) else {
                return;
            };
            let mut inside = menu.clone();
            inside.push(items.len());
            inside
        };
        let Some(item) = tree::remove(&mut self.fav.items, &path) else {
            return;
        };
        // Removing shifts nothing before the target in either direction.
        tree::insert(&mut self.fav.items, &target, item);
        self.changed = true;
        self.select(Some(target), window, cx);
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        if tree::remove(&mut self.fav.items, &path).is_none() {
            return;
        }
        self.changed = true;
        let next = if tree::get(&self.fav.items, &path).is_some() {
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
        if let Some(new) = tree::move_item(&mut self.fav.items, &path, up) {
            self.changed = true;
            self.select(Some(new), window, cx);
        }
    }

    fn toggle(&mut self, which: fn(&mut FavoriteTabs) -> &mut bool, cx: &mut Context<Self>) {
        let flag = which(&mut self.fav);
        *flag = !*flag;
        self.changed = true;
        cx.notify();
    }

    fn toggle_entry_history(&mut self, cx: &mut Context<Self>) {
        if let Some(setup) = self.selected.clone().and_then(|p| self.fav.setup_mut(&p)) {
            setup.save_history = !setup.save_history;
            self.changed = true;
            cx.notify();
        }
    }

    /// Loads the selected entry in the main window.
    fn load_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self
            .selected
            .as_ref()
            .and_then(|p| self.fav.setup(p))
            .map(|s| s.name.clone())
        else {
            return;
        };
        self.save(false, window, cx);
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let params = vec![format!("setup={name}")];
        self.main_window
            .update(cx, |_, window, cx| {
                workspace.update(cx, |ws, cx| ws.load_favorite_tabs(&params, window, cx));
                window.activate_window();
            })
            .ok();
    }

    fn save(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.store_fields(cx);
        let mut fav = self.fav.clone();
        // Entries saved from the main window keep their tabs.
        let current = Config::get(cx).settings.favorite_tabs.clone();
        fav.last_loaded = current.last_loaded.clone();
        let result = cx.update_global::<Config, _>(|config, _| {
            config.settings.favorite_tabs = fav;
            config.save()
        });
        if let Some(workspace) = self.workspace.upgrade() {
            workspace.update(cx, |ws, cx| ws.refresh_main_menu(cx));
        }
        match result {
            Ok(()) => {
                self.changed = false;
                if close {
                    window.remove_window();
                }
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
            ("s", true, _) => self.save(true, window, cx),
            ("up", false, true) => self.move_selected(true, window, cx),
            ("down", false, true) => self.move_selected(false, window, cx),
            ("right", false, true) => self.indent(false, window, cx),
            ("left", false, true) => self.indent(true, window, cx),
            ("up", false, false) if in_list => {
                let index = current.map_or(0, |i| i.saturating_sub(1));
                self.select(go(index), window, cx);
            }
            ("down", false, false) if in_list => {
                let index = current.map_or(0, |i| (i + 1).min(rows.len().saturating_sub(1)));
                self.select(go(index), window, cx);
            }
            ("delete", false, false) if in_list => self.delete(window, cx),
            ("enter", false, false) if in_list => self.load_selected(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Render for FavoritesEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let rows = self.rows();
        let item = self
            .selected
            .as_ref()
            .and_then(|p| tree::get(&self.fav.items, p))
            .cloned();
        let label = |text: &'static str| {
            div()
                .w(px(130.0))
                .flex_none()
                .text_color(theme.muted_foreground)
                .child(text)
        };
        let row = || div().flex().flex_row().items_center().gap_2();
        let list = uniform_list(
            "favorite-tabs",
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
                                        .w(px(200.0))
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
                                .on_click(cx.listener(
                                    move |this, event: &ClickEvent, window, cx| {
                                        this.select(Some(path.clone()), window, cx);
                                        window.focus(&this.focus, cx);
                                        if event.click_count() == 2 {
                                            this.load_selected(window, cx);
                                        }
                                    },
                                )),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1();

        let mut fields = div().flex().flex_col().gap_2();
        match &item {
            Some(FavoriteItem::Tabs(setup)) => {
                fields = fields
                    .child(row().child(label(tr("Name"))).child(div().flex_1().child(Input::new(&self.name))))
                    .child(
                        row()
                            .child(label(tr("Saved left tabs go")))
                            .child(div().w(px(160.0)).child(Select::new(&self.left_to))),
                    )
                    .child(
                        row()
                            .child(label(tr("Saved right tabs go")))
                            .child(div().w(px(160.0)).child(Select::new(&self.right_to))),
                    )
                    .child(
                        row()
                            .child(label(tr("Keep existing tabs")))
                            .child(div().w(px(160.0)).child(Select::new(&self.keep))),
                    )
                    .child(
                        Checkbox::new("entry-history")
                            .label(tr("Save the directory history"))
                            .checked(setup.save_history)
                            .on_click(cx.listener(|this, _: &bool, _, cx| this.toggle_entry_history(cx))),
                    )
                    .child(
                        div().text_color(theme.muted_foreground).child(
                            if self.fav.use_restore_options {
                                tr("Enter or double click loads these tabs.")
                            } else {
                                tr("Enter or double click loads these tabs. Targets and kept tabs apply only with \"Use the restore options\" below.")
                            },
                        ),
                    );
            }
            Some(FavoriteItem::Menu { .. }) => {
                fields = fields
                    .child(row().child(label(tr("Name"))).child(div().flex_1().child(Input::new(&self.name))))
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .child(tr("Sub-menu: Alt+→ moves an entry into the menu above it, Alt+← out of its menu.")),
                    );
            }
            Some(FavoriteItem::Separator) => {
                fields = fields.child(
                    div()
                        .text_color(theme.muted_foreground)
                        .child(tr("Separator")),
                );
            }
            None => {
                fields = fields.child(div().text_color(theme.muted_foreground).child(tr(
                    "No Favorite Tabs yet: save the current tabs from the Favorites menu.",
                )));
            }
        }

        let tool =
            |id: &'static str, text: &'static str| button(&theme, id.into(), text.into(), false);
        let tools =
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap_2()
                .child(
                    tool("add-separator", tr("Add separator")).on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            this.insert(FavoriteItem::Separator, window, cx)
                        },
                    )),
                )
                .child(tool("add-menu", tr("Add sub-menu")).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.insert(
                            FavoriteItem::Menu {
                                name: tr("Submenu").into(),
                                items: Vec::new(),
                            },
                            window,
                            cx,
                        )
                    },
                )))
                .child(tool("into", tr("Into menu above (Alt+→)")).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.indent(false, window, cx)),
                ))
                .child(tool("out", tr("Out of menu (Alt+←)")).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.indent(true, window, cx)),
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
                     which: fn(&mut FavoriteTabs) -> &mut bool| {
            Checkbox::new(id)
                .label(text)
                .checked(checked)
                .on_click(cx.listener(move |this, _: &bool, _, cx| this.toggle(which, cx)))
        };
        let options = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(row().flex_wrap().gap_4().child(check(
                "restore",
                tr("Use the restore options (targets, kept tabs, history per entry)"),
                self.fav.use_restore_options,
                |f| &mut f.use_restore_options,
            )))
            .child(
                row()
                    .flex_wrap()
                    .gap_4()
                    .child(check(
                        "after-save",
                        tr("Open this window after saving new tabs"),
                        self.fav.config_after_save,
                        |f| &mut f.config_after_save,
                    ))
                    .child(check(
                        "after-resave",
                        "… after re-saving",
                        self.fav.config_after_resave,
                        |f| &mut f.config_after_resave,
                    )),
            )
            .child(
                row()
                    .child(label(tr("New entries go")))
                    .child(div().w(px(180.0)).child(Select::new(&self.place)))
                    .child(check(
                        "default-history",
                        "and save the directory history",
                        self.fav.default_save_history,
                        |f| &mut f.default_save_history,
                    )),
            )
            .child(
                row()
                    .child(label(tr("New entries: left")))
                    .child(div().w(px(120.0)).child(Select::new(&self.default_left)))
                    .child(div().text_color(theme.muted_foreground).child("right"))
                    .child(div().w(px(120.0)).child(Select::new(&self.default_right)))
                    .child(div().text_color(theme.muted_foreground).child("keep"))
                    .child(div().w(px(120.0)).child(Select::new(&self.default_keep))),
            );

        let status = self.status.clone().unwrap_or_else(|| {
            if self.changed {
                tr("Changed: Save (Ctrl+S) keeps the changes, Esc drops them").into()
            } else {
                String::new()
            }
        });

        div()
            .id("favorites-editor")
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
                    TitleBar::new().child(div().flex_1().text_center().child(tr("Favorite Tabs"))),
                )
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
                            .accept(
                                icon_button(&theme, "save", ButtonIcon::Save, tr("Save"), true)
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.save(true, window, cx)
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
