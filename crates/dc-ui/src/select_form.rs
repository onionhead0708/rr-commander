// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Selecting a group of files (`cm_MarkPlus`, `cm_MarkMinus`; upstream
//! `TFileView.MarkGroup`, `doublecmd/src/fileviews/ufileview.pas:2332`, and
//! `fmaskinputdlg.pas`): by masks, attributes, or a saved search written as
//! `>name` (ADR-000143).

use dc_core::MaskList;
use dc_vfs_local::search::{SearchQuery, Searcher};
use gpui::{
    App, AppContext as _, Context, Entity, IntoElement, Render, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _,
    button::Button,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
};

use crate::{
    actions,
    config::Config,
    history::Typed,
    i18n::{tr, trf},
    workspace::Workspace,
};

/// Upstream `cTemplateSign`.
const TEMPLATE_SIGN: char = '>';

/// What is asked under the masks.
struct SelectForm {
    masks: Entity<InputState>,
    attributes: Entity<InputState>,
}

impl SelectForm {
    /// A button with a list; what is chosen there replaces the masks.
    fn list(
        &self,
        id: &'static str,
        label: &'static str,
        empty: &'static str,
        items: Vec<(String, String)>,
    ) -> impl IntoElement + use<> {
        let masks = self.masks.clone();
        Button::new(id)
            .label(format!("{} ▾", tr(label)))
            .outline()
            .dropdown_menu(move |mut menu, _, _| {
                if items.is_empty() {
                    return menu.item(PopupMenuItem::new(tr(empty)).disabled(true));
                }
                for (shown, text) in items.clone() {
                    let masks = masks.clone();
                    menu = menu.item(PopupMenuItem::new(shown).on_click(move |_, window, cx| {
                        masks.update(cx, |input, cx| {
                            input.set_value(text.clone(), window, cx);
                            input.focus(window, cx);
                        });
                    }));
                }
                menu
            })
    }
}

impl Render for SelectForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let typed = Typed::get(cx).masks;
        let typed = typed.into_iter().map(|text| (text.clone(), text)).collect();
        let saved = (Config::get(cx).settings.search_templates.iter())
            .map(|t| (t.name.clone(), format!("{TEMPLATE_SIGN}{}", t.name)))
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(self.list(
                        "select-typed",
                        "Masks typed before",
                        "No history yet",
                        typed,
                    ))
                    .child(self.list(
                        "select-template",
                        "Saved searches",
                        "None yet: save one in Find Files",
                        saved,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(90.0)).child(tr("Attributes")))
                    .child(div().flex_1().child(Input::new(&self.attributes))),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(
                        "+ must be set, - must not: d+ folders, l+ links, ux+ executable, \
                         ow+ writable by others; | means or",
                    )),
            )
    }
}

/// The check for `text` (masks or `>name`) and `attributes`; `None` when
/// masks alone decide.
fn searcher(text: &str, attributes: &str, cx: &App) -> Result<Option<Searcher>, String> {
    let query = match text.strip_prefix(TEMPLATE_SIGN) {
        Some(name) => {
            let templates = &Config::get(cx).settings.search_templates;
            let template = dc_config::search::find(templates, name)
                .ok_or_else(|| trf!("No search template \"{}\"", name))?;
            // As upstream, attributes typed besides do not count.
            crate::find::template_query(template)?
        }
        None if attributes.trim().is_empty() => return Ok(None),
        None => SearchQuery {
            masks: text.to_owned(),
            attributes: attributes.to_owned(),
            ..SearchQuery::default()
        },
    };
    Searcher::new(query)
        .map(Some)
        .map_err(|err| err.to_string())
}

impl Workspace {
    /// Selects or unselects what fits, in the active panel.
    fn mark_group(&mut self, select: bool, text: &str, attributes: &str, cx: &mut Context<Self>) {
        let searcher = match searcher(text, attributes, cx) {
            Ok(searcher) => searcher,
            Err(message) => return self.show_message(message, cx),
        };
        self.update_active(cx, |panel, cx| {
            panel.update_model(cx, |model| match &searcher {
                None => model.select_mask(&MaskList::new(text), select, false),
                Some(searcher) => model.select_where(select, |row| {
                    // A flat view names entries by path.
                    let mut entry = row.entry.clone();
                    entry.name = row.name.clone().into();
                    entry.size = row.size();
                    searcher.fits(&entry)
                }),
            })
        });
    }

    /// `cm_MarkPlus`, `cm_MarkMinus`; with `mask=…` (and `attr=…`) without
    /// asking.
    pub(crate) fn mark(
        &mut self,
        select: bool,
        params: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let given = actions::param(params, "attr").unwrap_or_default();
        if let Some(mask) = actions::param(params, "mask") {
            return self.mark_group(select, mask, given, cx);
        }
        let title = match select {
            true => tr("Select files"),
            false => tr("Unselect files"),
        };
        let attributes = cx.new(|cx| InputState::new(window, cx).default_value(given.to_owned()));
        let read = attributes.clone();
        self.open_prompt(
            title,
            "*.*",
            false,
            move |this, text, _, _, cx| {
                if !text.starts_with(TEMPLATE_SIGN) {
                    Typed::add(|all| &mut all.masks, &text, cx);
                }
                let attributes = read.read(cx).value().to_string();
                this.mark_group(select, &text, &attributes, cx);
            },
            window,
            cx,
        );
        let enter = cx.subscribe_in(
            &attributes,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.submit_prompt(false, window, cx);
                }
            },
        );
        self.keep(enter);
        if let Some(masks) = self.prompt_input() {
            let form = cx.new(|_| SelectForm { masks, attributes });
            self.add_form(form);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use dc_config::search::{SearchTemplate, SizeUnit, TimeUnit};
    use dc_core::{EntryKind, FileEntry};

    use super::*;
    use crate::model::{PanelModel, Sort};

    #[test]
    fn a_saved_search_picks_files() {
        let day = Duration::from_secs(86_400);
        let row = |name: &str, size, days| FileEntry {
            name: name.into(),
            kind: EntryKind::File,
            size,
            modified: Some(SystemTime::now() - day * days),
            accessed: None,
            created: None,
            mode: None,
            uid: None,
            gid: None,
            attributes: None,
        };
        let mut model = PanelModel::new(Sort::default(), false);
        model.reset(true);
        model.extend(vec![
            row("sub/new.log", 5000, 1),
            row("old.log", 5000, 9),
            row("small.log", 10, 1),
            row("new.txt", 5000, 1),
        ]);
        let template = SearchTemplate {
            masks: "*.log".into(),
            newer_than: Some(3),
            newer_than_unit: TimeUnit::Day,
            size_from: Some(2),
            size_unit: SizeUnit::Kilo,
            ..SearchTemplate::default()
        };
        let query = crate::find::template_query(&template).unwrap();
        let searcher = Searcher::new(query).unwrap();
        model.select_where(true, |row| {
            let mut entry = row.entry.clone();
            entry.name = row.name.clone().into();
            searcher.fits(&entry)
        });
        let names: Vec<_> = model.targets().iter().map(|r| r.name.clone()).collect();
        assert_eq!(names, ["new.log"]);
    }
}
