// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Name colours by file type (upstream `TColorExt`,
//! `doublecmd/src/ucolorext.pas`): the first rule whose masks match the
//! name and whose attribute pattern matches the attribute string wins.

use dc_config::{Color, FileColor};
use gpui::{Hsla, Rgba};

use dc_core::MaskList;

use crate::model::Row;

/// Parsed colour rules.
#[derive(Debug, Default)]
pub struct FileColors {
    rules: Vec<Rule>,
}

#[derive(Debug)]
struct Rule {
    masks: MaskList,
    attributes: Option<MaskList>,
    light: Color,
    dark: Color,
}

impl FileColors {
    /// From the settings' rules, in order.
    pub fn new(rules: &[FileColor]) -> Self {
        Self {
            rules: rules
                .iter()
                .map(|rule| Rule {
                    masks: MaskList::new(&rule.masks),
                    attributes: (!rule.attributes.is_empty())
                        .then(|| MaskList::new(&rule.attributes)),
                    light: rule.light,
                    dark: rule.dark,
                })
                .collect(),
        }
    }

    /// The colour for `row`, if a rule with a fixed colour matches.
    pub fn color(&self, row: &Row, dark: bool) -> Option<Hsla> {
        let attributes = row.entry.attributes_text();
        let rule = self.rules.iter().find(|rule| {
            rule.masks.matches(&row.name)
                && rule
                    .attributes
                    .as_ref()
                    .is_none_or(|masks| masks.matches(&attributes))
        })?;
        match if dark { rule.dark } else { rule.light } {
            Color::Rgb(r, g, b) => Some(
                Rgba {
                    r: f32::from(r) / 255.0,
                    g: f32::from(g) / 255.0,
                    b: f32::from(b) / 255.0,
                    a: 1.0,
                }
                .into(),
            ),
            // Theme colours and "default" keep the theme's text colour.
            Color::System(_) | Color::Default | Color::None => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use dc_core::{EntryKind, FileEntry};

    use super::*;

    fn row(name: &str, mode: u32) -> Row {
        Row::new(FileEntry {
            name: name.into(),
            kind: if mode & 0o040000 != 0 {
                EntryKind::Dir
            } else {
                EntryKind::File
            },
            size: 0,
            modified: None,
            accessed: None,
            created: None,
            mode: Some(mode),
            uid: None,
            gid: None,
            attributes: None,
        })
    }

    #[test]
    fn first_matching_rule_wins_and_attributes_count() {
        let rules = [
            FileColor {
                name: "dirs".into(),
                masks: "*".into(),
                attributes: "d*".into(),
                light: Color::Rgb(0, 0, 255),
                dark: Color::Rgb(0, 0, 128),
            },
            FileColor {
                name: "archives".into(),
                masks: "*.zip".into(),
                attributes: String::new(),
                light: Color::Rgb(255, 0, 0),
                dark: Color::Default,
            },
        ];
        let colors = FileColors::new(&rules);
        assert!(colors.color(&row("a.zip", 0o040755), false).unwrap().h > 0.5);
        assert!(colors.color(&row("a.zip", 0o100644), false).is_some());
        assert!(colors.color(&row("a.zip", 0o100644), true).is_none());
        assert!(colors.color(&row("a.txt", 0o100644), false).is_none());
    }
}
