// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! How a file panel shows its files: the view modes and the options of the
//! brief and thumbnails views (upstream `gBriefView*`, `gThumb*`,
//! `doublecmd/src/uglobs.pas`).

use serde::{Deserialize, Serialize};

/// A panel's view mode (upstream the class of its `TFileView`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PanelView {
    /// One file per row with columns (`TColumnsFileView`).
    #[default]
    Columns,
    /// Names only, in columns scrolled sideways (`TBriefFileView`).
    Brief,
    /// Pictures of the files in a grid (`TThumbFileView`).
    Thumbnails,
}

impl PanelView {
    /// From the `Type` upstream saves with a tab; unknown types are
    /// columns.
    pub fn from_upstream(name: &str) -> Self {
        match name {
            "brief" => Self::Brief,
            "thumbnails" => Self::Thumbnails,
            _ => Self::Columns,
        }
    }

    /// The `Type` upstream saves.
    pub fn upstream_name(self) -> &'static str {
        match self {
            Self::Columns => "columns",
            Self::Brief => "brief",
            Self::Thumbnails => "thumbnails",
        }
    }

    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// How wide the brief view's columns are (upstream `TBriefViewMode`, in
/// its order).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BriefWidth {
    /// [`BriefView::fixed_width`] pixels.
    FixedWidth,
    /// [`BriefView::fixed_count`] columns fill the panel.
    FixedCount,
    /// As wide as the longest name.
    #[default]
    Auto,
}

impl BriefWidth {
    /// From upstream's ordinal.
    pub fn from_upstream(n: i64) -> Option<Self> {
        Some(match n {
            0 => Self::FixedWidth,
            1 => Self::FixedCount,
            2 => Self::Auto,
            _ => return None,
        })
    }
}

/// Options of the brief view (upstream `FilesViews/BriefView`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct BriefView {
    /// How wide the columns are.
    pub columns: BriefWidth,
    /// Column width in logical pixels.
    pub fixed_width: u32,
    /// Number of columns.
    pub fixed_count: u32,
    /// Extensions at the right edge of the column.
    pub align_extensions: bool,
}

impl Default for BriefView {
    fn default() -> Self {
        Self {
            columns: BriefWidth::Auto,
            fixed_width: 100,
            fixed_count: 2,
            align_extensions: false,
        }
    }
}

/// Options of the thumbnails view (upstream `Thumbnails`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Thumbnails {
    /// Width of a thumbnail in logical pixels.
    pub width: u32,
    /// Height of a thumbnail in logical pixels.
    pub height: u32,
    /// Keep made thumbnails in the desktop's thumbnail cache.
    pub save: bool,
}

impl Default for Thumbnails {
    fn default() -> Self {
        Self {
            width: 128,
            height: 128,
            save: true,
        }
    }
}

impl Thumbnails {
    /// Width and height within reason, whatever the file says.
    pub fn size(&self) -> (u32, u32) {
        (self.width.clamp(16, 512), self.height.clamp(16, 512))
    }
}
