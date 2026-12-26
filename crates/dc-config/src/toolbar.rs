// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The main toolbar (button bar): upstream `TKASToolBar` items
//! (`doublecmd/components/KASToolBar/kastoolitems.pas`,
//! `doublecmd/src/ukastoolitemsextended.pas`) and its `Layout/ButtonBar`
//! options (`doublecmd/src/uglobs.pas:2955`).

use serde::{Deserialize, Serialize};

/// The toolbar and its options.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Toolbar {
    /// Shown at all (`gButtonBar`).
    pub enabled: bool,
    /// Flat buttons (`gToolBarFlat`).
    pub flat: bool,
    /// Button height in logical pixels (`gToolBarButtonSize`).
    pub button_size: u32,
    /// Icon size in logical pixels (`gToolBarIconSize`).
    pub icon_size: u32,
    /// Captions under the icons (`gToolBarShowCaptions`).
    pub show_captions: bool,
    /// Say so when a program button fails
    /// (`gToolbarReportErrorWithCommands`).
    pub report_errors: bool,
    /// The buttons, left to right.
    pub items: Vec<ToolItem>,
}

impl Default for Toolbar {
    /// Upstream's defaults and its default buttons
    /// (`TfrmMain.CreateDefaultToolbar`, `doublecmd/src/fmain.pas:3253`).
    fn default() -> Self {
        Self {
            enabled: true,
            flat: true,
            button_size: 24,
            icon_size: 16,
            show_captions: false,
            report_errors: false,
            items: default_items(),
        }
    }
}

/// Upstream's default main toolbar, plus Compare by contents.
pub fn default_items() -> Vec<ToolItem> {
    items_of(&DEFAULT_ITEMS)
}

/// The default bar: upstream's, with `cm_CompareContents` after
/// `cm_SyncDirs` (backlog B-004, not upstream's).
const DEFAULT_ITEMS: [&str; 26] = [
    "cm_Refresh",
    "cm_RunTerm",
    "cm_Options",
    "-",
    "cm_BriefView",
    "cm_ColumnsView",
    "cm_ThumbnailsView",
    "-",
    "cm_FlatView",
    "-",
    "cm_ViewHistoryPrev",
    "cm_ViewHistoryNext",
    "-",
    "cm_MarkPlus",
    "cm_MarkMinus",
    "cm_MarkInvert",
    "-",
    "cm_PackFiles",
    "cm_ExtractFiles",
    "-",
    "cm_NetworkConnect",
    "cm_Search",
    "cm_MultiRename",
    "cm_SyncDirs",
    "cm_CompareContents",
    "cm_CopyFullNamesToClip",
];

/// Earlier default bars, oldest first: a saved bar equal to one of them
/// was never changed by the user and gets the current default
/// ([`Toolbar::upgrade_default`]).
fn old_defaults() -> [Vec<ToolItem>; 1] {
    // Before B-004: upstream's bar exactly.
    let without_compare: Vec<&str> = DEFAULT_ITEMS
        .iter()
        .copied()
        .filter(|&name| name != "cm_CompareContents")
        .collect();
    [items_of(&without_compare)]
}

fn items_of(names: &[&str]) -> Vec<ToolItem> {
    names
        .iter()
        .map(|&name| match name {
            "-" => ToolItem::Separator {
                style: SeparatorStyle::Separator,
            },
            command => ToolItem::command(command),
        })
        .collect()
}

impl Toolbar {
    /// Settings files hold the whole bar, so a new default button would
    /// never reach a bar saved before it: replaces a bar that is exactly
    /// an earlier default with the current one. True when it did.
    pub fn upgrade_default(&mut self) -> bool {
        if old_defaults().contains(&self.items) {
            self.items = default_items();
            true
        } else {
            false
        }
    }
}

/// One toolbar item (upstream `TKASToolItem` subclasses; the XML node
/// names are upstream's `ConfigNodeName`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ToolItem {
    /// `TKASSeparatorItem`.
    Separator {
        /// How it is drawn.
        #[serde(default)]
        style: SeparatorStyle,
    },
    /// `TKASCommandItem`: an internal command.
    Command {
        /// Look.
        #[serde(flatten)]
        button: Button,
        /// `cm_*` name.
        command: String,
        /// Its parameters (`key=value` or bare words).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        params: Vec<String>,
    },
    /// `TKASProgramItem`: an external program.
    Program {
        /// Look.
        #[serde(flatten)]
        button: Button,
        /// The program; may hold percent variables.
        command: String,
        /// Its parameters as one string; may hold percent variables.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        params: String,
        /// Working directory; may hold percent variables.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        start_path: String,
    },
    /// `TKASMenuItem`: a button that opens a menu of items.
    Menu {
        /// Look.
        #[serde(flatten)]
        button: Button,
        /// The menu's items.
        #[serde(default)]
        items: Vec<ToolItem>,
    },
}

impl ToolItem {
    /// A command button with upstream's default look: the icon is the
    /// lowercased command name, the hint comes from the command.
    pub fn command(command: &str) -> Self {
        Self::Command {
            button: Button {
                icon: command.to_lowercase(),
                ..Button::default()
            },
            command: command.to_owned(),
            params: Vec::new(),
        }
    }

    /// The look of a button; `None` for a separator.
    pub fn button(&self) -> Option<&Button> {
        match self {
            Self::Separator { .. } => None,
            Self::Command { button, .. }
            | Self::Program { button, .. }
            | Self::Menu { button, .. } => Some(button),
        }
    }

    /// The look of a button, to change it.
    pub fn button_mut(&mut self) -> Option<&mut Button> {
        match self {
            Self::Separator { .. } => None,
            Self::Command { button, .. }
            | Self::Program { button, .. }
            | Self::Menu { button, .. } => Some(button),
        }
    }
}

pub use crate::tree::{ItemPath, flatten, get, get_mut, insert, move_item, remove, siblings_mut};

impl crate::tree::TreeItem for ToolItem {
    fn children(&self) -> Option<&Vec<Self>> {
        match self {
            Self::Menu { items, .. } => Some(items),
            _ => None,
        }
    }

    fn children_mut(&mut self) -> Option<&mut Vec<Self>> {
        match self {
            Self::Menu { items, .. } => Some(items),
            _ => None,
        }
    }
}

/// What every button has (upstream `TKASNormalItem`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Button {
    /// Caption, shown with captions on or without an icon.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// An icon name (theme or `cm_*`) or a file path; may hold variables.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub icon: String,
    /// Tooltip; for commands, empty means the command's own description.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub hint: String,
    /// Upstream's button ID (a GUID), kept for `cm_ExecuteToolbarItem`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
}

/// Upstream `TKASSeparatorStyle`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SeparatorStyle {
    /// `kssSeparator`: a gap.
    #[default]
    Separator,
    /// `kssDivider`: a line.
    Divider,
    /// `kssLineBreak`: starts a new row.
    LineBreak,
}

impl SeparatorStyle {
    /// From upstream's `Style` value: an ordinal, or the old boolean
    /// (`False` gap, `True` line).
    pub fn from_upstream(value: &str) -> Self {
        let value = value.trim();
        if value.eq_ignore_ascii_case("true") {
            return Self::Divider;
        }
        match value.parse::<u32>() {
            Ok(1) => Self::Divider,
            Ok(2) => Self::LineBreak,
            _ => Self::Separator,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_bar_is_upstreams_plus_compare() {
        let bar = Toolbar::default();
        assert_eq!(bar.items.len(), 26);
        assert_eq!(bar.items[24], ToolItem::command("cm_CompareContents"));
        assert_eq!(bar.items[0], ToolItem::command("cm_Refresh"));
        assert_eq!(
            bar.items[0].button().unwrap().icon,
            "cm_refresh",
            "icon is the lowercased command"
        );
        assert!(matches!(bar.items[3], ToolItem::Separator { .. }));
    }

    #[test]
    fn an_unchanged_old_default_is_upgraded() {
        let mut bar = Toolbar::default();
        bar.items.remove(24);
        assert!(bar.upgrade_default());
        assert_eq!(bar.items, default_items());
        assert!(!bar.upgrade_default(), "the current default stays");

        // A bar the user changed is theirs.
        let mut mine = Toolbar::default();
        mine.items.remove(24);
        mine.items.pop();
        let before = mine.items.clone();
        assert!(!mine.upgrade_default());
        assert_eq!(mine.items, before);
    }

    #[test]
    fn toml_round_trip() {
        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct Wrap {
            toolbar: Toolbar,
        }
        let mut toolbar = Toolbar::default();
        toolbar.items.push(ToolItem::Menu {
            button: Button {
                text: "More".into(),
                ..Button::default()
            },
            items: vec![
                ToolItem::Program {
                    button: Button {
                        icon: "utilities-terminal".into(),
                        hint: "Top".into(),
                        ..Button::default()
                    },
                    command: "xterm".into(),
                    params: "-e top".into(),
                    start_path: "%D".into(),
                },
                ToolItem::Separator {
                    style: SeparatorStyle::LineBreak,
                },
            ],
        });
        let wrap = Wrap { toolbar };
        let text = toml::to_string(&wrap).unwrap();
        assert_eq!(toml::from_str::<Wrap>(&text).unwrap(), wrap);
    }

    #[test]
    fn tree_edits() {
        let menu = |items| ToolItem::Menu {
            button: Button::default(),
            items,
        };
        let a = ToolItem::command("cm_A");
        let b = ToolItem::command("cm_B");
        let mut items = vec![a.clone(), menu(vec![b.clone()])];
        assert_eq!(get(&items, &[1, 0]), Some(&b));
        assert_eq!(get(&items, &[0, 0]), None);
        let paths: Vec<ItemPath> = flatten(&items).into_iter().map(|(p, _)| p).collect();
        assert_eq!(paths, vec![vec![0], vec![1], vec![1, 0]]);
        assert!(insert(&mut items, &[1, 9], a.clone()));
        assert_eq!(get(&items, &[1, 1]), Some(&a));
        assert!(!insert(&mut items, &[0, 0], a.clone()));
        assert_eq!(move_item(&mut items, &[1, 1], true), Some(vec![1, 0]));
        assert_eq!(get(&items, &[1, 1]), Some(&b));
        assert_eq!(move_item(&mut items, &[1, 1], false), None);
        assert_eq!(remove(&mut items, &[1, 0]), Some(a));
        assert_eq!(remove(&mut items, &[5]), None);
        assert_eq!(flatten(&items).len(), 3);
    }

    #[test]
    fn old_separator_styles() {
        assert_eq!(
            SeparatorStyle::from_upstream("False"),
            SeparatorStyle::Separator
        );
        assert_eq!(
            SeparatorStyle::from_upstream("True"),
            SeparatorStyle::Divider
        );
        assert_eq!(
            SeparatorStyle::from_upstream("2"),
            SeparatorStyle::LineBreak
        );
    }
}
