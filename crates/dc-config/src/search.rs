// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Saved Find Files searches (upstream `TSearchTemplate`,
//! `doublecmd/src/usearchtemplate.pas`, kept in `doublecmd.xml` under
//! `SearchTemplates`).
//!
//! A template holds the Find Files form as the user filled it in. Dates
//! are kept as typed in our form (`YYYY-MM-DD [HH:MM]`); upstream stores a
//! `TDateTime` with separate date and time switches.

use serde::{Deserialize, Serialize};

/// Upstream `TTimeUnit`, in its order (the import maps by number).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TimeUnit {
    /// `tuSecond`.
    Second,
    /// `tuMinute`.
    Minute,
    /// `tuHour`.
    Hour,
    /// `tuDay`.
    #[default]
    Day,
    /// `tuWeek`.
    Week,
    /// `tuMonth`.
    Month,
    /// `tuYear`.
    Year,
}

impl TimeUnit {
    /// All, in upstream order.
    pub const ALL: [Self; 7] = [
        Self::Second,
        Self::Minute,
        Self::Hour,
        Self::Day,
        Self::Week,
        Self::Month,
        Self::Year,
    ];

    /// From upstream's number; unknown numbers give days.
    pub fn from_upstream(n: i64) -> Self {
        usize::try_from(n)
            .ok()
            .and_then(|i| Self::ALL.get(i).copied())
            .unwrap_or_default()
    }

    /// Its position in [`Self::ALL`].
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&u| u == self).unwrap_or(0)
    }
}

/// Upstream `TFileSizeUnit`, in its order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SizeUnit {
    /// `suBytes`.
    Bytes,
    /// `suKilo`: KiB.
    #[default]
    Kilo,
    /// `suMega`: MiB.
    Mega,
    /// `suGiga`: GiB.
    Giga,
    /// `suTera`: TiB.
    Tera,
}

impl SizeUnit {
    /// All, in upstream order.
    pub const ALL: [Self; 5] = [Self::Bytes, Self::Kilo, Self::Mega, Self::Giga, Self::Tera];

    /// From upstream's number; unknown numbers give bytes.
    pub fn from_upstream(n: i64) -> Self {
        usize::try_from(n)
            .ok()
            .and_then(|i| Self::ALL.get(i).copied())
            .unwrap_or(Self::Bytes)
    }

    /// Its position in [`Self::ALL`]; also the power of 1024.
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&u| u == self).unwrap_or(0)
    }
}

/// What makes files duplicates (upstream `Duplicate*`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Duplicates {
    /// Same name.
    pub name: bool,
    /// Same size.
    pub size: bool,
    /// Same hash.
    pub hash: bool,
    /// Same content.
    pub content: bool,
}

/// A content-plugin condition (upstream `TPluginSearchRec`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct PluginCondition {
    /// Plugin name.
    pub plugin: String,
    /// Field name.
    pub field: String,
    /// Unit name.
    pub unit: String,
    /// `ft_*` field type.
    pub field_type: i64,
    /// `TPluginOperator` number.
    pub compare: i64,
    /// The value as text.
    pub value: String,
}

/// One saved search (upstream `TSearchTemplateRec` with its name).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct SearchTemplate {
    /// Shown in the list; compared without case (upstream `SameText`).
    pub name: String,
    /// Where to search; empty keeps the window's folder.
    pub start_path: String,
    /// File masks.
    pub masks: String,
    /// Masks of files left out.
    pub exclude_files: String,
    /// Folders not entered.
    pub exclude_dirs: String,
    /// Levels below the start; `None` for all.
    pub depth: Option<u32>,
    /// Masks without wildcards match part of a name.
    pub partial_names: bool,
    /// Masks are regular expressions.
    pub regex_names: bool,
    /// Follow links to folders.
    pub follow_links: bool,
    /// Look inside archives.
    pub archives: bool,
    /// Attribute pattern.
    pub attributes: String,
    /// Modified from, as typed (`YYYY-MM-DD [HH:MM]`), or empty.
    pub date_from: String,
    /// Modified up to, as typed, or empty.
    pub date_to: String,
    /// "Not older than" this many [`Self::newer_than_unit`].
    pub newer_than: Option<u32>,
    /// Its unit.
    pub newer_than_unit: TimeUnit,
    /// At least this many [`Self::size_unit`].
    pub size_from: Option<u64>,
    /// At most this many.
    pub size_to: Option<u64>,
    /// Their unit.
    pub size_unit: SizeUnit,
    /// Text to find in files.
    pub find_text: Option<String>,
    /// Replacement for it.
    pub replace_text: Option<String>,
    /// The text is hex bytes.
    pub hex: bool,
    /// Match case.
    pub case_sensitive: bool,
    /// Whole words only (ours).
    pub whole_word: bool,
    /// Find files that do not contain the text.
    pub not_containing: bool,
    /// The text is a regular expression.
    pub text_regex: bool,
    /// `|`-separated encoding labels.
    pub encodings: String,
    /// Search the text of Office XML documents (not done here yet).
    pub office_xml: bool,
    /// Only files with duplicates.
    pub duplicates: Option<Duplicates>,
    /// The search plugin (DSX) to use; empty for none.
    pub search_plugin: String,
    /// Check what the search plugin finds against the form (ours; upstream
    /// never does).
    pub check_search_plugin: bool,
    /// Content-plugin conditions, when on.
    pub content_plugins: Option<Vec<PluginCondition>>,
    /// All conditions must hold (else any).
    pub content_plugins_all: bool,
}

impl Default for SearchTemplate {
    fn default() -> Self {
        Self {
            name: String::new(),
            start_path: String::new(),
            masks: "*".into(),
            exclude_files: String::new(),
            exclude_dirs: String::new(),
            depth: None,
            partial_names: false,
            regex_names: false,
            follow_links: false,
            archives: false,
            attributes: String::new(),
            date_from: String::new(),
            date_to: String::new(),
            newer_than: None,
            newer_than_unit: TimeUnit::Day,
            size_from: None,
            size_to: None,
            size_unit: SizeUnit::Bytes,
            find_text: None,
            replace_text: None,
            hex: false,
            case_sensitive: false,
            whole_word: false,
            not_containing: false,
            text_regex: false,
            encodings: String::new(),
            office_xml: false,
            duplicates: None,
            search_plugin: String::new(),
            check_search_plugin: true,
            content_plugins: None,
            content_plugins_all: true,
        }
    }
}

/// The template called `name` (without case; a leading `>` is the
/// upstream template sign in masks and is skipped).
pub fn find<'a>(templates: &'a [SearchTemplate], name: &str) -> Option<&'a SearchTemplate> {
    let name = name.strip_prefix('>').unwrap_or(name);
    templates
        .iter()
        .find(|t| t.name.to_lowercase() == name.to_lowercase())
}

/// Puts `template` in the list: replaces the one with the same name (as
/// upstream's `SaveTemplate`, which does not ask), else adds it at the
/// end. Its index.
pub fn save(templates: &mut Vec<SearchTemplate>, template: SearchTemplate) -> usize {
    let lower = template.name.to_lowercase();
    match templates
        .iter()
        .position(|t| t.name.to_lowercase() == lower)
    {
        Some(index) => {
            templates[index] = template;
            index
        }
        None => {
            templates.push(template);
            templates.len() - 1
        }
    }
}

/// Upstream `TextEncoding` names as `encoding_rs` labels: the renames of
/// `TSearchTemplateList.LoadFromXml`, and the system ("Default", "ANSI",
/// "OEM") taken as UTF-8.
pub fn encoding_label(upstream: &str) -> String {
    match upstream.trim().to_ascii_uppercase().as_str() {
        "" | "DEFAULT" | "ANSI" | "OEM" | "UTF-8" | "UTF-8BOM" => "utf-8".into(),
        "UCS-2LE" | "UTF-16LE" => "utf-16le".into(),
        "UCS-2BE" | "UTF-16BE" => "utf-16be".into(),
        _ => upstream.trim().to_ascii_lowercase(),
    }
}

/// A `TDateTime` (days since 1899-12-30, local time) as our form's text:
/// the date, and the time when `with_time`.
pub fn from_tdatetime(value: f64, with_time: bool) -> Option<String> {
    if !value.is_finite() {
        return None;
    }
    let days = value.trunc() as i64;
    let date = jiff::civil::date(1899, 12, 30)
        .checked_add(jiff::Span::new().days(days))
        .ok()?;
    if !with_time {
        return Some(date.to_string());
    }
    let minutes = ((value.abs().fract()) * 24.0 * 60.0).round() as i64;
    let (hour, minute) = ((minutes / 60).min(23), minutes % 60);
    Some(format!("{date} {hour:02}:{minute:02}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_and_save_ignore_case() {
        let mut list = vec![SearchTemplate {
            name: "Logs".into(),
            ..SearchTemplate::default()
        }];
        assert!(find(&list, "logs").is_some());
        assert!(find(&list, ">LOGS").is_some());
        assert!(find(&list, "other").is_none());
        let index = save(
            &mut list,
            SearchTemplate {
                name: "LOGS".into(),
                masks: "*.log".into(),
                ..SearchTemplate::default()
            },
        );
        assert_eq!((index, list.len()), (0, 1));
        assert_eq!(list[0].masks, "*.log");
        let index = save(
            &mut list,
            SearchTemplate {
                name: "New".into(),
                ..SearchTemplate::default()
            },
        );
        assert_eq!((index, list.len()), (1, 2));
    }

    #[test]
    fn tdatetime_and_encodings_convert() {
        // 2026-01-02 is day 46024 after 1899-12-30; 0.75 is 18:00.
        assert_eq!(from_tdatetime(46024.75, false).unwrap(), "2026-01-02");
        assert_eq!(from_tdatetime(46024.75, true).unwrap(), "2026-01-02 18:00");
        assert_eq!(from_tdatetime(0.0, false).unwrap(), "1899-12-30");
        assert_eq!(encoding_label("UTF-8BOM"), "utf-8");
        assert_eq!(encoding_label("UCS-2LE"), "utf-16le");
        assert_eq!(encoding_label("Default"), "utf-8");
        assert_eq!(encoding_label("CP1251"), "cp1251");
        assert_eq!(TimeUnit::from_upstream(6), TimeUnit::Year);
        assert_eq!(SizeUnit::from_upstream(2), SizeUnit::Mega);
    }
}
