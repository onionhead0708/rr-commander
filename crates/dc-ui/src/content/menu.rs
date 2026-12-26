// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The menu of a plugin's fields (upstream `FillContentFieldMenu`,
//! `doublecmd/src/ufilefunctions.pas`).

use std::{cell::RefCell, rc::Rc};

use dc_plugins::wdx::FieldKind;
use gpui::{App, Context, Window};
use gpui_component::menu::{PopupMenu, PopupMenuItem};

use super::{Content, FieldName, is_short};

use crate::i18n::tr;

/// Called with the chosen field.
pub type Chosen = Rc<dyn Fn(&FieldName, &mut Window, &mut App)>;

/// Adds the fields of `plugin`, with their units, to `menu`.
pub fn fields(
    mut menu: PopupMenu,
    plugin: &Content,
    chosen: Chosen,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(info) = plugin.session.known_info() else {
        return menu.label(tr("Its fields are not known (yet)"));
    };
    let item = |caption: &str, field: &str, unit: &str| {
        let name = FieldName {
            plugin: plugin.name.clone(),
            field: field.to_owned(),
            unit: unit.to_owned(),
        };
        let chosen = chosen.clone();
        PopupMenuItem::new(caption.to_owned())
            .on_click(move |_, window, cx| chosen(&name, window, cx))
    };
    for field in info.fields.iter().filter(|f| is_short(f)) {
        if field.units.is_empty() || field.kind == FieldKind::Choice {
            menu = menu.item(item(&field.name, &field.name, ""));
        } else {
            let items = field.units.iter().map(|u| item(u, &field.name, u));
            let items = RefCell::new(items.collect::<Vec<_>>());
            menu = menu.submenu(field.name.clone(), window, cx, move |sub, _, _| {
                items.take().into_iter().fold(sub, PopupMenu::item)
            });
        }
    }
    crate::main_menu_bar::scroll_if_needed(menu, window)
}
