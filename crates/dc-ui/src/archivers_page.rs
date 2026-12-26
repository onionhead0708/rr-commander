// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Options ▸ Archivers (upstream `TfrmOptionsArchivers`,
//! `doublecmd/src/frames/foptionsarchivers.pas`): the external archivers of
//! `multiarc.ini`, one chosen at a time with its fields, in our own
//! `multiarc.ini` (ADR-000109). Not here: upstream's Import/Export and the
//! variable helper menus.

use dc_vfs_archive::multiarc::{MultiArcAddon, MultiArcList, ini::form_mode};
use gpui::{
    AppContext as _, ClickEvent, Context, Entity, Render, SharedString, Window, div, prelude::*,
    px, uniform_list,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _,
    checkbox::Checkbox,
    input::{Input, InputState, Textarea, TextareaState},
};

use crate::dialog::button;
use crate::i18n::{tr, trf};

/// The one-line fields, in the page's order: label, placeholder.
const FIELDS: [(&str, &str); 16] = [
    ("Name", "7Z"),
    ("Description", "7-Zip - www.7-zip.org"),
    ("Archiver", "7z, or a full path; $VAR for a variable"),
    ("Fallback archivers", "7za,7zr (comma-separated)"),
    ("Extension", "7z,cb7 (comma-separated)"),
    ("List", "%P l %AQ"),
    ("Listing start", "^----- (optional)"),
    ("Listing finish", "^----- (optional)"),
    ("Extract", "%P x -y %AQ @%LQU"),
    ("Extract without path", ""),
    ("Add", "%P a -y %AQ @%LQU"),
    ("Delete", "%P d -y %AQ @%LQU"),
    ("Test", "%P t %AQ"),
    ("ID", "37 7A BC AF 27 1C"),
    ("ID position", "0, -22, <SeekID>"),
    ("ID seek range", "1048576"),
];

/// The page.
pub struct ArchiversPage {
    list: MultiArcList,
    /// The addon whose fields are shown.
    selected: Option<usize>,
    fields: Vec<Entity<InputState>>,
    /// `Format0`… one per line.
    format: Entity<TextareaState>,
    message: Option<String>,
}

/// The text of field `i` of `addon`.
fn field(addon: &MultiArcAddon, i: usize) -> &str {
    match i {
        0 => &addon.name,
        1 => &addon.description,
        2 => &addon.archiver,
        3 => &addon.fallback_archivers,
        4 => &addon.extension,
        5 => &addon.list,
        6 => &addon.start,
        7 => &addon.end,
        8 => &addon.extract,
        9 => &addon.extract_without_path,
        10 => &addon.add,
        11 => &addon.delete,
        12 => &addon.test,
        13 => &addon.id,
        14 => &addon.id_pos,
        _ => &addon.id_seek_range,
    }
}

fn field_mut(addon: &mut MultiArcAddon, i: usize) -> &mut String {
    match i {
        0 => &mut addon.name,
        1 => &mut addon.description,
        2 => &mut addon.archiver,
        3 => &mut addon.fallback_archivers,
        4 => &mut addon.extension,
        5 => &mut addon.list,
        6 => &mut addon.start,
        7 => &mut addon.end,
        8 => &mut addon.extract,
        9 => &mut addon.extract_without_path,
        10 => &mut addon.add,
        11 => &mut addon.delete,
        12 => &mut addon.test,
        13 => &mut addon.id,
        14 => &mut addon.id_pos,
        _ => &mut addon.id_seek_range,
    }
}

/// A name not yet in `list`, from `base` (upstream adds a number).
fn free_name(list: &MultiArcList, base: &str) -> String {
    let taken = |name: &str| {
        list.addons
            .iter()
            .any(|a| a.name.eq_ignore_ascii_case(name))
    };
    if !taken(base) {
        return base.to_owned();
    }
    (2..)
        .map(|n| format!("{base} ({n})"))
        .find(|name| !taken(name))
        .unwrap_or_default()
}

impl ArchiversPage {
    pub fn new(list: MultiArcList, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let fields = FIELDS
            .iter()
            .map(|(_, hint)| cx.new(|cx| InputState::new(window, cx).placeholder(*hint)))
            .collect();
        let format = cx.new(|cx| {
            // Column positions matter: one line per format, never wrapped.
            TextareaState::new(window, cx)
                .soft_wrap(false)
                .placeholder("yyyy tt dd hh mm ss aaaaa zzzzz n+")
        });
        let mut page = Self {
            list,
            selected: None,
            fields,
            format,
            message: None,
        };
        let first = (!page.list.addons.is_empty()).then_some(0);
        page.show(first, window, cx);
        page
    }

    /// The list with what the fields hold now; an error names a field that
    /// is wrong.
    pub fn value(&mut self, cx: &mut Context<Self>) -> Result<MultiArcList, String> {
        self.store(cx);
        for addon in &self.list.addons {
            if addon.name.trim().is_empty() {
                return Err(tr("Archivers: every archiver needs a name").into());
            }
            if addon.name.contains(['[', ']']) {
                return Err(trf!(
                    "Archivers: {} — a name cannot hold [ or ]",
                    addon.name
                ));
            }
        }
        let mut names: Vec<String> = self
            .list
            .addons
            .iter()
            .map(|a| a.name.to_lowercase())
            .collect();
        names.sort();
        if let Some(pair) = names.windows(2).find(|p| p[0] == p[1]) {
            return Err(trf!("Archivers: two archivers are called {}", pair[0]));
        }
        let mut list = self.list.clone();
        list.first_time = false;
        Ok(list)
    }

    /// Copies the fields into the chosen addon.
    fn store(&mut self, cx: &mut Context<Self>) {
        let Some(addon) = self.selected.and_then(|i| self.list.addons.get_mut(i)) else {
            return;
        };
        for (i, input) in self.fields.iter().enumerate() {
            *field_mut(addon, i) = input.read(cx).value().trim().to_owned();
        }
        addon.format = self
            .format
            .read(cx)
            .value()
            .lines()
            .map(str::trim_end)
            .filter(|line| !line.trim().is_empty())
            .map(str::to_owned)
            .collect();
    }

    /// Shows addon `index` in the fields.
    fn show(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = index.filter(|&i| i < self.list.addons.len());
        let addon = self
            .selected
            .and_then(|i| self.list.addons.get(i))
            .cloned()
            .unwrap_or_default();
        for (i, input) in self.fields.iter().enumerate() {
            let text = field(&addon, i).to_owned();
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        let format = addon.format.join("\n");
        self.format
            .update(cx, |input, cx| input.set_value(format, window, cx));
        cx.notify();
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.store(cx);
        self.show(Some(index), window, cx);
    }

    fn add(&mut self, copy: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.store(cx);
        let mut addon = match (copy, self.selected) {
            (true, Some(i)) => self.list.addons[i].clone(),
            _ => MultiArcAddon {
                format: Vec::new(),
                ..MultiArcAddon::default()
            },
        };
        addon.name = free_name(&self.list, if copy { &addon.name } else { tr("New") });
        let at = self.selected.map_or(self.list.addons.len(), |i| i + 1);
        self.list.addons.insert(at, addon);
        self.show(Some(at), window, cx);
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.selected else { return };
        self.list.addons.remove(i);
        let next = (!self.list.addons.is_empty()).then(|| i.min(self.list.addons.len() - 1));
        self.show(next, window, cx);
    }

    /// Moves the chosen addon up or down: the first that fits a file wins.
    fn shift(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.selected else { return };
        let j = if up { i.checked_sub(1) } else { Some(i + 1) };
        let Some(j) = j.filter(|&j| j < self.list.addons.len()) else {
            return;
        };
        self.store(cx);
        self.list.addons.swap(i, j);
        self.show(Some(j), window, cx);
    }

    /// Upstream's "Auto Configure": on for every archiver whose program is
    /// found, off for the others.
    fn auto_configure(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.store(cx);
        self.list.auto_configure();
        let on = self.list.addons.iter().filter(|a| a.enabled).count();
        self.message = Some(format!(
            "{on} of {} archivers found and switched on",
            self.list.addons.len()
        ));
        self.show(self.selected, window, cx);
    }

    fn enable_all(&mut self, enabled: bool, cx: &mut Context<Self>) {
        for addon in &mut self.list.addons {
            addon.enabled = enabled;
        }
        cx.notify();
    }

    fn selected_mut(&mut self) -> Option<&mut MultiArcAddon> {
        self.selected.and_then(|i| self.list.addons.get_mut(i))
    }

    /// A check box of the chosen addon.
    fn check(
        &self,
        id: &'static str,
        label: &'static str,
        get: impl Fn(&MultiArcAddon) -> bool,
        flip: impl Fn(&mut MultiArcAddon) + 'static,
        cx: &mut Context<Self>,
    ) -> Checkbox {
        let addon = self.selected.and_then(|i| self.list.addons.get(i));
        Checkbox::new(id)
            .label(label)
            .checked(addon.is_some_and(&get))
            .disabled(addon.is_none())
            .on_click(cx.listener(move |this, _: &bool, _, cx| {
                if let Some(addon) = this.selected_mut() {
                    flip(addon);
                    cx.notify();
                }
            }))
    }
}

impl Render for ArchiversPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let count = self.list.addons.len();
        let list = uniform_list(
            "archivers",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                let theme = cx.theme().clone();
                range
                    .filter_map(|index| {
                        let addon = this.list.addons.get(index)?;
                        let current = this.selected == Some(index);
                        let name: SharedString = if addon.enabled {
                            addon.name.clone().into()
                        } else {
                            format!("{} (off)", addon.name).into()
                        };
                        Some(
                            div()
                                .id(index)
                                .h(px(22.0))
                                .w_full()
                                .px_2()
                                .flex()
                                .items_center()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .when(current, |d| {
                                    d.bg(theme.list_active).text_color(theme.foreground)
                                })
                                .when(!addon.enabled && !current, |d| {
                                    d.text_color(theme.muted_foreground)
                                })
                                .child(name)
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.select(index, window, cx)
                                })),
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .h(px(380.0))
        .w_full();
        let small =
            |id: &'static str, label: &'static str| button(&theme, id.into(), label.into(), false);
        let buttons =
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap_1()
                .child(small("archiver-add", tr("Add")).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.add(false, window, cx)),
                ))
                .child(small("archiver-copy", tr("Copy")).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.add(true, window, cx)),
                ))
                .child(small("archiver-delete", tr("Delete")).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.delete(window, cx)),
                ))
                .child(small("archiver-up", tr("Up")).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.shift(true, window, cx)),
                ))
                .child(small("archiver-down", tr("Down")).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.shift(false, window, cx)),
                ));
        let left = div()
            .w(px(190.0))
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .border_1()
                    .border_color(theme.border)
                    .rounded_md()
                    .child(list),
            )
            .child(buttons)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        small("archiver-auto", tr("Auto configure")).on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| this.auto_configure(window, cx),
                        )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_1()
                            .child(small("archiver-all-on", tr("Enable all")).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.enable_all(true, cx)
                                }),
                            ))
                            .child(small("archiver-all-off", tr("Disable all")).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.enable_all(false, cx)
                                }),
                            )),
                    ),
            );
        let row = |i: usize| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(div().w(px(150.0)).flex_none().child(tr(FIELDS[i].0)))
                .child(div().flex_1().child(Input::new(&self.fields[i])))
        };
        let mode = |bit: i32| move |a: &MultiArcAddon| a.form_mode & bit != 0;
        let toggle = |bit: i32| move |a: &mut MultiArcAddon| a.form_mode ^= bit;
        let none = self.selected.is_none();
        let right = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .when(none, |d| {
                d.child(
                    div()
                        .text_color(theme.muted_foreground)
                        .child(tr("No archiver chosen: Add makes one.")),
                )
            })
            .child(self.check(
                "archiver-enabled",
                tr("Enabled"),
                |a| a.enabled,
                |a| a.enabled = !a.enabled,
                cx,
            ))
            .children((0..5).map(row))
            .child(self.check(
                "archiver-hide",
                tr("Show as normal files (open with Ctrl+PgDn only)"),
                |a| a.flags.hide,
                |a| a.flags.hide = !a.flags.hide,
                cx,
            ))
            .children((5..8).map(row))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(div().w(px(150.0)).flex_none().child(tr("Listing format")))
                    .child(
                        div().flex_1().child(
                            Textarea::new(&self.format)
                                .h(px(90.0))
                                .font_family(theme.mono_font_family.clone()),
                        ),
                    ),
            )
            .children((8..13).map(row))
            .child(
                div()
                    .pt_1()
                    .text_color(theme.muted_foreground)
                    .child(tr("Recognising archives by their contents (Ctrl+PgDn):")),
            )
            .children((13..16).map(row))
            .child(div().pt_1().child(tr("Format parsing mode:")))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap_3()
                    .child(self.check(
                        "archiver-unix-path",
                        tr("Unix path delimiter /"),
                        mode(form_mode::UNIX_PATH),
                        toggle(form_mode::UNIX_PATH),
                        cx,
                    ))
                    .child(self.check(
                        "archiver-win-path",
                        tr("Windows path delimiter \\"),
                        mode(form_mode::WIN_PATH),
                        toggle(form_mode::WIN_PATH),
                        cx,
                    ))
                    .child(self.check(
                        "archiver-unix-attr",
                        tr("Unix file attributes"),
                        mode(form_mode::UNIX_ATTR),
                        toggle(form_mode::UNIX_ATTR),
                        cx,
                    ))
                    .child(self.check(
                        "archiver-win-attr",
                        tr("Windows file attributes"),
                        mode(form_mode::WIN_ATTR),
                        toggle(form_mode::WIN_ATTR),
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap_3()
                    .child(self.check(
                        "archiver-name-list",
                        tr("Use archive name without extension as list"),
                        |a| a.flags.file_name_list,
                        |a| a.flags.file_name_list = !a.flags.file_name_list,
                        cx,
                    ))
                    .child(self.check(
                        "archiver-output",
                        tr("Log console output"),
                        |a| a.output,
                        |a| a.output = !a.output,
                        cx,
                    ))
                    .child(self.check(
                        "archiver-debug",
                        tr("Debug mode (keeps list files)"),
                        |a| a.debug,
                        |a| a.debug = !a.debug,
                        cx,
                    )),
            );
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_color(theme.muted_foreground).child(tr(
                "Programs that open and pack archives our own code and the \
                 plugins do not handle. Our own readers come first, then \
                 the plugins, then these, in this order. Variables: %P \
                 program, %AQ archive, %LQU list file, %F one file, %R \
                 folder in the archive, %E exit code limit.",
            )))
            .child(div().flex().flex_row().gap_3().child(left).child(right))
            .when_some(self.message.clone(), |d, message| {
                d.child(div().text_color(theme.muted_foreground).child(message))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_round_trip() {
        let mut addon = MultiArcAddon::default();
        for i in 0..FIELDS.len() {
            *field_mut(&mut addon, i) = format!("f{i}");
        }
        for i in 0..FIELDS.len() {
            assert_eq!(field(&addon, i), format!("f{i}"));
        }
    }

    #[test]
    fn free_names() {
        let list = MultiArcList::defaults();
        assert_eq!(free_name(&list, "7z"), "7z (2)");
        assert_eq!(free_name(&list, "Mine"), "Mine");
    }
}
