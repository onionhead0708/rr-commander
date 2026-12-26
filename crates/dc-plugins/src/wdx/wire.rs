// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The part of the protocol ([`crate::wire`]) for content plugins.

use serde::{Deserialize, Serialize};

use crate::{wdx::abi::*, wire::RawText};

/// One call of the app.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WdxCall {
    /// Load the plugin; the first call. → `Loaded`
    Load {
        plugin: RawText,
        config_dir: RawText,
    },
    /// `ContentGetValue` for some fields, by index and unit. → `Values`
    Values {
        path: RawText,
        fields: Vec<(i32, i32)>,
    },
    /// The first part of a full text. → `Text`
    Text { path: RawText, field: i32 },
    /// The next part of it. → `Text`
    MoreText,
    /// No more of it is wanted. → `Closed`
    CloseText,
}

/// What came of it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WdxReply {
    Loaded(WdxInfo),
    /// As many as fields were asked for, in the same order.
    Values(Vec<RawValue>),
    /// After the last part there is nothing to close.
    Text {
        text: String,
        last: bool,
    },
    Closed,
    /// It was cancelled before it was done.
    Cancelled,
}

/// A value as the plugin gave it; its numbers are not checked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RawValue {
    Empty,
    Int(i64),
    /// As bits: JSON has no `NaN`.
    Float {
        bits: u64,
        text: Option<String>,
    },
    Date(u16, u16, u16),
    Time(u16, u16, u16),
    /// `FILETIME` as one number.
    FileTime(u64),
    Bool(bool),
    Text(String),
}

/// What a content plugin offers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WdxInfo {
    /// In the plugin's order: a field's place is its index.
    pub fields: Vec<WdxField>,
    /// Which files it says it is for (`ContentGetDetectString`), for
    /// [`crate::wdx::DetectString`].
    pub detect: String,
}

/// A field of a content plugin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WdxField {
    /// Its English name.
    pub name: String,
    /// The units it can be given in, or the choices of a
    /// [`FieldKind::Choice`].
    pub units: Vec<String>,
    /// What it holds.
    pub kind: FieldKind,
    /// Whether it is usually sorted from large to small
    /// (`ContentGetDefaultSortOrder`).
    pub descending: bool,
    /// `contflags_*` (`ContentGetSupportedFieldFlags`).
    pub flags: i32,
}

/// What a field holds (`ft_*`). Single values may be of another type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FieldKind {
    /// A whole number.
    Int,
    /// Any number.
    Float,
    /// A date.
    Date,
    /// A time of day.
    Time,
    /// A moment.
    DateTime,
    /// Yes or no.
    Bool,
    /// One of the field's `units`.
    Choice,
    /// A short text.
    Text,
    /// A long text, only for searching in.
    FullText,
    /// A type that is not in the SDK.
    Other(i32),
}

impl From<i32> for FieldKind {
    fn from(kind: i32) -> Self {
        match kind {
            FT_NUMERIC_32 | FT_NUMERIC_64 => Self::Int,
            FT_NUMERIC_FLOATING => Self::Float,
            FT_DATE => Self::Date,
            FT_TIME => Self::Time,
            FT_DATETIME => Self::DateTime,
            FT_BOOLEAN => Self::Bool,
            FT_MULTIPLECHOICE => Self::Choice,
            FT_STRING | FT_STRINGW => Self::Text,
            FT_FULLTEXT | FT_FULLTEXTW => Self::FullText,
            other => Self::Other(other),
        }
    }
}

impl WdxInfo {
    /// The index of the field `name`, in any case
    /// (`TWDXModule.GetFieldIndex`).
    pub fn field_index(&self, name: &str) -> Option<usize> {
        let name = name.to_lowercase();
        self.fields
            .iter()
            .position(|field| field.name.to_lowercase() == name)
    }

    /// The index of `field` for the plugin, if it can be asked for it in
    /// this unit; otherwise why not.
    pub(crate) fn check(&self, field: usize, unit: i32) -> Result<i32, &'static str> {
        match self.fields.get(field) {
            None => Err("the plugin has no such field"),
            Some(known) if !known.has_unit(unit) => Err("the field has no such unit"),
            Some(_) => Ok(field as i32),
        }
    }
}

impl WdxField {
    /// The index of the unit `name`, in any case. If there is none it is the
    /// first unit, and -1 for a [`FieldKind::Choice`]
    /// (`TWdxField.GetUnitIndex`).
    pub fn unit_index(&self, name: &str) -> i32 {
        let name = name.to_lowercase();
        match self.units.iter().position(|u| u.to_lowercase() == name) {
            Some(index) => index as i32,
            None if self.kind == FieldKind::Choice => -1,
            None => 0,
        }
    }

    /// Whether the plugin can be asked for this unit.
    pub(crate) fn has_unit(&self, unit: i32) -> bool {
        unit == 0
            || unit == -1 && self.kind == FieldKind::Choice
            || usize::try_from(unit).is_ok_and(|u| u < self.units.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_in_any_case() {
        let field = |name: &str, kind, units: &[&str]| WdxField {
            name: name.into(),
            units: units.iter().map(|u| (*u).into()).collect(),
            kind,
            descending: false,
            flags: 0,
        };
        let info = WdxInfo {
            fields: vec![
                field("Größe", FieldKind::Int, &["bytes", "kB"]),
                field("Type", FieldKind::Choice, &["File", "Folder"]),
                field("type", FieldKind::Text, &[]),
            ],
            detect: String::new(),
        };
        assert_eq!(info.field_index("GRÖSSE"), None);
        assert_eq!(info.field_index("GRÖßE"), Some(0));
        assert_eq!(info.field_index("TYPE"), Some(1));
        let [size, choice, text] = &info.fields[..] else {
            panic!()
        };
        assert_eq!((size.unit_index("KB"), size.unit_index("x")), (1, 0));
        assert_eq!(
            (choice.unit_index("FOLDER"), choice.unit_index("")),
            (1, -1)
        );
        assert_eq!(text.unit_index("kB"), 0);
        assert!(size.has_unit(1) && !size.has_unit(2) && !size.has_unit(-1));
        assert!(choice.has_unit(-1));
        assert!(text.has_unit(0) && !text.has_unit(1));
    }
}
