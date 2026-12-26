// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The colours of the file panels (ADR-000122; upstream `TFilePanelColors`
//! and `TPathColors` of `doublecmd/src/ucolors.pas`, and the switches of its
//! Colors page).

use serde::{Deserialize, Serialize};

use crate::Color;

/// Light or dark (upstream `gAppMode`, `rsDarkModeOptions`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Style {
    /// As the desktop.
    #[default]
    System,
    Light,
    Dark,
}

/// `[panel-colors]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct PanelColors {
    /// Of the whole program.
    pub style: Style,
    /// Under the light theme.
    pub light: PanelPalette,
    /// Under the dark one.
    pub dark: PanelPalette,
    /// The cursor is a frame, not a bar (`UseFrameCursor`).
    pub frame_cursor: bool,
    /// Selected files have the colour behind them, not in their letters
    /// (`UseInvertedSelection`).
    pub inverted_selection: bool,
    /// File types have their colours (`AllowOverColor`).
    pub file_type_colors: bool,
    /// Brightness of the other panel in percent
    /// (`InactivePanelBrightness`).
    pub inactive_brightness: u8,
}

impl Default for PanelColors {
    fn default() -> Self {
        Self {
            style: Style::System,
            light: PanelPalette::default(),
            dark: PanelPalette::default(),
            frame_cursor: false,
            inverted_selection: false,
            file_type_colors: true,
            inactive_brightness: 100,
        }
    }
}

/// The colours; `default` is what the theme has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct PanelPalette {
    pub text: Color,
    pub background: Color,
    /// Of every other row; `default`: like the rest.
    pub background2: Color,
    /// Selected files.
    pub mark: Color,
    pub cursor: Color,
    pub cursor_text: Color,
    /// The line around the cursor; `default`: like the cursor.
    pub cursor_border: Color,
    /// In the other panel; `default`: a frame.
    pub inactive_cursor: Color,
    /// `default`: like `mark`.
    pub inactive_mark: Color,
    pub path: Color,
    pub path_text: Color,
    pub inactive_path: Color,
    pub inactive_path_text: Color,
}

impl Default for PanelPalette {
    fn default() -> Self {
        let color = Color::Default;
        Self {
            text: color,
            background: color,
            background2: color,
            mark: color,
            cursor: color,
            cursor_text: color,
            cursor_border: color,
            inactive_cursor: color,
            inactive_mark: color,
            path: color,
            path_text: color,
            inactive_path: color,
            inactive_path_text: color,
        }
    }
}

/// One colour of a palette, for editing.
pub type PaletteField = fn(&mut PanelPalette) -> &mut Color;

/// The palette's colours in the order of the Options page, with captions.
pub const FIELDS: [(&str, PaletteField); 13] = [
    ("Text", |p| &mut p.text),
    ("Background", |p| &mut p.background),
    ("Background of every other row", |p| &mut p.background2),
    ("Selected files", |p| &mut p.mark),
    ("Cursor", |p| &mut p.cursor),
    ("Text under the cursor", |p| &mut p.cursor_text),
    ("Line around the cursor", |p| &mut p.cursor_border),
    ("Cursor in the other panel", |p| &mut p.inactive_cursor),
    ("Selected files in the other panel", |p| {
        &mut p.inactive_mark
    }),
    ("Path bar", |p| &mut p.path),
    ("Text of the path bar", |p| &mut p.path_text),
    ("Path bar of the other panel", |p| &mut p.inactive_path),
    ("Text of that path bar", |p| &mut p.inactive_path_text),
];
