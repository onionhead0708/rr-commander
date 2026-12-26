// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What the rows of a panel and its path bar look like (ADR-000122;
//! upstream `PrepareColors`,
//! `doublecmd/src/fileviews/ucolumnsfileview.pas`).

use dc_config::{Color, PanelColors, PanelPalette};
use gpui::{Hsla, Rgba};
use gpui_component::Theme;

/// A fixed colour; `None` for the theme's.
pub(crate) fn fixed(color: Color) -> Option<Hsla> {
    match color {
        Color::Rgb(r, g, b) => Some(gpui::rgb(u32::from_be_bytes([0, r, g, b])).into()),
        _ => None,
    }
}

/// The nearest colour that settings can hold.
pub(crate) fn to_setting(color: Hsla) -> Color {
    let Rgba { r, g, b, .. } = color.into();
    let byte = |part: f32| (part.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color::Rgb(byte(r), byte(g), byte(b))
}

/// `color` at `percent` of its brightness (`ModColor`).
fn dimmed(color: Hsla, percent: u8) -> Hsla {
    let part = f32::from(percent.min(100)) / 100.0;
    let mut color: Rgba = color.into();
    color.r *= part;
    color.g *= part;
    color.b *= part;
    color.into()
}

/// The colours of the settings over those of the theme.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Look {
    palette: PanelPalette,
    frame_cursor: bool,
    inverted: bool,
    pub(crate) file_type_colors: bool,
    brightness: u8,
    foreground: Hsla,
    background: Hsla,
    accent: Hsla,
    muted: Hsla,
    mark: Hsla,
}

/// How one row stands.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RowState {
    pub cursor: bool,
    pub selected: bool,
    /// In the active panel.
    pub active: bool,
    /// Every other row.
    pub odd: bool,
    /// By its type.
    pub color: Option<Hsla>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RowLook {
    pub text: Hsla,
    /// `None`: the panel's.
    pub background: Option<Hsla>,
    pub border: Option<Hsla>,
}

impl Look {
    pub(crate) fn new(colors: &PanelColors, theme: &Theme) -> Self {
        let dark = theme.is_dark();
        Self {
            palette: if dark { colors.dark } else { colors.light },
            frame_cursor: colors.frame_cursor,
            inverted: colors.inverted_selection,
            file_type_colors: colors.file_type_colors,
            brightness: colors.inactive_brightness,
            foreground: theme.foreground,
            background: theme.colors.list,
            accent: theme.list_active_border,
            muted: theme.muted_foreground,
            mark: gpui::rgb(if dark { 0xff6060 } else { 0xd00000 }).into(),
        }
    }

    fn dim(&self, color: Hsla, active: bool) -> Hsla {
        match active || self.brightness >= 100 {
            true => color,
            false => dimmed(color, self.brightness),
        }
    }

    /// Behind the files.
    pub(crate) fn background(&self, active: bool) -> Hsla {
        let color = fixed(self.palette.background).unwrap_or(self.background);
        self.dim(color, active)
    }

    pub(crate) fn row(&self, row: RowState) -> RowLook {
        let p = &self.palette;
        let mark = match row.active {
            true => None,
            false => fixed(p.inactive_mark),
        };
        let mark = mark.or(fixed(p.mark)).unwrap_or(self.mark);
        let own = row.color.filter(|_| self.file_type_colors);
        let plain = own.or(fixed(p.text)).unwrap_or(self.foreground);
        let stripe = fixed(p.background2)
            .filter(|_| row.odd)
            .map(|color| self.dim(color, row.active));
        let bar = match (row.cursor && !self.frame_cursor, row.active) {
            (false, _) => None,
            // Without a colour of its own the stripe shines through.
            (true, true) => Some(fixed(p.cursor).unwrap_or(self.accent.opacity(0.35))),
            (true, false) => fixed(p.inactive_cursor).map(|color| self.dim(color, false)),
        };
        let border = match (row.cursor, row.active) {
            (false, _) => None,
            (true, true) => Some(
                fixed(p.cursor_border)
                    .or(fixed(p.cursor))
                    .unwrap_or(self.accent),
            ),
            (true, false) => Some(fixed(p.inactive_cursor).unwrap_or(self.muted.opacity(0.6))),
        };
        let (text, background) = match (row.selected, bar) {
            // The bar keeps its colour, or the cursor would not be seen among
            // selected files.
            (true, Some(bar)) => (mark, Some(bar)),
            (true, None) if self.inverted => (
                fixed(p.background).unwrap_or(self.background),
                Some(self.dim(mark, row.active)),
            ),
            (true, None) => (mark, stripe),
            (false, Some(bar)) if row.active => (fixed(p.cursor_text).unwrap_or(plain), Some(bar)),
            (false, bar) => (plain, bar.or(stripe)),
        };
        RowLook {
            text,
            background,
            border,
        }
    }

    /// Background and text of the path bar, where they are set.
    pub(crate) fn path(&self, active: bool) -> (Option<Hsla>, Option<Hsla>) {
        let p = &self.palette;
        match active {
            true => (fixed(p.path), fixed(p.path_text)),
            false => (fixed(p.inactive_path), fixed(p.inactive_path_text)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Color = Color::Rgb(255, 0, 0);
    const BLUE: Color = Color::Rgb(0, 0, 255);
    const GRAY: Color = Color::Rgb(200, 200, 200);

    fn look(change: impl FnOnce(&mut Look)) -> Look {
        let gray = |l| gpui::hsla(0.0, 0.0, l, 1.0);
        let mut look = Look {
            palette: PanelPalette::default(),
            frame_cursor: false,
            inverted: false,
            file_type_colors: true,
            brightness: 100,
            foreground: gray(0.1),
            background: gray(1.0),
            accent: gray(0.5),
            muted: gray(0.7),
            mark: gray(0.3),
        };
        change(&mut look);
        look
    }

    fn state(change: impl FnOnce(&mut RowState)) -> RowState {
        let mut row = RowState {
            active: true,
            ..RowState::default()
        };
        change(&mut row);
        row
    }

    #[test]
    fn nothing_set_is_the_theme() {
        let l = look(|_| {});
        let plain = l.row(state(|_| {}));
        assert_eq!((plain.text, plain.background), (l.foreground, None));
        assert_eq!(plain.border, None);
        assert_eq!(l.row(state(|r| r.odd = true)).background, None);
        assert_eq!(l.row(state(|r| r.selected = true)).text, l.mark);
        let cursor = l.row(state(|r| r.cursor = true));
        assert_eq!(cursor.background, Some(l.accent.opacity(0.35)));
        assert_eq!((cursor.text, cursor.border), (l.foreground, Some(l.accent)));
        // Only a frame in the other panel.
        let other = l.row(state(|r| (r.cursor, r.active) = (true, false)));
        assert_eq!(other.background, None);
        assert!(other.border.is_some());
        assert_eq!(l.path(true), (None, None));
    }

    #[test]
    fn colours_that_are_set() {
        let l = look(|l| {
            l.palette.background2 = GRAY;
            l.palette.mark = RED;
            l.palette.cursor = BLUE;
            l.palette.cursor_text = GRAY;
        });
        let green = gpui::hsla(0.3, 1.0, 0.4, 1.0);
        let own = Some(green);
        assert_eq!(l.row(state(|r| r.odd = true)).background, fixed(GRAY));
        assert_eq!(l.row(state(|r| r.color = own)).text, green);
        // The cursor's text goes before the file type, the mark before both.
        let cursor = l.row(state(|r| (r.cursor, r.color) = (true, own)));
        assert_eq!(Some(cursor.text), fixed(GRAY));
        assert_eq!(
            (cursor.background, cursor.border),
            (fixed(BLUE), fixed(BLUE))
        );
        let both = l.row(state(|r| (r.cursor, r.selected) = (true, true)));
        assert_eq!(
            (Some(both.text), both.background),
            (fixed(RED), fixed(BLUE))
        );
        // Without its own colour the other panel's mark is the same.
        let other = l.row(state(|r| (r.selected, r.active) = (true, false)));
        assert_eq!(Some(other.text), fixed(RED));
    }

    #[test]
    fn switches() {
        let l = look(|l| {
            l.inverted = true;
            l.frame_cursor = true;
            l.file_type_colors = false;
            l.brightness = 50;
            l.palette.mark = RED;
        });
        let selected = l.row(state(|r| (r.selected, r.cursor) = (true, true)));
        assert_eq!(selected.background, fixed(RED));
        assert_eq!(selected.text, l.background);
        assert_eq!(selected.border, Some(l.accent));
        let own = l.row(state(|r| r.color = fixed(BLUE)));
        assert_eq!(own.text, l.foreground);
        assert_eq!(to_setting(l.background(true)), Color::Rgb(255, 255, 255));
        assert_eq!(to_setting(l.background(false)), Color::Rgb(128, 128, 128));
    }

    #[test]
    fn settings_round_trip() {
        for color in [
            RED,
            BLUE,
            GRAY,
            Color::Rgb(1, 2, 3),
            Color::Rgb(17, 99, 250),
        ] {
            assert_eq!(to_setting(fixed(color).unwrap()), color);
        }
        assert_eq!(fixed(Color::System(5)), None);
    }
}
