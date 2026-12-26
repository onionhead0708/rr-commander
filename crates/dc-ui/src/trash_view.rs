// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What is in the trash (`cm_OpenTrash`, ADR-000117): put back, delete for
//! good, empty. Upstream shows `trash:///` in a panel, through GIO. macOS
//! has no way to list it; there its folder is opened in the panel.

use gpui::{Context, Window};

use crate::workspace::Workspace;

#[cfg(target_os = "macos")]
impl Workspace {
    pub(crate) fn open_trash(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(home) = crate::location::home_dir() {
            let location = crate::location::Location::Local(home.join(".Trash"));
            self.update_active(cx, |panel, cx| panel.navigate(location, None, cx));
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) use list::TrashList;

#[cfg(not(target_os = "macos"))]
mod list {
    use std::collections::BTreeSet;

    use dc_core::operation::Operation;
    use dc_vfs_trash::trashed::{self, PurgeOperation, RestoreOperation, TrashItem, TrashedItem};
    use gpui::{
        ClickEvent, KeyDownEvent, ScrollStrategy, SharedString, UniformListScrollHandle, div,
        prelude::*, px, uniform_list,
    };
    use gpui_component::ActiveTheme as _;

    use super::{Context, Window, Workspace};
    use crate::{
        dialog::{Dialog, button},
        format,
        i18n::{tr, trf},
        location::file_task,
        ops::Planned,
    };

    /// The list as it is shown.
    pub(crate) struct TrashList {
        items: Vec<TrashedItem>,
        cursor: usize,
        marked: BTreeSet<usize>,
        /// Asked before these are deleted for good.
        asking: Option<Vec<usize>>,
        scroll: UniformListScrollHandle,
    }

    impl TrashList {
        fn new(items: Vec<TrashedItem>) -> Self {
            Self {
                items,
                cursor: 0,
                marked: BTreeSet::new(),
                asking: None,
                scroll: UniformListScrollHandle::new(),
            }
        }

        fn go(&mut self, row: usize) {
            self.cursor = row.min(self.items.len().saturating_sub(1));
            self.scroll
                .scroll_to_item(self.cursor, ScrollStrategy::Nearest);
        }

        fn mark(&mut self, row: usize) {
            if row < self.items.len() && !self.marked.remove(&row) {
                self.marked.insert(row);
            }
        }

        /// The marked ones, or the one under the cursor.
        fn targets(&self) -> Vec<usize> {
            match self.marked.is_empty() {
                true if self.items.is_empty() => Vec::new(),
                true => vec![self.cursor],
                false => self.marked.iter().copied().collect(),
            }
        }
    }

    impl Workspace {
        /// Lists the trash; reading it may take a while.
        pub(crate) fn open_trash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
            let items = file_task(trashed::list);
            cx.spawn_in(window, async move |this, cx| {
                let items = items.await;
                this.update_in(cx, |this, window, cx| match items {
                    // Something else was opened meanwhile.
                    _ if this.dialog.is_some() => {}
                    Ok(items) if items.is_empty() => {
                        this.show_message(tr("The trash is empty").into(), cx)
                    }
                    Ok(items) => {
                        this.dialog = Some(Dialog::Trash(TrashList::new(items)));
                        window.focus(&this.dialog_focus, cx);
                        cx.notify();
                    }
                    Err(err) => this.show_message(err.to_string(), cx),
                })
                .ok();
            })
            .detach();
        }

        pub(crate) fn on_trash_key(
            &mut self,
            event: &KeyDownEvent,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) {
            let Some(Dialog::Trash(list)) = &mut self.dialog else {
                return;
            };
            let key = event.keystroke.key.as_str();
            if list.asking.is_some() {
                match key {
                    "enter" | "y" => self.purge_asked(window, cx),
                    "escape" | "n" => {
                        list.asking = None;
                        cx.notify();
                    }
                    _ => {}
                }
                return;
            }
            let now = list.cursor;
            match key {
                "escape" => {
                    self.cancel_dialog(window, cx);
                }
                "enter" => self.restore_trashed(window, cx),
                "delete" | "f8" => list.asking = Some(list.targets()),
                "space" => list.mark(now),
                "insert" => {
                    list.mark(now);
                    list.go(now + 1);
                }
                "a" if event.keystroke.modifiers.secondary() => {
                    list.marked = (0..list.items.len()).collect();
                }
                "up" => list.go(now.saturating_sub(1)),
                "down" => list.go(now + 1),
                "pageup" => list.go(now.saturating_sub(15)),
                "pagedown" => list.go(now + 15),
                "home" => list.go(0),
                "end" => list.go(usize::MAX),
                _ => {}
            }
            cx.notify();
        }

        fn restore_trashed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
            let Some(Dialog::Trash(list)) = &self.dialog else {
                return;
            };
            let rows = list.targets();
            self.on_trashed("Restore", rows, window, cx, |items| {
                Box::new(RestoreOperation::new(items))
            });
        }

        fn purge_asked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
            let Some(Dialog::Trash(list)) = &mut self.dialog else {
                return;
            };
            let Some(rows) = list.asking.take() else {
                return;
            };
            self.on_trashed("Delete from the trash:", rows, window, cx, |items| {
                Box::new(PurgeOperation::new(items))
            });
        }

        /// Closes the list and runs an operation on `rows`; what is left is
        /// listed again when it is done.
        fn on_trashed(
            &mut self,
            verb: &str,
            rows: Vec<usize>,
            window: &mut Window,
            cx: &mut Context<Self>,
            make: impl FnOnce(Vec<TrashItem>) -> Box<dyn Operation>,
        ) {
            let Some(Dialog::Trash(list)) = &self.dialog else {
                return;
            };
            let items: Vec<_> = rows
                .iter()
                .filter_map(|row| list.items.get(*row))
                .map(|item| item.item.clone())
                .collect();
            if items.is_empty() {
                return;
            }
            let more = items.len() < list.items.len();
            let what = match &items[..] {
                [one] => format!("\"{}\"", one.name.to_string_lossy()),
                many => format!("{} items", many.len()),
            };
            self.dialog = None;
            self.focus_active(window, cx);
            let planned = Planned {
                name: format!("{verb} {what}"),
                operation: make(items),
            };
            let handle = window.window_handle();
            self.start_then(planned, false, cx, move |_, this, cx| {
                if !more {
                    return;
                }
                let this = this.clone();
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, cx| {
                        let _ = this.update(cx, |this, cx| this.open_trash(window, cx));
                    });
                });
            });
            cx.notify();
        }

        pub(crate) fn render_trash(
            &self,
            list: &TrashList,
            body: gpui::Stateful<gpui::Div>,
            cx: &mut Context<Self>,
        ) -> gpui::Stateful<gpui::Div> {
            let theme = cx.theme().clone();
            let body = body
                .w(px(900.0))
                .child(trf!("Trash: {} items", list.items.len()));
            if let Some(rows) = &list.asking {
                let question = match &rows[..] {
                    [row] => trf!(
                        "Delete \"{}\" for good? It cannot be put back then.",
                        list.items[*row].entry.name.to_string_lossy()
                    ),
                    rows => trf!(
                        "Delete {} items for good? They cannot be put back then.",
                        rows.len()
                    ),
                };
                return body.child(question).child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .justify_end()
                        .child(
                            button(&theme, "trash-yes".into(), tr("Delete").into(), true).on_click(
                                cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.purge_asked(window, cx)
                                }),
                            ),
                        )
                        .child(
                            button(&theme, "trash-no".into(), tr("Cancel").into(), false).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                    if let Some(Dialog::Trash(list)) = &mut this.dialog {
                                        list.asking = None;
                                        cx.notify();
                                    }
                                }),
                            ),
                        ),
                );
            }
            let rows: Vec<[SharedString; 4]> = list
                .items
                .iter()
                .map(|item| {
                    let place = item.original_path();
                    let place = place.parent().map(|p| p.display().to_string());
                    let name = item.entry.name.to_string_lossy();
                    let (name, size) = match item.entry.is_dir_like() {
                        true => (format::dir_name(&name), "<DIR>".to_owned()),
                        false => (name.into_owned(), format::size(item.entry.size)),
                    };
                    [
                        name.into(),
                        place.unwrap_or_default().into(),
                        size.into(),
                        format::time(item.deleted()).into(),
                    ]
                })
                .collect();
            let (cursor, marked, count) = (list.cursor, list.marked.clone(), rows.len());
            let cell = |width: f32| {
                div()
                    .w(px(width))
                    .flex_none()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
            };
            let head = div()
                .flex()
                .flex_row()
                .gap_2()
                .px_2()
                .text_color(theme.muted_foreground)
                .child(cell(260.0).child(tr("Name")))
                .child(cell(340.0).child(tr("Was in")))
                .child(cell(80.0).child(tr("Size")))
                .child(cell(130.0).child(tr("Deleted")));
            let rows_view = uniform_list(
                "trash",
                count,
                cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                    let theme = cx.theme().clone();
                    range
                        .map(|row| {
                            let [name, place, size, time] = rows[row].clone();
                            div()
                                .id(("trashed", row))
                                .h(px(22.0))
                                .px_2()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .when(marked.contains(&row), |line| line.text_color(theme.danger))
                                .when(row == cursor, |line| line.bg(theme.list_active))
                                .when(row != cursor, |line| {
                                    line.hover(|line| line.bg(theme.list_hover))
                                })
                                .child(cell(260.0).child(name))
                                .child(cell(340.0).child(place))
                                .child(cell(80.0).child(size))
                                .child(cell(130.0).child(time))
                                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                                    if let Some(Dialog::Trash(list)) = &mut this.dialog {
                                        list.go(row);
                                        if event.modifiers().secondary() {
                                            list.mark(row);
                                        }
                                        cx.notify();
                                    }
                                }))
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&list.scroll)
            .h(px(400.0));
            body.child(head).child(rows_view).child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .justify_end()
                    .child(
                        button(
                            &theme,
                            "trash-restore".into(),
                            tr("Put back (Enter)").into(),
                            true,
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| this.restore_trashed(window, cx),
                        )),
                    )
                    .child(
                        button(
                            &theme,
                            "trash-delete".into(),
                            tr("Delete… (Del)").into(),
                            false,
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                if let Some(Dialog::Trash(list)) = &mut this.dialog {
                                    list.asking = Some(list.targets());
                                    cx.notify();
                                }
                            },
                        )),
                    )
                    .child(
                        button(
                            &theme,
                            "trash-empty".into(),
                            tr("Empty the trash…").into(),
                            false,
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                if let Some(Dialog::Trash(list)) = &mut this.dialog {
                                    list.asking = Some((0..list.items.len()).collect());
                                    cx.notify();
                                }
                            },
                        )),
                    )
                    .child(
                        button(
                            &theme,
                            "trash-close".into(),
                            tr("Close (Esc)").into(),
                            false,
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| {
                                this.cancel_dialog(window, cx);
                            },
                        )),
                    ),
            )
        }
    }
}
