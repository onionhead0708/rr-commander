// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The main menu row (ADR-000060). Modelled on gpui-component's
//! `AppMenuBar`, which copies its menus once and cannot be opened from a
//! key: this one builds a menu each time it opens, so check marks follow
//! the current state, and opens from Alt+letter (the underlined mnemonic,
//! as LCL does) and F10 (as GTK does).

use gpui::{
    App, ClickEvent, Context, DismissEvent, Entity, FocusHandle, Focusable as _, KeyBinding, Menu,
    MenuItem, MouseButton, Render, Subscription, WeakEntity, Window, anchored, deferred, div,
    prelude::*, px,
};
use gpui_base::actions::{SelectLeft, SelectRight};
use gpui_component::{ActiveTheme as _, menu::PopupMenu};

use crate::{menubar, workspace::Workspace};

const CONTEXT: &str = "MainMenuBar";

/// Opens a main menu by its mnemonic letter; an empty `key` opens the
/// first menu (F10).
#[derive(
    Clone, Debug, Default, PartialEq, serde::Deserialize, schemars::JsonSchema, gpui::Action,
)]
#[action(namespace = menu)]
#[serde(deny_unknown_fields)]
pub struct OpenMainMenu {
    /// The mnemonic letter, lower case.
    pub key: String,
}

/// Alt+letter for every menu's mnemonic and F10, while no dialog is open.
/// Bound before the hotkeys, so a hotkey on the same key wins (in upstream
/// too, a hotkey goes before a menu mnemonic).
pub fn bindings() -> Vec<KeyBinding> {
    let context = Some("Workspace && !Dialog");
    let mut keys: Vec<KeyBinding> = menubar::mnemonic_letters()
        .into_iter()
        .map(|letter| {
            KeyBinding::new(
                &format!("alt-{letter}"),
                OpenMainMenu {
                    key: letter.to_string(),
                },
                context,
            )
        })
        .collect();
    keys.push(KeyBinding::new("f10", OpenMainMenu::default(), context));
    keys
}

/// The menu row.
pub struct MainMenuBar {
    workspace: WeakEntity<Workspace>,
    titles: Vec<(String, Option<usize>)>,
    open: Option<usize>,
    popup: Option<Entity<PopupMenu>>,
    /// The focus before the menu opened: the menu's commands go there.
    action_context: Option<FocusHandle>,
    /// Opened from a key: the mnemonics stay underlined.
    from_keys: bool,
    _dismiss: Option<Subscription>,
}

impl MainMenuBar {
    pub fn new(workspace: WeakEntity<Workspace>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            workspace,
            titles: Vec::new(),
            open: None,
            popup: None,
            action_context: None,
            from_keys: false,
            _dismiss: None,
        };
        this.reload(cx);
        this
    }

    /// Reads the menu titles again (the Favorites menu can appear).
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.titles = menubar::titles(&menubar::menus(cx, &|_| false));
        self.open = None;
        self.popup = None;
        cx.notify();
    }

    /// `OpenMainMenu`: the menu whose mnemonic is `key`, or the first.
    pub fn open_by_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let index = if key.is_empty() {
            Some(0)
        } else {
            self.titles.iter().position(|(title, at)| {
                at.and_then(|at| title[at..].chars().next())
                    .is_some_and(|c| c.to_lowercase().eq(key.chars()))
            })
        };
        if let Some(index) = index {
            self.from_keys = true;
            if self.open == Some(index) {
                self.close(window, cx);
            } else {
                self.open(index, window, cx);
            }
        }
    }

    fn open(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.is_none() {
            self.action_context = window.focused(cx);
        }
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let menus = {
            let ws = workspace.read(cx);
            menubar::menus(cx, &|command| ws.menu_checked(command, cx))
        };
        let Some(menu) = menus.into_iter().nth(index) else {
            return;
        };
        let context = self.action_context.clone();
        let popup = PopupMenu::build(window, cx, move |popup, window, cx| {
            let popup = match context {
                Some(handle) => popup.action_context(handle),
                None => popup,
            };
            fill(popup, menu.items, window, cx)
        });
        let focus = popup.focus_handle(cx);
        window.focus(&focus, cx);
        self._dismiss =
            Some(
                cx.subscribe_in(&popup, window, |this, _, _: &DismissEvent, _, cx| {
                    // The popup gives the focus back itself.
                    this.open = None;
                    this.popup = None;
                    this.action_context = None;
                    cx.notify();
                }),
            );
        self.popup = Some(popup);
        self.open = Some(index);
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = None;
        self.popup = None;
        if let Some(handle) = self.action_context.take() {
            window.focus(&handle, cx);
        }
        cx.notify();
    }

    fn step(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(open), n) = (self.open, self.titles.len()) else {
            return;
        };
        if n == 0 {
            return;
        }
        let next = (open as isize + delta).rem_euclid(n as isize) as usize;
        self.open(next, window, cx);
    }
}

/// Puts `items` into `popup`, sub-menus included.
fn fill(
    mut popup: PopupMenu,
    items: Vec<MenuItem>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    for item in items {
        popup = match item {
            MenuItem::Separator => popup.separator(),
            MenuItem::Action {
                name,
                action,
                checked,
                disabled,
                ..
            } => popup.menu_with_check_and_disabled(name, checked, action, disabled),
            MenuItem::Submenu(Menu { name, items, .. }) => {
                popup.submenu(name, window, cx, move |sub, window, cx| {
                    let items = items.iter().map(clone_item).collect();
                    fill(sub, items, window, cx)
                })
            }
            _ => popup,
        };
    }
    scroll_if_needed(popup, window)
}

/// Lets a menu use the window's whole height and scroll only beyond that:
/// gpui-component stops at half of it, or 450 px. The 40 px are the margin
/// kept free around a menu and our own window shadow.
pub(crate) fn scroll_if_needed(menu: PopupMenu, window: &Window) -> PopupMenu {
    menu.scrollable(true)
        .max_h((window.viewport_size().height - px(40.0)).max(px(100.0)))
}

fn clone_item(item: &MenuItem) -> MenuItem {
    match item {
        MenuItem::Separator => MenuItem::Separator,
        MenuItem::Action {
            name,
            action,
            os_action,
            checked,
            disabled,
        } => MenuItem::Action {
            name: name.clone(),
            action: action.boxed_clone(),
            os_action: *os_action,
            checked: *checked,
            disabled: *disabled,
        },
        MenuItem::Submenu(menu) => MenuItem::Submenu(Menu {
            name: menu.name.clone(),
            items: menu.items.iter().map(clone_item).collect(),
            disabled: menu.disabled,
        }),
        // System menus (macOS) are not in our table.
        _ => MenuItem::Separator,
    }
}

impl Render for MainMenuBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        // LCL and GTK underline the mnemonics while Alt is held (or a menu
        // is open from the keyboard).
        let underline = window.modifiers().alt || (self.open.is_some() && self.from_keys);
        div()
            .id("main-menu-bar")
            .key_context(CONTEXT)
            .on_action(cx.listener(|this, _: &SelectLeft, window, cx| this.step(-1, window, cx)))
            .on_action(cx.listener(|this, _: &SelectRight, window, cx| this.step(1, window, cx)))
            .size_full()
            .flex()
            .flex_row()
            .items_center()
            .gap_x_1()
            .children(self.titles.iter().enumerate().map(|(index, (title, at))| {
                let open = self.open == Some(index);
                let highlights = at
                    .filter(|_| underline)
                    .and_then(|at| {
                        let len = title[at..].chars().next()?.len_utf8();
                        Some(vec![(
                            at..at + len,
                            gpui::HighlightStyle {
                                underline: Some(gpui::UnderlineStyle {
                                    thickness: px(1.0),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                        )])
                    })
                    .unwrap_or_default();
                div()
                    .id(index)
                    .relative()
                    .child(
                        div()
                            .id("title")
                            .px_2()
                            .py(px(2.0))
                            .rounded_sm()
                            .cursor_default()
                            .when(open, |d| {
                                d.bg(theme.accent).text_color(theme.accent_foreground)
                            })
                            .when(!open, |d| d.hover(|d| d.bg(theme.accent.opacity(0.6))))
                            .child(gpui::StyledText::new(title.clone()).with_highlights(highlights))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    if this.open == Some(index) {
                                        this.close(window, cx);
                                    } else {
                                        this.from_keys = false;
                                        this.open(index, window, cx);
                                    }
                                }),
                            )
                            .on_click(|_: &ClickEvent, _, cx: &mut App| cx.stop_propagation())
                            .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                                if *hovered && this.open.is_some() && this.open != Some(index) {
                                    this.open(index, window, cx);
                                }
                            })),
                    )
                    .when_some(self.popup.clone().filter(|_| open), |d, popup| {
                        d.child(deferred(
                            anchored()
                                .anchor(gpui::Anchor::TopLeft)
                                .snap_to_window_with_margin(px(8.0))
                                .child(div().occlude().top_1().child(popup)),
                        ))
                    })
            }))
    }
}
