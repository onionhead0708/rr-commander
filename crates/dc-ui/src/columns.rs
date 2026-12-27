// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Column sets: what each panel column shows (upstream `TPanelColumnsClass`,
//! `doublecmd/src/ucolumns.pas`, and the file functions of
//! `doublecmd/src/ufilefunctions.pas`).
//!
//! A column's function string mixes text and functions in brackets, e.g.
//! `[DC().GETFILENAMENOEXT{}]` or `[DC().GETFILETIME{YYYY-MM-DD}] h`
//! (upstream `FormatFileFunctions`). Plugin functions (`[Plugin(x).y{}]`)
//! show the values that the panel has fetched so far (`content`).

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::SystemTime,
};

use dc_config::{Align, Column, ColumnSet};
use dc_core::EntryKind;
use gpui::SharedString;

use crate::{
    content::PluginField,
    format,
    model::{RowRef, SortColumn},
};

/// The file system name of sets for every location (upstream
/// `FS_GENERAL`).
pub const FS_GENERAL: &str = "<General>";

/// Upstream `TFileFunction` (the `DC` functions), in upstream's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileFunction {
    Name,
    Ext,
    Size,
    Attr,
    Path,
    Group,
    Owner,
    Modified,
    Created,
    Accessed,
    Changed,
    LinkTo,
    NameNoExt,
    Type,
    Comment,
    CompressedSize,
}

/// Every function with its upstream name and caption (`FillFileFuncList`).
pub const FUNCTIONS: [(FileFunction, &str, &str); 16] = [
    (FileFunction::Name, "GETFILENAME", "Name"),
    (FileFunction::Ext, "GETFILEEXT", "Extension"),
    (FileFunction::Size, "GETFILESIZE", "Size"),
    (FileFunction::Attr, "GETFILEATTR", "Attributes"),
    (FileFunction::Path, "GETFILEPATH", "Path"),
    (FileFunction::Group, "GETFILEGROUP", "Group"),
    (FileFunction::Owner, "GETFILEOWNER", "Owner"),
    (
        FileFunction::Modified,
        "GETFILETIME",
        "Modification date/time",
    ),
    (
        FileFunction::Created,
        "GETFILECREATIONTIME",
        "Creation date/time",
    ),
    (
        FileFunction::Accessed,
        "GETFILELASTACCESSTIME",
        "Access date/time",
    ),
    (
        FileFunction::Changed,
        "GETFILECHANGETIME",
        "Change date/time",
    ),
    (FileFunction::LinkTo, "GETFILELINKTO", "Link to"),
    (
        FileFunction::NameNoExt,
        "GETFILENAMENOEXT",
        "Name without extension",
    ),
    (FileFunction::Type, "GETFILETYPE", "Type"),
    (FileFunction::Comment, "GETFILECOMMENT", "Comment"),
    (
        FileFunction::CompressedSize,
        "GETFILECOMPRESSEDSIZE",
        "Compressed size",
    ),
];

/// The parameters upstream offers for the size function (`FILE_SIZE`),
/// with their menu captions.
pub const SIZE_PARAMS: [(&str, &str); 12] = [
    ("FLOAT", "float"),
    ("BYTE", "B"),
    ("KILO", "K"),
    ("MEGA", "M"),
    ("GIGA", "G"),
    ("TERA", "T"),
    ("PERSFLOAT", "Personalized float"),
    ("PERSBYTE", "Personalized byte"),
    ("PERSKILO", "Personalized kilobyte"),
    ("PERSMEGA", "Personalized megabyte"),
    ("PERSGIGA", "Personalized gigabyte"),
    ("PERSTERA", "Personalized terabyte"),
];

impl FileFunction {
    /// From an upstream name such as `GETFILESIZE` (any case).
    pub fn from_name(name: &str) -> Option<Self> {
        FUNCTIONS
            .iter()
            .find(|(_, n, _)| n.eq_ignore_ascii_case(name))
            .map(|(f, _, _)| *f)
    }

    /// The upstream name.
    pub fn name(self) -> &'static str {
        FUNCTIONS
            .iter()
            .find(|(f, _, _)| *f == self)
            .map_or("", |e| e.1)
    }

    /// What a header click sorts by (upstream `GetColumnFunctions`); the
    /// functions we have no data for are not sortable.
    pub fn sort(self) -> Option<SortColumn> {
        Some(match self {
            Self::Name | Self::NameNoExt => SortColumn::Name,
            Self::Ext => SortColumn::Ext,
            Self::Size => SortColumn::Size,
            Self::Attr => SortColumn::Attributes,
            Self::Path => SortColumn::Path,
            Self::Group => SortColumn::Group,
            Self::Owner => SortColumn::Owner,
            Self::Modified => SortColumn::Modified,
            Self::Created => SortColumn::Created,
            Self::Accessed => SortColumn::Accessed,
            Self::LinkTo => SortColumn::LinkTo,
            Self::Changed | Self::Type | Self::Comment | Self::CompressedSize => return None,
        })
    }
}

/// A piece of a function string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    /// Text shown as is.
    Text(String),
    /// A `DC` function with its parameter (upper case, as upstream).
    Dc(FileFunction, String),
    /// A field of a content plugin.
    Plugin(PluginField),
    /// Anything else in brackets (unknown names): empty.
    Other,
}

/// Splits a function string (upstream `FormatFileFunctions`): text outside
/// brackets is kept, each `[...]` is one function.
pub fn parse(func: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut rest = func;
    while let Some(open) = rest.find('[') {
        if open > 0 {
            parts.push(Part::Text(rest[..open].to_owned()));
        }
        rest = &rest[open + 1..];
        let Some(close) = rest.find(']') else {
            // Upstream drops an unclosed function.
            return parts;
        };
        if close > 0 {
            parts.push(parse_function(&rest[..close]));
        }
        rest = &rest[close + 1..];
    }
    if !rest.is_empty() {
        parts.push(Part::Text(rest.to_owned()));
    }
    parts
}

/// One `Type(Name).FUNC{param}` (upstream `GetModType`,
/// `GetModFunctionName`, `GetModFunctionParams`).
fn parse_function(text: &str) -> Part {
    let kind = text.find('(').map_or("", |p| &text[..p]);
    if kind.eq_ignore_ascii_case("Plugin") {
        return parse_plugin(&text[kind.len() + 1..]).unwrap_or(Part::Other);
    }
    if !kind.eq_ignore_ascii_case("DC") {
        return Part::Other;
    }
    let Some(dot) = text.find('.') else {
        return Part::Other;
    };
    let after = &text[dot + 1..];
    let (name, param) = match after.find('{') {
        Some(brace) => {
            let param = &after[brace + 1..];
            (
                &after[..brace],
                param.find('}').map_or("", |end| &param[..end]),
            )
        }
        None => (after, ""),
    };
    match FileFunction::from_name(name.trim()) {
        Some(function) => Part::Dc(function, param.to_uppercase()),
        None => Part::Other,
    }
}

/// The rest of `Plugin(name).field{unit}`. Names may have dots in them.
fn parse_plugin(text: &str) -> Option<Part> {
    let (plugin, after) = text.split_once(").")?;
    let (field, unit) = match after.split_once('{') {
        Some((field, unit)) => (field, unit.split_once('}').map_or("", |(unit, _)| unit)),
        None => (after, ""),
    };
    let field = field.trim();
    (!plugin.is_empty() && !field.is_empty())
        .then(|| Part::Plugin(PluginField::new(plugin, field, unit)))
}

/// The function string of one `DC` function (`[DC().NAME{param}]`).
pub fn function_string(function: FileFunction, param: &str) -> String {
    format!("[DC().{}{{{param}}}]", function.name())
}

/// One column, ready to draw.
#[derive(Clone, Debug)]
pub struct ColumnLayout {
    /// Header text.
    pub title: SharedString,
    /// What it shows.
    pub parts: Vec<Part>,
    /// Width in pixels.
    pub width: f32,
    /// Text alignment.
    pub align: Align,
    /// What a header click sorts by: the first sortable function.
    pub sort: Option<SortColumn>,
}

impl ColumnLayout {
    /// From a configured column.
    pub fn new(column: &Column) -> Self {
        let parts = parse(&column.func);
        let sort = parts.iter().find_map(|part| match part {
            Part::Dc(function, _) => function.sort(),
            Part::Plugin(field) => Some(SortColumn::Plugin(*field)),
            _ => None,
        });
        Self {
            title: column.title.clone().into(),
            parts,
            width: column.width as f32,
            align: column.align,
            sort,
        }
    }

    /// Whether it shows the file's name.
    pub fn shows_name(&self) -> bool {
        self.parts
            .iter()
            .any(|p| matches!(p, Part::Dc(FileFunction::Name | FileFunction::NameNoExt, _)))
    }

    /// Whether it shows the file's extension.
    pub fn shows_ext(&self) -> bool {
        self.parts
            .iter()
            .any(|p| matches!(p, Part::Dc(FileFunction::Ext, _)))
    }

    /// Whether it shows the file's folder.
    pub fn shows_path(&self) -> bool {
        self.parts
            .iter()
            .any(|p| matches!(p, Part::Dc(FileFunction::Path, _)))
    }

    /// The plugin fields it shows.
    pub fn plugin_fields(&self) -> impl Iterator<Item = PluginField> {
        self.parts.iter().filter_map(|part| match part {
            Part::Plugin(field) => Some(*field),
            _ => None,
        })
    }

    /// The text for `row` (upstream `FormatFileFunctions`).
    pub fn text(&self, row: RowRef) -> String {
        let mut out = String::new();
        for part in &self.parts {
            match part {
                Part::Text(text) => out.push_str(text),
                Part::Dc(function, param) => out.push_str(&function_text(*function, param, row)),
                Part::Plugin(field) => {
                    if let RowRef::Entry(row) = row
                        && let Some(value) = row.value(*field)
                    {
                        out.push_str(&crate::content::text(value));
                    }
                }
                Part::Other => {}
            }
        }
        out
    }
}

/// A column set, ready to draw.
#[derive(Clone, Debug)]
pub struct Layout {
    /// The set's name.
    pub name: String,
    /// Its columns, left to right.
    pub columns: Vec<ColumnLayout>,
}

impl Layout {
    /// From a configured set.
    pub fn new(set: &ColumnSet) -> Self {
        Self {
            name: set.name.clone(),
            columns: set.columns.iter().map(ColumnLayout::new).collect(),
        }
    }
}

/// Upstream's `Default` set (`TPanelColumnsClass.AddDefaultColumns`).
pub fn default_set() -> ColumnSet {
    let column = |title: &str, function: FileFunction, width, align| Column {
        title: title.to_owned(),
        func: function_string(function, ""),
        width,
        align,
    };
    ColumnSet {
        name: "Default".to_owned(),
        file_system: FS_GENERAL.to_owned(),
        columns: vec![
            column("Name", FileFunction::NameNoExt, 250, Align::Left),
            column("Ext", FileFunction::Ext, 50, Align::Left),
            column("Size", FileFunction::Size, 70, Align::Right),
            column("Date", FileFunction::Modified, 140, Align::Right),
            column("Attr", FileFunction::Attr, 100, Align::Left),
        ],
    }
}

/// The flat view's Path column when the set has none (ADR-000044);
/// `width` 0 is the default.
pub fn flat_path_column(width: u32) -> ColumnLayout {
    ColumnLayout::new(&Column {
        title: "Path".to_owned(),
        func: function_string(FileFunction::Path, ""),
        width: if width == 0 { 160 } else { width },
        align: Align::Left,
    })
}

/// The column with git's state (ADR-000163); its texts are the panel's.
/// `width` 0 is the default.
pub fn state_column(width: u32) -> ColumnLayout {
    ColumnLayout {
        title: "State".into(),
        parts: Vec::new(),
        width: if width == 0 { 130.0 } else { width as f32 },
        align: Align::Left,
        sort: Some(SortColumn::State),
    }
}

/// The compiled sets of the settings, looked up by name.
#[derive(Clone, Debug)]
pub struct Layouts {
    sets: Vec<Arc<Layout>>,
    fallback: Arc<Layout>,
}

impl Layouts {
    /// From the configured sets.
    pub fn new(sets: &[ColumnSet]) -> Self {
        let sets: Vec<Arc<Layout>> = sets
            .iter()
            .filter(|set| !set.columns.is_empty())
            .map(|set| Arc::new(Layout::new(set)))
            .collect();
        // Upstream `GetColumnSet`: an unknown name gives the first set, or
        // the built-in default when there is none.
        let fallback = sets
            .first()
            .cloned()
            .unwrap_or_else(|| Arc::new(Layout::new(&default_set())));
        Self { sets, fallback }
    }

    /// The set called `name`, or the first one.
    pub fn get(&self, name: &str) -> Arc<Layout> {
        self.find(name).unwrap_or_else(|| self.fallback.clone())
    }

    /// The set called `name`, if there is one.
    pub fn find(&self, name: &str) -> Option<Arc<Layout>> {
        self.sets.iter().find(|set| set.name == name).cloned()
    }
}

// --- the functions ------------------------------------------------------------

fn function_text(function: FileFunction, param: &str, row: RowRef) -> String {
    let row = match row {
        RowRef::Parent => {
            return match function {
                FileFunction::Name | FileFunction::NameNoExt => format::dir_name(".."),
                FileFunction::Size => "<DIR>".to_owned(),
                _ => String::new(),
            };
        }
        RowRef::Entry(row) => row,
    };
    let entry = &row.entry;
    let dir = entry.is_dir_like();
    match function {
        FileFunction::Size | FileFunction::CompressedSize if row.gone => String::new(),
        // Upstream `gDirBrackets`: directories in square brackets.
        FileFunction::Name if dir => format::dir_name(&row.name),
        FileFunction::Name => row.name.clone(),
        FileFunction::NameNoExt if dir => format::dir_name(row.stem()),
        FileFunction::NameNoExt => row.stem().to_owned(),
        FileFunction::Ext => row.ext().to_owned(),
        FileFunction::Size => {
            if dir {
                match row.dir_size {
                    Some(bytes) => size_text(bytes, param),
                    None if entry.is_symlink() => "<LNK>".to_owned(),
                    None => "<DIR>".to_owned(),
                }
            } else {
                size_text(entry.size, param)
            }
        }
        FileFunction::CompressedSize if dir => {
            if entry.is_symlink() { "<LNK>" } else { "<DIR>" }.to_owned()
        }
        FileFunction::Attr if param == "OCTAL" => entry
            .mode
            .map(|mode| format!("{:04o}", mode & 0o7777))
            .unwrap_or_default(),
        FileFunction::Attr => entry.attributes_text(),
        // Relative to the panel's directory in a flat view (ADR-000044).
        FileFunction::Path => row.path.clone(),
        FileFunction::Owner => entry
            .uid
            .map(|uid| owner(uid).to_string())
            .unwrap_or_default(),
        FileFunction::Group => entry
            .gid
            .map(|gid| group(gid).to_string())
            .unwrap_or_default(),
        FileFunction::Modified => time_text(entry.modified, param),
        FileFunction::Created => time_text(entry.created, param),
        FileFunction::Accessed => time_text(entry.accessed, param),
        FileFunction::LinkTo => match &entry.kind {
            EntryKind::Symlink { target, .. } => target.to_string_lossy().into_owned(),
            _ => String::new(),
        },
        FileFunction::Comment => row.comment.as_deref().unwrap_or_default().to_owned(),
        // Not in our listings (yet).
        FileFunction::Changed | FileFunction::Type | FileFunction::CompressedSize => String::new(),
    }
}

fn time_text(time: Option<SystemTime>, param: &str) -> String {
    if param.is_empty() {
        return format::time(time);
    }
    let Some(time) = time else {
        return String::new();
    };
    let Ok(timestamp) = jiff::Timestamp::try_from(time) else {
        return String::new();
    };
    format_date_time(param, &timestamp.to_zoned(jiff::tz::TimeZone::system()))
}

/// A size in one of upstream's formats (`cnvFormatFileSize`, one digit).
pub fn size_text(bytes: u64, param: &str) -> String {
    // No (or an unknown) parameter: the configured default.
    known_size_text(bytes, param).unwrap_or_else(|| format::size(bytes))
}

/// As [`size_text`]; `None` for an unknown format.
pub(crate) fn known_size_text(bytes: u64, param: &str) -> Option<String> {
    const BASES: [f64; 4] = [1024.0, 1048576.0, 1073741824.0, 1099511627776.0];
    let (personal, unit) = match param.strip_prefix("PERS") {
        Some(rest) => (true, rest),
        None => (false, param),
    };
    let level = match unit {
        "BYTE" => 0,
        "KILO" => 1,
        "MEGA" => 2,
        "GIGA" => 3,
        "TERA" => 4,
        "FLOAT" => BASES.iter().take_while(|&&b| bytes as f64 >= b).count(),
        _ => return None,
    };
    let units: [&str; 5] = if personal {
        ["B", "KB", "MB", "GB", "TB"]
    } else {
        ["", " K", " M", " G", " T"]
    };
    if level == 0 {
        return Some(format!("{}{}", format::exact_size(bytes), units[0]));
    }
    let value = bytes as f64 / BASES[level - 1];
    Some(format!("{}{}", grouped(value), units[level]))
}

/// `value` with one decimal and grouped thousands (upstream `ffNumber`).
fn grouped(value: f64) -> String {
    let text = format!("{value:.1}");
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, "0"));
    let whole = whole
        .parse::<u64>()
        .map_or_else(|_| whole.to_owned(), format::exact_size);
    format!("{whole}.{fraction}")
}

// --- owner and group names ------------------------------------------------------

static OWNERS: LazyLock<Mutex<HashMap<u32, Arc<str>>>> = LazyLock::new(Default::default);
static GROUPS: LazyLock<Mutex<HashMap<u32, Arc<str>>>> = LazyLock::new(Default::default);

fn cached(
    cache: &Mutex<HashMap<u32, Arc<str>>>,
    id: u32,
    lookup: fn(u32) -> Option<String>,
) -> Arc<str> {
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .entry(id)
        .or_insert_with(|| lookup(id).unwrap_or_else(|| id.to_string()).into())
        .clone()
}

/// The user name of `uid` (its number when unknown), cached.
pub fn owner(uid: u32) -> Arc<str> {
    cached(&OWNERS, uid, dc_platform::users::user_name)
}

/// The group name of `gid` (its number when unknown), cached.
pub fn group(gid: u32) -> Arc<str> {
    cached(&GROUPS, gid, dc_platform::users::group_name)
}

// --- Free Pascal `FormatDateTime` -------------------------------------------------

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

/// Formats `time` with a Free Pascal `FormatDateTime` pattern, the date
/// parameter of upstream's time functions (`{YYYY-MM-DD HH:NN}`).
/// Specifiers are case-insensitive; quoted text is copied.
pub fn format_date_time(pattern: &str, time: &jiff::Zoned) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let upper = pattern.to_uppercase();
    let twelve = upper.contains("AM/PM") || upper.contains("A/P") || upper.contains("AMPM");
    let hour = if twelve {
        match time.hour() % 12 {
            0 => 12,
            h => h,
        }
    } else {
        time.hour()
    };
    let mut out = String::new();
    let mut after_hour = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let run = chars[i..]
            .iter()
            .take_while(|x| x.eq_ignore_ascii_case(&c))
            .count();
        let pad = |n: i64, width: usize| format!("{n:0width$}");
        match c.to_ascii_uppercase() {
            '"' | '\'' => {
                let end = chars[i + 1..]
                    .iter()
                    .position(|&x| x == c)
                    .map_or(chars.len(), |p| i + 1 + p);
                out.extend(&chars[i + 1..end]);
                i = end + 1;
                continue;
            }
            'Y' => {
                let year = i64::from(time.year());
                out += &if run <= 2 {
                    pad(year % 100, 2)
                } else {
                    pad(year, 4)
                };
            }
            'M' if after_hour && run <= 2 => {
                out += &pad(time.minute().into(), run);
            }
            'M' => {
                let month = time.month() as usize;
                out += &match run {
                    1 | 2 => pad(month as i64, run),
                    3 => MONTHS[month - 1][..3].to_owned(),
                    _ => MONTHS[month - 1].to_owned(),
                };
            }
            'D' => {
                let weekday = time.weekday().to_monday_zero_offset() as usize;
                out += &match run {
                    1 | 2 => pad(time.day().into(), run),
                    3 => DAYS[weekday][..3].to_owned(),
                    4 => DAYS[weekday].to_owned(),
                    _ => time.strftime("%Y-%m-%d").to_string(),
                };
            }
            'H' => out += &pad(hour.into(), run.min(2)),
            'N' => out += &pad(time.minute().into(), run.min(2)),
            'S' => out += &pad(time.second().into(), run.min(2)),
            'Z' => {
                let ms = i64::from(time.millisecond());
                out += &if run >= 3 { pad(ms, 3) } else { ms.to_string() };
            }
            'T' => {
                out += &time
                    .strftime(if run == 1 { "%H:%M" } else { "%H:%M:%S" })
                    .to_string();
            }
            'C' => out += &time.strftime("%Y-%m-%d %H:%M:%S").to_string(),
            'A' => {
                let am = time.hour() < 12;
                let rest = &upper[upper.char_indices().nth(i).map_or(0, |(b, _)| b)..];
                let (text, len) = if rest.starts_with("AM/PM") {
                    (if am { "am" } else { "pm" }, 5)
                } else if rest.starts_with("A/P") {
                    (if am { "a" } else { "p" }, 3)
                } else if rest.starts_with("AMPM") {
                    (if am { "AM" } else { "PM" }, 4)
                } else {
                    ("A", 1)
                };
                // Upstream keeps the case of `am/pm` as written.
                let written: String = chars[i..(i + len).min(chars.len())].iter().collect();
                if len > 1 && written.chars().next().is_some_and(char::is_uppercase) {
                    out += &text.to_uppercase();
                } else {
                    out += text;
                }
                i += len;
                continue;
            }
            _ => {
                out.push(c);
                i += 1;
                continue;
            }
        }
        after_hour = c.eq_ignore_ascii_case(&'H');
        i += run;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Row;
    use dc_core::FileEntry;

    fn file(name: &str, size: u64) -> Row {
        Row::new(FileEntry {
            name: name.into(),
            kind: EntryKind::File,
            size,
            modified: None,
            accessed: None,
            created: None,
            mode: Some(0o100644),
            uid: None,
            gid: None,
            attributes: None,
        })
    }

    #[test]
    fn parses_text_and_functions() {
        assert_eq!(
            parse("[DC().GETFILENAMENOEXT{}]"),
            vec![Part::Dc(FileFunction::NameNoExt, String::new())]
        );
        assert_eq!(
            parse("x [DC().GetFileSize{byte}] y"),
            vec![
                Part::Text("x ".into()),
                Part::Dc(FileFunction::Size, "BYTE".into()),
                Part::Text(" y".into()),
            ]
        );
        let field = PluginField::new("audioinfo", "Bit.rate", "kbps");
        assert_eq!(
            parse("[plugin(audioinfo).Bit.rate{kbps}]"),
            vec![Part::Plugin(field)]
        );
        assert_eq!(
            field.name().to_string(),
            "[Plugin(audioinfo).Bit.rate{kbps}]"
        );
        assert_eq!(parse("[Plugin(audioinfo)]"), vec![Part::Other]);
        assert_eq!(parse("[DC().NOSUCH{}]"), vec![Part::Other]);
        // Upstream drops an unclosed function.
        assert_eq!(parse("a[DC().GETFILEEXT"), vec![Part::Text("a".into())]);
    }

    #[test]
    fn column_texts() {
        let row = file("report.txt", 1536);
        let text = |func: &str| {
            ColumnLayout::new(&Column {
                title: String::new(),
                func: func.to_owned(),
                width: 10,
                align: Align::Left,
            })
            .text(RowRef::Entry(&row))
        };
        assert_eq!(text("[DC().GETFILENAME{}]"), "report.txt");
        assert_eq!(text("[DC().GETFILENAMENOEXT{}]"), "report");
        assert_eq!(
            text("[DC().GETFILENAMENOEXT{}].[DC().GETFILEEXT{}]"),
            "report.txt"
        );
        assert_eq!(text("[DC().GETFILESIZE{}]"), "1.5 K");
        assert_eq!(text("[DC().GETFILESIZE{BYTE}]"), "1 536");
        assert_eq!(text("[DC().GETFILESIZE{PERSKILO}]"), "1.5KB");
        assert_eq!(text("[DC().GETFILEATTR{OCTAL}]"), "0644");
        assert_eq!(text("[DC().GETFILEATTR{}]"), "-rw-r--r--");
        assert_eq!(text("[DC().GETFILELINKTO{}]"), "");
    }

    #[test]
    fn sizes_in_upstream_formats() {
        assert_eq!(size_text(500, "FLOAT"), "500");
        assert_eq!(size_text(1_288_490_189, "FLOAT"), "1.2 G");
        assert_eq!(size_text(1_288_490_189, "MEGA"), "1 228.8 M");
        assert_eq!(size_text(1_288_490_189, "PERSFLOAT"), "1.2GB");
        assert_eq!(size_text(12, "PERSBYTE"), "12B");
    }

    #[test]
    fn sort_follows_the_first_sortable_function() {
        let column = |func: &str| {
            ColumnLayout::new(&Column {
                title: String::new(),
                func: func.to_owned(),
                width: 10,
                align: Align::Left,
            })
            .sort
        };
        assert_eq!(column("[DC().GETFILENAMENOEXT{}]"), Some(SortColumn::Name));
        assert_eq!(
            column("[DC().GETFILECOMMENT{}] [DC().GETFILETIME{}]"),
            Some(SortColumn::Modified)
        );
        let field = PluginField::new("x", "y", "");
        assert_eq!(column("[Plugin(x).y{}]"), Some(SortColumn::Plugin(field)));
    }

    #[test]
    fn layouts_fall_back_to_the_first_set_then_the_default() {
        let none = Layouts::new(&[]);
        assert_eq!(none.get("Default").name, "Default");
        assert_eq!(none.get("Default").columns.len(), 5);
        let mut mine = default_set();
        mine.name = "Mine".to_owned();
        mine.columns.truncate(2);
        let layouts = Layouts::new(&[mine]);
        assert_eq!(layouts.get("Unknown").name, "Mine");
        assert_eq!(layouts.get("Mine").columns.len(), 2);
    }

    #[test]
    fn pascal_date_formats() {
        let time: jiff::Zoned = "2026-03-07T14:05:09.042[UTC]".parse().unwrap();
        let f = |p: &str| format_date_time(p, &time);
        assert_eq!(f("YYYY-MM-DD HH:NN"), "2026-03-07 14:05");
        assert_eq!(f("dd.mm.yy hh:mm:ss"), "07.03.26 14:05:09");
        assert_eq!(f("d mmm yyyy"), "7 Mar 2026");
        assert_eq!(f("dddd, mmmm d"), "Saturday, March 7");
        assert_eq!(f("h:nn am/pm"), "2:05 pm");
        assert_eq!(f("hh:nn:ss.zzz"), "14:05:09.042");
        assert_eq!(f("yyyy \"at\" hh"), "2026 at 14");
    }
}
