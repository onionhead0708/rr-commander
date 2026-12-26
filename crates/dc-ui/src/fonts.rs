// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The fonts of the places dblcmdr has (upstream `gFonts`, `TDCFont`, set on
//! the Fonts page of the Options window). A size of 0 or an empty name keeps
//! the place's own default, which is what dblcmdr drew before fonts could be
//! set.

use gpui::{App, FontStyle, FontWeight, Pixels, SharedString, Styled, px};

use crate::config::Config;
use crate::i18n::tr;

/// The places with a font of their own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The file panels (upstream `dcfMain`).
    Main,
    /// The path bar and the command line (upstream `dcfPathEdit`).
    PathEdit,
    /// The function key buttons (upstream `dcfFunctionButtons`).
    FunctionButtons,
    /// The status bar under each panel (upstream `dcfStatusBar`).
    StatusBar,
    /// Find Files results (upstream `dcfSearchResults`).
    SearchResults,
    /// Popup menus such as the hotlist (upstream `dcfTreeViewMenu`).
    TreeViewMenu,
}

impl Place {
    /// All places, in the order of the Fonts page.
    pub const ALL: [Place; 6] = [
        Place::Main,
        Place::PathEdit,
        Place::FunctionButtons,
        Place::StatusBar,
        Place::SearchResults,
        Place::TreeViewMenu,
    ];

    /// The place's name on the Fonts page (upstream `rsFontUsage*`).
    pub fn label(self) -> &'static str {
        match self {
            Place::Main => tr("Main font"),
            Place::PathEdit => tr("Path"),
            Place::FunctionButtons => tr("Function buttons"),
            Place::StatusBar => tr("Status bar"),
            Place::SearchResults => tr("Search results"),
            Place::TreeViewMenu => tr("Tree view menu"),
        }
    }

    /// The size drawn when the setting says 0, in points: 13 px, as before
    /// fonts could be set.
    pub fn default_points(self) -> f32 {
        9.75
    }

    /// The setting of this place.
    pub fn setting(self, fonts: &dc_config::Fonts) -> &dc_config::Font {
        match self {
            Place::Main => &fonts.main,
            Place::PathEdit => &fonts.path_edit,
            Place::FunctionButtons => &fonts.function_buttons,
            Place::StatusBar => &fonts.status_bar,
            Place::SearchResults => &fonts.search_results,
            Place::TreeViewMenu => &fonts.tree_view_menu,
        }
    }

    /// The setting of this place, to change.
    pub fn setting_mut(self, fonts: &mut dc_config::Fonts) -> &mut dc_config::Font {
        match self {
            Place::Main => &mut fonts.main,
            Place::PathEdit => &mut fonts.path_edit,
            Place::FunctionButtons => &mut fonts.function_buttons,
            Place::StatusBar => &mut fonts.status_bar,
            Place::SearchResults => &mut fonts.search_results,
            Place::TreeViewMenu => &mut fonts.tree_view_menu,
        }
    }
}

/// A font as it is drawn.
#[derive(Clone, Debug, PartialEq)]
pub struct UiFont {
    /// None: the inherited (system) font.
    pub family: Option<SharedString>,
    /// The text size.
    pub size: Pixels,
    /// Bold.
    pub bold: bool,
    /// Italic.
    pub italic: bool,
}

impl UiFont {
    /// What `setting` draws at `place`.
    pub fn new(setting: &dc_config::Font, place: Place) -> Self {
        let points = if setting.size > 0.0 {
            setting.size
        } else {
            place.default_points()
        };
        Self {
            family: (!setting.name.trim().is_empty())
                .then(|| SharedString::from(setting.name.trim().to_owned())),
            size: px(points_to_px(points)),
            bold: setting.bold,
            italic: setting.italic,
        }
    }

    /// Sets this font on `element`.
    pub fn apply<E: Styled>(&self, element: E) -> E {
        let element = element.text_size(self.size);
        let element = match &self.family {
            Some(family) => element.font_family(family.clone()),
            None => element,
        };
        let element = if self.bold {
            element.font_weight(FontWeight::BOLD)
        } else {
            element
        };
        if self.italic {
            let mut element = element;
            element.text_style().font_style = Some(FontStyle::Italic);
            element
        } else {
            element
        }
    }

    /// The height of a list row in this font: as before (20 px) at the
    /// default size, growing with the text.
    pub fn row_height(&self) -> f32 {
        (f32::from(self.size) * 1.54).round().max(16.0)
    }
}

/// Points to logical pixels (96 per inch, as upstream's sizes are meant).
pub fn points_to_px(points: f32) -> f32 {
    (points * 4.0 / 3.0).round()
}

/// The font of `place` in the current settings.
pub fn font(place: Place, cx: &App) -> UiFont {
    UiFont::new(place.setting(&Config::get(cx).settings.fonts), place)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_draw_as_before() {
        let font = UiFont::new(&dc_config::Font::default(), Place::Main);
        assert_eq!(font.size, px(13.0));
        assert_eq!(font.row_height(), 20.0);
        assert_eq!(font.family, None);
        assert!(!font.bold && !font.italic);
    }

    #[test]
    fn points_become_pixels() {
        let setting = dc_config::Font {
            name: " DejaVu Sans ".into(),
            size: 12.0,
            bold: true,
            italic: false,
        };
        let font = UiFont::new(&setting, Place::Main);
        assert_eq!(font.size, px(16.0));
        assert_eq!(font.family.as_deref(), Some("DejaVu Sans"));
        assert_eq!(font.row_height(), 25.0);
        assert!(font.bold);
    }

    #[test]
    fn tiny_fonts_keep_a_usable_row() {
        let setting = dc_config::Font {
            size: 5.0,
            ..Default::default()
        };
        assert_eq!(UiFont::new(&setting, Place::Main).row_height(), 16.0);
    }
}
