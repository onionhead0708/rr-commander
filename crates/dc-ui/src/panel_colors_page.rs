// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Options ▸ Colors ▸ File panels (ADR-000122; upstream
//! `TfrmOptionsFilePanelsColors`,
//! `doublecmd/src/frames/foptionsfilepanelscolors.pas`).

use dc_config::{Color, PanelColors, Style, panel_colors::FIELDS};
use gpui::{
    AppContext as _, ClickEvent, Context, Entity, Render, SharedString, Subscription, Window, div,
    prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _,
    checkbox::Checkbox,
    color_picker::{ColorPickerState, ColorSelect},
    input::{Input, InputState},
    radio::RadioGroup,
};

use crate::{
    dialog::button,
    i18n::tr,
    panel_colors::{Look, RowState, fixed, to_setting},
};

/// In the order of the buttons.
const STYLES: [Style; 3] = [Style::System, Style::Light, Style::Dark];

/// The page.
pub struct PanelColorsPage {
    colors: PanelColors,
    /// For the light theme and the dark one, in the order of [`FIELDS`].
    pickers: [Vec<Entity<ColorPickerState>>; 2],
    brightness: Entity<InputState>,
    _changes: Vec<Subscription>,
}

impl PanelColorsPage {
    pub fn new(colors: PanelColors, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut changes = Vec::new();
        let mut palettes = [colors.light, colors.dark];
        let pickers = [0, 1].map(|theme| {
            FIELDS
                .iter()
                .map(|(_, field)| {
                    let color = fixed(*field(&mut palettes[theme]));
                    let picker = cx.new(|cx| {
                        let state = ColorPickerState::new(window, cx);
                        match color {
                            Some(color) => state.default_value(color),
                            None => state,
                        }
                    });
                    changes.push(cx.observe(&picker, |_, _, cx| cx.notify()));
                    picker
                })
                .collect()
        });
        let brightness = cx.new(|cx| {
            InputState::new(window, cx).default_value(colors.inactive_brightness.to_string())
        });
        changes.push(cx.observe(&brightness, |_, _, cx| cx.notify()));
        Self {
            colors,
            pickers,
            brightness,
            _changes: changes,
        }
    }

    /// What the page holds now, or what is wrong.
    pub fn value(&self, cx: &gpui::App) -> Result<PanelColors, String> {
        let mut colors = self.shown(cx);
        colors.inactive_brightness = self
            .brightness(cx)
            .ok_or_else(|| tr("File panels: the brightness is a number from 0 to 100"))?;
        Ok(colors)
    }

    fn brightness(&self, cx: &gpui::App) -> Option<u8> {
        let text = self.brightness.read(cx).value();
        text.trim().parse().ok().filter(|percent| *percent <= 100)
    }

    fn shown(&self, cx: &gpui::App) -> PanelColors {
        let mut colors = self.colors.clone();
        for (palette, pickers) in [&mut colors.light, &mut colors.dark]
            .into_iter()
            .zip(&self.pickers)
        {
            for ((_, field), picker) in FIELDS.iter().zip(pickers) {
                *field(palette) = picker.read(cx).value().map_or(Color::Default, to_setting);
            }
        }
        if let Some(percent) = self.brightness(cx) {
            colors.inactive_brightness = percent;
        }
        colors
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.colors = PanelColors::default();
        for picker in self.pickers.iter().flatten() {
            picker.update(cx, |picker, cx| picker.clear_value(window, cx));
        }
        self.brightness
            .update(cx, |input, cx| input.set_value("100", window, cx));
        cx.notify();
    }

    /// Two small panels in the colours chosen, for the theme now in use.
    fn preview(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let look = Look::new(&self.shown(cx), &theme);
        let rows = [
            ("documents", false, false),
            ("selected.txt", true, false),
            ("cursor.txt", false, true),
            ("letter.odt", false, false),
            ("selected.png", true, false),
        ];
        let panel = |active: bool| {
            let (path, path_text) = look.path(active);
            div()
                .flex_1()
                .border_1()
                .border_color(theme.border)
                .bg(look.background(active))
                .child(
                    div()
                        .px_2()
                        .bg(path.unwrap_or(crate::style::path(active, &theme)))
                        .text_color(path_text.unwrap_or(theme.foreground))
                        .child(match active {
                            true => tr("Active panel"),
                            false => tr("Other panel"),
                        }),
                )
                .children(
                    rows.iter()
                        .enumerate()
                        .map(|(i, &(name, selected, cursor))| {
                            let row = look.row(RowState {
                                cursor,
                                selected,
                                active,
                                odd: i % 2 == 1,
                                color: None,
                            });
                            div()
                                .px_2()
                                .border_1()
                                .border_color(row.border.unwrap_or(gpui::transparent_black()))
                                .when_some(row.background, |line, color| line.bg(color))
                                .text_color(row.text)
                                .child(name)
                        }),
                )
        };
        div()
            .flex()
            .flex_row()
            .gap_2()
            .child(panel(true))
            .child(panel(false))
    }

    fn check(
        &self,
        id: &'static str,
        text: &'static str,
        on: bool,
        flip: fn(&mut PanelColors),
        cx: &mut Context<Self>,
    ) -> Checkbox {
        Checkbox::new(id)
            .label(text)
            .checked(on)
            .on_click(cx.listener(move |this, _: &bool, _, cx| {
                flip(&mut this.colors);
                cx.notify();
            }))
    }
}

impl Render for PanelColorsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let title = |text: &'static str| {
            div()
                .w(px(170.0))
                .flex_none()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(text)
        };
        let mut table = div().flex().flex_col().gap_1().child(
            div()
                .flex()
                .flex_row()
                .gap_2()
                .child(div().flex_1())
                .child(title(tr("Light theme")))
                .child(title(tr("Dark theme"))),
        );
        for (row, (label, _)) in FIELDS.iter().enumerate() {
            let mut line = div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(div().flex_1().child(tr(label)));
            for pickers in &self.pickers {
                let picker = &pickers[row];
                let set = picker.read(cx).value().is_some();
                let clear = picker.clone();
                let id: SharedString = format!("clear-{}", picker.entity_id()).into();
                line = line.child(
                    div()
                        .w(px(170.0))
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .child(ColorSelect::new(picker).placeholder(tr("The theme's"))),
                        )
                        .child(div().w(px(22.0)).flex_none().when(set, |place| {
                            place.child(button(&theme, id, "×".into(), false).px_1().on_click(
                                cx.listener(move |_, _: &ClickEvent, window, cx| {
                                    clear.update(cx, |picker, cx| picker.clear_value(window, cx));
                                    cx.notify();
                                }),
                            ))
                        })),
                );
            }
            table = table.child(line);
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_4()
                    .child(tr("Style of the program:"))
                    .child(
                        RadioGroup::horizontal("colors-style")
                            .children([tr("As the system"), tr("Light"), tr("Dark")])
                            .selected_index(STYLES.iter().position(|s| *s == self.colors.style))
                            .on_click(cx.listener(|this, at: &usize, _, cx| {
                                this.colors.style = STYLES[*at];
                                cx.notify();
                            })),
                    ),
            )
            .child(self.preview(cx))
            .child(table)
            .child(self.check(
                "colors-frame",
                tr("The cursor is a frame, not a bar"),
                self.colors.frame_cursor,
                |c| c.frame_cursor = !c.frame_cursor,
                cx,
            ))
            .child(self.check(
                "colors-inverted",
                tr("Selected files have the colour behind them"),
                self.colors.inverted_selection,
                |c| c.inverted_selection = !c.inverted_selection,
                cx,
            ))
            .child(self.check(
                "colors-types",
                tr("Use the colours of the file types"),
                self.colors.file_type_colors,
                |c| c.file_type_colors = !c.file_type_colors,
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(tr("Brightness of the other panel (0 to 100):"))
                    .child(div().w(px(70.0)).child(Input::new(&self.brightness))),
            )
            .child(
                div().flex().flex_row().child(
                    button(
                        &theme,
                        "colors-reset".into(),
                        tr("Back to the theme's colours").into(),
                        false,
                    )
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.reset(window, cx)),
                    ),
                ),
            )
    }
}
