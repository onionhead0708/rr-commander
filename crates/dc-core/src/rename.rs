// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Multi-rename: new names from masks (upstream `TfrmMultiRename`,
//! `doublecmd/src/fmultirename.pas`: `FreshText`, `sReplace`,
//! `sHandleFormatString`, `sReplaceXX`, `ApplyStyle`). No I/O here.
//!
//! The name and extension masks are text with `[…]` placeholders:
//! `[N]` name, `[N3]` its 3rd character, `[N2,3]` 3 characters from the
//! 2nd, `[N2:5]` characters 2 to 5 (negative counts from the end), `[E]`
//! the extension (same ranges), `[A]` the full path (`/` replaced by `.`),
//! `[P-1]` the parent folder's name (`[P1]` the first folder from the
//! root), `[C]` the counter (`[C10]` starting at 10), `[G]` a GUID,
//! `[[]` and `[]]` brackets, and anything else a date/time format of the
//! modification time (`[YYYY]-[MM]-[DD]`, `[hh]-[nn]-[ss]`, `[MMM]`,
//! `[DDDD]`). Then find/replace (plain, `|` for several pairs, or a
//! regular expression with `$1`), then the name and extension styles.
//!
//! `[V]` and `[V:name]` are variables: the window asks for their values
//! when renaming ([`RenameRules::variable_names`],
//! [`Renamer::with_variables`]); without a value they stay as typed, as
//! in upstream's preview. A list of names (loaded from a file, the
//! clipboard or an editor; [`parse_names`]) replaces the masks
//! ([`Renamer::with_names`]); find/replace and styles still apply.
//!
//! `[=Plugin(name).field{unit}]` and `[=DC().GETFILESIZE{}]` are column
//! functions: the window finds their values out
//! ([`RenameRules::functions`], [`Renamer::with_functions`]); until then
//! they stay as typed. Month and day names are English.

use std::{collections::HashMap, path::Path, time::SystemTime};

use regex::{NoExpand, Regex};

/// Upper/lower case of the name or extension (upstream `ApplyStyle`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Style {
    /// As it is.
    #[default]
    Keep,
    /// UPPERCASE.
    Upper,
    /// lowercase.
    Lower,
    /// First letter of the first word upper case, the rest lower.
    FirstUpper,
    /// First letter of every word upper case, the rest lower.
    EveryWordUpper,
}

impl Style {
    /// All, in upstream's order (`cbNameMaskStyle` items; presets store
    /// the index).
    pub const ALL: [Self; 5] = [
        Self::Keep,
        Self::Upper,
        Self::Lower,
        Self::FirstUpper,
        Self::EveryWordUpper,
    ];

    /// From upstream's index; unknown ones keep the case.
    pub fn from_index(index: usize) -> Self {
        Self::ALL.get(index).copied().unwrap_or_default()
    }

    /// Its index in [`Self::ALL`].
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&s| s == self).unwrap_or(0)
    }
}

/// The renaming rules (upstream's form fields).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameRules {
    /// The name mask (`[N]`).
    pub name_mask: String,
    /// The extension mask (`[E]`); empty for no extension.
    pub ext_mask: String,
    /// Text to find; `|` separates several when not a regex.
    pub find: String,
    /// Replacement; `|` separates several when not a regex.
    pub replace: String,
    /// `find` is a regular expression.
    pub regex: bool,
    /// `$1` in the replacement refers to groups (regex only).
    pub use_substitutions: bool,
    /// Match case when finding.
    pub case_sensitive: bool,
    /// Replace only the first match.
    pub only_first: bool,
    /// Find and replace in the extension too.
    pub include_ext: bool,
    /// Style of the name.
    pub name_style: Style,
    /// Style of the extension.
    pub ext_style: Style,
    /// Counter start (`[C]`).
    pub counter_start: i64,
    /// Counter step.
    pub counter_step: i64,
    /// Counter digits (zero padded).
    pub counter_width: usize,
    /// Put in place of `/` in `[A]` and variables (upstream
    /// `gMulRenInvalidCharReplacement`).
    pub invalid_char: String,
}

impl Default for RenameRules {
    /// Upstream `cm_ResetAll`.
    fn default() -> Self {
        Self {
            name_mask: "[N]".into(),
            ext_mask: "[E]".into(),
            find: String::new(),
            replace: String::new(),
            regex: false,
            use_substitutions: true,
            case_sensitive: false,
            only_first: false,
            include_ext: false,
            name_style: Style::Keep,
            ext_style: Style::Keep,
            counter_start: 1,
            counter_step: 1,
            counter_width: 1,
            invalid_char: ".".into(),
        }
    }
}

impl RenameRules {
    /// The variables of both masks, each once, in order: `[V]` is
    /// "Variable" (upstream `rsSimpleWordVariable`), `[V:x]` is `x`.
    pub fn variable_names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for mask in [&self.name_mask, &self.ext_mask] {
            for format in placeholders(mask) {
                if let Some(name) = variable_name(format)
                    && !names.contains(&name)
                {
                    names.push(name);
                }
            }
        }
        names
    }
}

impl RenameRules {
    /// The column functions in both masks, each once, without `[=` and `]`.
    pub fn functions(&self) -> Vec<String> {
        let mut functions: Vec<String> = Vec::new();
        for mask in [&self.name_mask, &self.ext_mask] {
            for format in placeholders(mask) {
                if let Some(function) = format.strip_prefix('=')
                    && !functions.iter().any(|f| f == function)
                {
                    functions.push(function.to_owned());
                }
            }
        }
        functions
    }
}

/// The text inside each `[…]` of `mask` (upstream `sReplace`'s scan).
fn placeholders(mask: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = mask;
    while let Some(start) = rest.find('[') {
        let Some(len) = rest[start + 1..].find(']') else {
            break;
        };
        out.push(&rest[start + 1..start + 1 + len]);
        rest = &rest[start + 2 + len..];
    }
    out
}

/// The variable a placeholder names (upstream `sReplaceVariable`).
fn variable_name(format: &str) -> Option<String> {
    format.strip_prefix('V')?;
    // Without a colon (`[V]`, also `[Vx]`) upstream takes "Variable".
    Some(match format.find(':') {
        Some(colon) => format[colon + 1..].to_owned(),
        None => "Variable".to_owned(),
    })
}

/// A names list as upstream's `TStringList.Text` reads it: lines split
/// at LF or CR LF, a final line end ends the last line. It must have
/// one line per file (upstream `LoadNamesFromList`).
pub fn parse_names(text: &str, count: usize) -> Result<Vec<String>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut names: Vec<String> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned())
        .collect();
    if text.is_empty() || text.ends_with('\n') {
        names.pop();
    }
    if names.len() == count {
        Ok(names)
    } else {
        Err(format!(
            "The list has {} lines, it should have {count} (one per file)",
            names.len()
        ))
    }
}

/// One file to rename.
#[derive(Clone, Debug)]
pub struct RenameItem {
    /// Its current name.
    pub name: String,
    /// Its directory.
    pub dir: std::path::PathBuf,
    /// Its modification time, for date masks.
    pub modified: Option<SystemTime>,
}

/// The rules cannot be used.
#[derive(Debug, thiserror::Error)]
#[error("invalid regular expression: {0}")]
pub struct RenameError(String);

/// Prepared rules.
pub struct Renamer {
    rules: RenameRules,
    /// Find patterns (one for a regex; one per `|` part otherwise).
    finds: Vec<(Regex, String)>,
    /// Values of `[V:x]` variables.
    variables: HashMap<String, String>,
    functions: HashMap<(usize, String), String>,
    /// Names used instead of the masks, one per item.
    names: Option<Vec<String>>,
}

/// `name` split into name and extension with its dot; a leading dot is
/// not an extension (upstream `ExtractFileExt` on Unix).
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    }
}

fn chars_range(text: &str, from: i64, to: i64) -> String {
    // 1-based inclusive, clamped.
    let from = from.max(1) as usize;
    if to < from as i64 {
        return String::new();
    }
    text.chars()
        .skip(from - 1)
        .take(to as usize - from + 1)
        .collect()
}

/// Upstream `sReplaceXX`: `X`, `Xn`, `Xn,m`, `Xn:m`.
fn part(format: &str, text: &str) -> String {
    let spec = &format[1..];
    if spec.is_empty() {
        return text.to_owned();
    }
    let len = text.chars().count() as i64;
    let num = |s: &str, default: i64| s.trim().parse::<i64>().unwrap_or(default);
    let (from, to) = if let Some((a, b)) = spec.split_once(':') {
        let (mut from, mut to) = (num(a, 1), num(b, i64::from(i16::MAX)));
        if from < 0 {
            from += len + 1;
        }
        if to < 0 {
            to += len + 1;
        }
        if to < from {
            std::mem::swap(&mut from, &mut to);
        }
        (from, to)
    } else if let Some((a, b)) = spec.split_once(',') {
        let from = num(a, 1);
        let count = num(b, i64::from(i16::MAX)).abs();
        if from >= 0 {
            (from, from + count - 1)
        } else {
            let to = len + from + 1;
            ((to - count + 1).max(1), to)
        }
    } else {
        let mut from = num(spec, 1);
        if from < 0 {
            from += len + 1;
        }
        (from, from)
    };
    chars_range(text, from, to)
}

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

/// Upstream `FormatDateTime` for the date/time masks: runs of `y`, `m`,
/// `d`, `h`, `n`, `s`, `z` (case-insensitive); quoted text and other
/// characters as they are.
fn format_time(format: &str, time: SystemTime) -> String {
    let Ok(timestamp) = jiff::Timestamp::try_from(time) else {
        return format.to_owned();
    };
    let t = timestamp.to_zoned(jiff::tz::TimeZone::system());
    let chars: Vec<char> = format.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '"' || c == '\'' {
            let end = chars[i + 1..]
                .iter()
                .position(|&q| q == c)
                .map_or(chars.len(), |p| i + 1 + p);
            out.extend(&chars[i + 1..end]);
            i = end + 1;
            continue;
        }
        let lower = c.to_ascii_lowercase();
        let run = chars[i..]
            .iter()
            .take_while(|&&x| x.to_ascii_lowercase() == lower)
            .count();
        let two = |v: i64| format!("{v:02}");
        let text = match lower {
            'y' if run <= 2 => two(i64::from(t.year()) % 100),
            'y' => format!("{:04}", t.year()),
            'm' => match run {
                1 => t.month().to_string(),
                2 => two(t.month().into()),
                3 => MONTHS[t.month() as usize - 1][..3].to_owned(),
                _ => MONTHS[t.month() as usize - 1].to_owned(),
            },
            'd' => {
                let day = DAYS[t.weekday().to_monday_zero_offset() as usize];
                match run {
                    1 => t.day().to_string(),
                    2 => two(t.day().into()),
                    3 => day[..3].to_owned(),
                    _ => day.to_owned(),
                }
            }
            'h' if run == 1 => t.hour().to_string(),
            'h' => two(t.hour().into()),
            'n' if run == 1 => t.minute().to_string(),
            'n' => two(t.minute().into()),
            's' if run == 1 => t.second().to_string(),
            's' => two(t.second().into()),
            'z' => format!("{:03}", t.millisecond()),
            _ => chars[i..i + run].iter().collect(),
        };
        out.push_str(&text);
        i += run;
    }
    out
}

/// Upstream `IsLetter`: ASCII letters and anything non-ASCII.
fn is_letter(c: char) -> bool {
    c.is_ascii_alphabetic() || !c.is_ascii()
}

fn first_upper(text: &str) -> String {
    let lower = text.to_lowercase();
    let mut chars = lower.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn apply_style(text: &str, style: Style) -> String {
    match style {
        Style::Keep => text.to_owned(),
        Style::Upper => text.to_uppercase(),
        Style::Lower => text.to_lowercase(),
        Style::FirstUpper => {
            let lower = text.to_lowercase();
            match lower.char_indices().find(|&(_, c)| is_letter(c)) {
                Some((at, _)) => format!("{}{}", &lower[..at], first_upper(&lower[at..])),
                None => lower,
            }
        }
        Style::EveryWordUpper => {
            // Each word with the separator after it (upstream splits at the
            // first non-letter, keeping it with the word).
            let lower = text.to_lowercase();
            let mut out = String::new();
            let mut rest = lower.as_str();
            while !rest.is_empty() {
                let end = rest
                    .char_indices()
                    .find(|&(_, c)| !is_letter(c))
                    .map_or(rest.len(), |(i, c)| i + c.len_utf8());
                out.push_str(&first_upper(&rest[..end]));
                rest = &rest[end..];
            }
            out
        }
    }
}

/// Upstream `sReplaceBadChars` (`gMulRenInvalidCharReplacement`): what a file
/// name must not have.
fn replace_bad_chars(text: &str, with: &str) -> String {
    #[cfg(windows)]
    const BAD: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];
    #[cfg(not(windows))]
    const BAD: &[char] = &['/'];
    text.replace(BAD, with)
}

fn guid() -> String {
    format!("{{{}}}", uuid::Uuid::new_v4().to_string().to_uppercase())
}

impl Renamer {
    /// Checks the rules.
    pub fn new(rules: RenameRules) -> Result<Self, RenameError> {
        let mut finds = Vec::new();
        if !rules.find.is_empty() {
            let case = if rules.case_sensitive { "" } else { "(?i)" };
            if rules.regex {
                let regex = Regex::new(&format!("{case}{}", rules.find))
                    .map_err(|err| RenameError(err.to_string()))?;
                finds.push((regex, rules.replace.clone()));
            } else {
                let replaces: Vec<&str> = rules.replace.split('|').collect();
                for (i, find) in rules.find.split('|').enumerate() {
                    if find.is_empty() {
                        continue;
                    }
                    let regex = Regex::new(&format!("{case}{}", regex::escape(find)))
                        .map_err(|err| RenameError(err.to_string()))?;
                    let replace = replaces[i.min(replaces.len() - 1)].to_owned();
                    finds.push((regex, replace));
                }
            }
        }
        Ok(Self {
            rules,
            finds,
            variables: HashMap::new(),
            functions: HashMap::new(),
            names: None,
        })
    }

    /// Fills `[V:x]` with these values (upstream asks for them when
    /// renaming); others stay as typed.
    pub fn with_variables(mut self, variables: HashMap<String, String>) -> Self {
        self.variables = variables;
        self
    }

    /// Fills `[=function]` with these values, by the index of the item and
    /// the function; others stay as typed.
    pub fn with_functions(mut self, values: HashMap<(usize, String), String>) -> Self {
        self.functions = values;
        self
    }

    /// Uses these names (one per item, by index) instead of the masks
    /// (upstream `FNames`).
    pub fn with_names(mut self, names: Option<Vec<String>>) -> Self {
        self.names = names;
        self
    }

    /// The rules.
    pub fn rules(&self) -> &RenameRules {
        &self.rules
    }

    fn counter(&self, start: i64, index: usize) -> String {
        let value = start + self.rules.counter_step * index as i64;
        let digits = format!(
            "{:0width$}",
            value.unsigned_abs(),
            width = self.rules.counter_width
        );
        if value < 0 {
            format!("-{digits}")
        } else {
            digits
        }
    }

    /// Upstream `sHandleFormatString`.
    fn placeholder(&self, format: &str, item: &RenameItem, index: usize) -> String {
        let Some(first) = format.chars().next() else {
            return String::new();
        };
        let (stem, ext) = split_ext(&item.name);
        let ext = ext.strip_prefix('.').unwrap_or(ext);
        match first {
            '[' | ']' => format.to_owned(),
            'N' => part(format, stem),
            'E' => part(format, ext),
            'A' => {
                let full = item.dir.join(&item.name);
                replace_bad_chars(
                    &part(format, &full.to_string_lossy()),
                    &self.rules.invalid_char,
                )
            }
            'G' => guid(),
            'C' => {
                let start = format[1..].parse().unwrap_or(self.rules.counter_start);
                self.counter(start, index)
            }
            'P' => {
                let index: i64 = format[1..].parse().unwrap_or(0);
                // Upstream: (Path + ' ').Split('/') with the last part blank.
                let path = format!(
                    "{}/ ",
                    item.dir
                        .to_string_lossy()
                        .trim_end_matches(std::path::is_separator)
                );
                let mut dirs: Vec<&str> = path.split(std::path::is_separator).collect();
                let high = dirs.len() - 1;
                dirs[high] = "";
                let at = if index < 0 {
                    (high as i64 + index).max(0) as usize
                } else {
                    (index as usize).min(high)
                };
                dirs[at].to_owned()
            }
            'V' => match variable_name(format).and_then(|name| self.variables.get(&name)) {
                Some(value) => replace_bad_chars(value, &self.rules.invalid_char),
                None => format!("[{format}]"),
            },
            '=' => match self.functions.get(&(index, format[1..].to_owned())) {
                Some(value) => replace_bad_chars(value, &self.rules.invalid_char),
                None => format!("[{format}]"),
            },
            _ => match item.modified {
                Some(time) => format_time(format, time),
                None => String::new(),
            },
        }
    }

    /// Upstream `sReplace`: every `[…]` of `mask` filled in (the same
    /// scan as [`placeholders`]).
    fn fill(&self, mask: &str, item: &RenameItem, index: usize) -> String {
        let mut out = String::new();
        let mut rest = mask;
        while let Some(start) = rest.find('[') {
            let Some(len) = rest[start + 1..].find(']') else {
                break;
            };
            out.push_str(&rest[..start]);
            out.push_str(&self.placeholder(&rest[start + 1..start + 1 + len], item, index));
            rest = &rest[start + 2 + len..];
        }
        out.push_str(rest);
        out
    }

    fn find_replace(&self, text: &str) -> String {
        let mut text = text.to_owned();
        let substitute = self.rules.regex && self.rules.use_substitutions;
        for (regex, replace) in &self.finds {
            let limit = if self.rules.only_first { 1 } else { 0 };
            text = if substitute {
                regex.replacen(&text, limit, replace.as_str()).into_owned()
            } else {
                regex.replacen(&text, limit, NoExpand(replace)).into_owned()
            };
        }
        text
    }

    /// The new name of `item`, the `index`-th of the list (upstream
    /// `FreshText`).
    pub fn new_name(&self, item: &RenameItem, index: usize) -> String {
        let mut result = match self.names.as_ref().and_then(|names| names.get(index)) {
            Some(name) => name.clone(),
            None => {
                let name = self.fill(&self.rules.name_mask, item, index);
                let ext = self.fill(&self.rules.ext_mask, item, index);
                if ext.is_empty() {
                    name
                } else {
                    format!("{name}.{ext}")
                }
            }
        };
        if !self.finds.is_empty() {
            result = if self.rules.include_ext {
                self.find_replace(&result)
            } else {
                let (stem, ext) = split_ext(&result);
                format!("{}{ext}", self.find_replace(stem))
            };
        }
        let (stem, ext) = split_ext(&result);
        format!(
            "{}{}",
            apply_style(stem, self.rules.name_style),
            apply_style(ext, self.rules.ext_style)
        )
    }

    /// New names for all `items`. Names that come out the same in one
    /// directory get " (1)", " (2)", … (upstream asks first, then does
    /// this); the flag says whether that happened.
    pub fn new_names(&self, items: &[RenameItem]) -> (Vec<String>, bool) {
        let mut taken = std::collections::HashSet::new();
        let mut duplicates = false;
        let names = items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let mut name = self.new_name(item, index);
                if !taken.insert(item.dir.join(&name)) {
                    duplicates = true;
                    let (stem, ext) = split_ext(&name);
                    let (stem, ext) = (stem.to_owned(), ext.to_owned());
                    for k in 1.. {
                        let candidate = format!("{stem} ({k}){ext}");
                        if taken.insert(item.dir.join(&candidate)) {
                            name = candidate;
                            break;
                        }
                    }
                }
                name
            })
            .collect();
        (names, duplicates)
    }
}

/// Whether `name` can be a file name here (not empty, no `/`, not `.`
/// or `..`).
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && Path::new(name).file_name().is_some_and(|n| n == name)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn item(name: &str) -> RenameItem {
        RenameItem {
            name: name.into(),
            dir: "/home/u/Photos/2024".into(),
            modified: None,
        }
    }

    fn rename(rules: RenameRules, name: &str) -> String {
        Renamer::new(rules).unwrap().new_name(&item(name), 0)
    }

    fn masks(name: &str, ext: &str) -> RenameRules {
        RenameRules {
            name_mask: name.into(),
            ext_mask: ext.into(),
            ..RenameRules::default()
        }
    }

    #[test]
    fn functions_are_filled_in_once_they_are_known() {
        let rules = RenameRules {
            name_mask: "[=Plugin(a).Title{}] [C] [=x][=Plugin(a).Title{}]".into(),
            ext_mask: "[=x]".into(),
            ..RenameRules::default()
        };
        assert_eq!(rules.functions(), ["Plugin(a).Title{}", "x"]);
        let item = |name: &str| RenameItem {
            name: name.into(),
            dir: "/d".into(),
            modified: None,
        };
        let items = [item("a"), item("b")];
        let values = HashMap::from([
            ((0, "Plugin(a).Title{}".to_owned()), "AC/DC".to_owned()),
            ((0, "x".to_owned()), String::new()),
            ((1, "x".to_owned()), "e".to_owned()),
        ]);
        let renamer = Renamer::new(rules).unwrap().with_functions(values);
        assert_eq!(
            renamer.new_names(&items).0,
            [
                "AC.DC 1 AC.DC",
                "[=Plugin(a).Title{}] 2 e[=Plugin(a).Title{}].e"
            ]
        );
    }

    #[test]
    fn name_and_extension_ranges_like_upstream() {
        let r = |mask: &str| rename(masks(mask, ""), "abcdefgh.txt");
        assert_eq!(r("[N]"), "abcdefgh");
        assert_eq!(r("[N3]"), "c");
        assert_eq!(r("[N-1]"), "h");
        assert_eq!(r("[N2,3]"), "bcd");
        assert_eq!(r("[N-3,2]"), "ef");
        assert_eq!(r("[N2:4]"), "bcd");
        assert_eq!(r("[N-3:-1]"), "fgh");
        assert_eq!(r("[N5:2]"), "bcde");
        assert_eq!(r("x[[]y[]]"), "x[y]");
        assert_eq!(r("[N"), "[N", "an unclosed bracket stays");
        assert_eq!(rename(masks("[N]", "[E2:3]"), "a.tar"), "a.ar");
        assert_eq!(rename(RenameRules::default(), ".bashrc"), ".bashrc");
        assert_eq!(rename(RenameRules::default(), "noext"), "noext");
    }

    #[test]
    fn path_full_name_counter_and_guid() {
        assert_eq!(rename(masks("[P-1]_[N]", "[E]"), "a.jpg"), "2024_a.jpg");
        assert_eq!(rename(masks("[P1]", ""), "a.jpg"), "home");
        assert_eq!(
            rename(masks("[A]", ""), "a.jpg"),
            ".home.u.Photos.2024.a.jpg"
        );
        let rules = RenameRules {
            counter_start: 8,
            counter_step: 2,
            counter_width: 3,
            ..masks("img[C]", "[E]")
        };
        let renamer = Renamer::new(rules).unwrap();
        assert_eq!(renamer.new_name(&item("x.jpg"), 0), "img008.jpg");
        assert_eq!(renamer.new_name(&item("x.jpg"), 2), "img012.jpg");
        let renamer = Renamer::new(masks("[C5]", "")).unwrap();
        assert_eq!(renamer.new_name(&item("x"), 1), "6");
        let g = rename(masks("[G]", ""), "x");
        assert_eq!((g.len(), &g[..1], &g[37..]), (38, "{", "}"));
        assert_eq!(rename(masks("[V:x]", ""), "x"), "[V:x]");
    }

    #[test]
    fn dates_from_the_modification_time() {
        let tz = jiff::tz::TimeZone::system();
        let at = jiff::civil::date(2024, 3, 7)
            .at(9, 5, 4, 0)
            .to_zoned(tz)
            .unwrap();
        let item = RenameItem {
            modified: Some(SystemTime::from(at.timestamp())),
            ..item("x.jpg")
        };
        let renamer = Renamer::new(masks(
            "[YYYY]-[MM]-[DD] [hh]-[nn]-[ss] [Y][M][D] [MMM] [DDDD]",
            "[E]",
        ))
        .unwrap();
        assert_eq!(
            renamer.new_name(&item, 0),
            "2024-03-07 09-05-04 2437 Mar Thursday.jpg"
        );
        let renamer = Renamer::new(masks("[YYYY-MM-DD 'at' h]", "")).unwrap();
        assert_eq!(renamer.new_name(&item, 0), "2024-03-07 at 9");
        let none = Renamer::new(masks("[YYYY]x", "")).unwrap();
        assert_eq!(none.new_name(&self::item("y"), 0), "x");
        let _ = Duration::ZERO;
    }

    #[test]
    fn find_and_replace_plain_several_and_regex() {
        let find = |find: &str, replace: &str| RenameRules {
            find: find.into(),
            replace: replace.into(),
            ..RenameRules::default()
        };
        assert_eq!(rename(find("a", "o"), "banana.tar"), "bonono.tar");
        assert_eq!(
            rename(find("A", "o"), "banana.tar"),
            "bonono.tar",
            "ignores case"
        );
        let case = RenameRules {
            case_sensitive: true,
            ..find("A", "o")
        };
        assert_eq!(rename(case, "banana.tar"), "banana.tar");
        let first = RenameRules {
            only_first: true,
            ..find("a", "o")
        };
        assert_eq!(rename(first, "banana.tar"), "bonana.tar");
        assert_eq!(
            rename(find("a", "o"), "x.tar"),
            "x.tar",
            "extension untouched"
        );
        let ext = RenameRules {
            include_ext: true,
            ..find("a", "o")
        };
        assert_eq!(rename(ext, "x.tar"), "x.tor");
        assert_eq!(rename(find("b|n", "B|N"), "banana"), "BaNaNa");
        assert_eq!(
            rename(find("b|n", "_"), "banana"),
            "_a_a_a",
            "last replacement repeats"
        );
        let regex = RenameRules {
            regex: true,
            ..find(r"(\d+)-(\d+)", "$2-$1")
        };
        assert_eq!(rename(regex.clone(), "img 12-34.jpg"), "img 34-12.jpg");
        let literal = RenameRules {
            use_substitutions: false,
            ..regex
        };
        assert_eq!(rename(literal, "img 12-34.jpg"), "img $2-$1.jpg");
        let bad = RenameRules {
            regex: true,
            ..find("(", "")
        };
        assert!(Renamer::new(bad).is_err());
    }

    #[test]
    fn styles_like_upstream() {
        let style = |name, ext| RenameRules {
            name_style: name,
            ext_style: ext,
            ..RenameRules::default()
        };
        assert_eq!(
            rename(style(Style::Upper, Style::Lower), "My file.JPG"),
            "MY FILE.jpg"
        );
        assert_eq!(
            rename(style(Style::FirstUpper, Style::Keep), "  hello WORLD.txt"),
            "  Hello world.txt"
        );
        assert_eq!(
            rename(
                style(Style::EveryWordUpper, Style::FirstUpper),
                "the quick-brown fox.TXT"
            ),
            "The Quick-Brown Fox.Txt"
        );
        assert_eq!(
            rename(style(Style::EveryWordUpper, Style::Keep), "2nd file"),
            "2Nd File"
        );
    }

    #[test]
    fn duplicates_get_numbers_and_names_are_checked() {
        let renamer = Renamer::new(masks("same", "[E]")).unwrap();
        let items = [item("a.txt"), item("b.txt"), item("c.txt"), item("d.md")];
        let (names, duplicates) = renamer.new_names(&items);
        assert!(duplicates);
        assert_eq!(
            names,
            ["same.txt", "same (1).txt", "same (2).txt", "same.md"]
        );
        let (_, duplicates) = Renamer::new(RenameRules::default())
            .unwrap()
            .new_names(&items);
        assert!(!duplicates);
        assert!(is_valid_name("a b"));
        for bad in ["", ".", "..", "a/b"] {
            assert!(!is_valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn variables_names_lists_and_style_indexes() {
        let rules = masks("[V:Album] - [N] [V]", "[V:Album]");
        assert_eq!(rules.variable_names(), ["Album", "Variable"]);
        assert_eq!(
            rename(rules.clone(), "a.mp3"),
            "[V:Album] - a [V].[V:Album]"
        );
        let values = HashMap::from([
            ("Album".to_owned(), "AC/DC".to_owned()),
            ("Variable".to_owned(), "x".to_owned()),
        ]);
        let renamer = Renamer::new(rules).unwrap().with_variables(values);
        assert_eq!(renamer.new_name(&item("a.mp3"), 0), "AC.DC - a x.AC.DC");

        assert_eq!(parse_names("a\nb\n", 2).unwrap(), ["a", "b"]);
        assert_eq!(parse_names("a\r\nb", 2).unwrap(), ["a", "b"]);
        assert_eq!(parse_names("a\n\n", 2).unwrap(), ["a", ""]);
        assert!(parse_names("a\nb\nc", 2).is_err());
        assert!(parse_names("", 1).is_err());
        let rules = RenameRules {
            find: "o".into(),
            replace: "0".into(),
            name_style: Style::Upper,
            ..RenameRules::default()
        };
        let renamer = Renamer::new(rules)
            .unwrap()
            .with_names(Some(vec!["one.txt".into(), "two.txt".into()]));
        let (names, _) = renamer.new_names(&[item("x"), item("y")]);
        assert_eq!(
            names,
            ["0NE.txt", "TW0.txt"],
            "find/replace and styles apply"
        );

        assert_eq!(Style::from_index(4), Style::EveryWordUpper);
        assert_eq!(Style::from_index(9), Style::Keep);
        assert_eq!(Style::Lower.index(), 2);
    }
}
