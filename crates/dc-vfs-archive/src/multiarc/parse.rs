// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Reading what the `List` command writes (upstream `TOutputParser.OnReadLn`,
//! `doublecmd/src/filesources/multiarchive/umultiarchiveutil.pas`; the fixed
//! parser `TMultiArchiveStaticParser`, `umultiarchiveparser.pas`; the
//! dynamic one `TMultiArchiveDynamicParser`,
//! `umultiarchivedynamicparser.pas`).
//!
//! A `Format` line is a picture of an output line; its letters say which
//! column holds what:
//!
//! | letter | field | | letter | field |
//! |---|---|---|---|---|
//! | `n` | name | | `e` | extension |
//! | `z` | size | | `p` | packed size |
//! | `y` | year (2 or 4 digits) | | `t` | month |
//! | `T` | month name (`Jan`) | | `d` | day |
//! | `h` | hour | | `H` | `a`/`p` (12-hour clock) |
//! | `m` | minute | | `s` | second |
//! | `a` | attributes | | `c` | comment |
//! | `*` | a word of any length (moves later columns) | | `?` | any character |
//!
//! `n+` at the end of a line takes the rest of it. Several `Format` lines
//! describe an entry written on several lines. Formats with `+` elsewhere,
//! `$` (blanks), `x` (a blank), `=` or `\` (next line) are read by the
//! dynamic parser, which tries each format on each line instead.
//!
//! Everything is bytes, as upstream: positions count bytes, and names that
//! are not UTF-8 stay as they are.

use std::time::SystemTime;

use super::ini::{MultiArcAddon, form_mode};

/// Unix file type and permission bits (`S_IF*`).
mod unix {
    pub const S_IFMT: u32 = 0o170000;
    pub const S_IFSOCK: u32 = 0o140000;
    pub const S_IFLNK: u32 = 0o120000;
    pub const S_IFBLK: u32 = 0o060000;
    pub const S_IFDIR: u32 = 0o040000;
    pub const S_IFCHR: u32 = 0o020000;
    pub const S_IFIFO: u32 = 0o010000;
}

/// Windows attribute bits (`FILE_ATTRIBUTE_*`).
mod win {
    pub const READONLY: u32 = 0x01;
    pub const HIDDEN: u32 = 0x02;
    pub const SYSTEM: u32 = 0x04;
    pub const DIRECTORY: u32 = 0x10;
    pub const ARCHIVE: u32 = 0x20;
    pub const REPARSE_POINT: u32 = 0x400;
}

/// One entry as the program listed it (upstream `TArchiveItem`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArchiveItem {
    /// The name with its path, `/`-separated; the extension (`e`) is
    /// appended.
    pub name: Vec<u8>,
    /// What a link points to (after ` -> ` in the name).
    pub link: Vec<u8>,
    /// The comment (`c`).
    pub comment: Vec<u8>,
    /// Packed size; -1 if not known.
    pub pack_size: i64,
    /// Size; -1 if not known.
    pub size: i64,
    /// Date and time as written (local time); 0 where not known.
    pub year: u32,
    /// Month 1–12.
    pub month: u32,
    /// Day 1–31.
    pub day: u32,
    /// Hour 0–23.
    pub hour: u32,
    /// Minute.
    pub minute: u32,
    /// Second.
    pub second: u32,
    /// Attributes, Unix or Windows bits as [`AttrKind`] says.
    pub attributes: u32,
}

/// How an addon writes attributes (`FormMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttrKind {
    /// `drwxr-xr-x`; also the default on Unix (upstream `StrToFileAttr`).
    Unix,
    /// Letters: `D`, `R`, `H`, `S`, `A`, `L`.
    Windows,
}

impl AttrKind {
    /// For an addon.
    pub fn of(addon: &MultiArcAddon) -> Self {
        if addon.form_mode & form_mode::UNIX_ATTR != 0 {
            Self::Unix
        } else if addon.form_mode & form_mode::WIN_ATTR != 0 {
            Self::Windows
        } else {
            Self::Unix
        }
    }

    /// Whether `attributes` are those of a directory.
    pub fn is_dir(self, attributes: u32) -> bool {
        match self {
            Self::Unix => attributes & unix::S_IFMT == unix::S_IFDIR,
            Self::Windows => attributes & win::DIRECTORY != 0,
        }
    }

    /// Whether they are those of a symbolic link.
    pub fn is_link(self, attributes: u32) -> bool {
        match self {
            Self::Unix => attributes & unix::S_IFMT == unix::S_IFLNK,
            Self::Windows => attributes & win::REPARSE_POINT != 0,
        }
    }

    /// Whether they are those of a device, pipe or socket.
    pub fn is_special(self, attributes: u32) -> bool {
        match self {
            Self::Unix => matches!(
                attributes & unix::S_IFMT,
                unix::S_IFSOCK | unix::S_IFBLK | unix::S_IFCHR | unix::S_IFIFO
            ),
            Self::Windows => false,
        }
    }

    /// The bits of a directory.
    pub fn directory(self) -> u32 {
        match self {
            Self::Unix => unix::S_IFDIR | 0o755,
            Self::Windows => win::DIRECTORY,
        }
    }

    /// Parses attributes.
    pub fn parse(self, text: &[u8]) -> u32 {
        match self {
            Self::Unix => unix_attributes(text),
            Self::Windows => windows_attributes(text),
        }
    }
}

/// Upstream `UnixStrToFileAttr`: ten characters, as `ls -l`; shorter text
/// means none.
pub fn unix_attributes(text: &[u8]) -> u32 {
    use unix::*;
    if text.len() < 10 {
        return 0;
    }
    let mut mode = match text[0] {
        b'd' => S_IFDIR,
        b'l' => S_IFLNK,
        b's' => S_IFSOCK,
        b'f' => S_IFIFO,
        b'b' => S_IFBLK,
        b'c' => S_IFCHR,
        _ => 0,
    };
    let bits = [
        (1, b'r', 0o400),
        (2, b'w', 0o200),
        (3, b'x', 0o100),
        (4, b'r', 0o040),
        (5, b'w', 0o020),
        (6, b'x', 0o010),
        (7, b'r', 0o004),
        (8, b'w', 0o002),
        (9, b'x', 0o001),
    ];
    for (at, letter, bit) in bits {
        if text[at] == letter {
            mode |= bit;
        }
    }
    match text[3] {
        b'S' => mode |= 0o4000,
        b's' => mode |= 0o4100,
        _ => {}
    }
    match text[6] {
        b'S' => mode |= 0o2000,
        b's' => mode |= 0o2010,
        _ => {}
    }
    match text[9] {
        b'T' => mode |= 0o1000,
        b't' => mode |= 0o1001,
        _ => {}
    }
    mode
}

/// Upstream `WinStrToFileAttr`: each letter anywhere, any case.
pub fn windows_attributes(text: &[u8]) -> u32 {
    let mut attributes = 0;
    for byte in text {
        attributes |= match byte.to_ascii_lowercase() {
            b'd' => win::DIRECTORY,
            b'l' => win::REPARSE_POINT,
            b'r' => win::READONLY,
            b'a' => win::ARCHIVE,
            b'h' => win::HIDDEN,
            b's' => win::SYSTEM,
            _ => 0,
        };
    }
    attributes
}

/// Upstream `YearShortToLong`: `79` is 2079, `80` is 1980.
pub fn year_short_to_long(year: u32) -> u32 {
    match year {
        0..80 => year + 2000,
        80..100 => year + 1900,
        _ => year,
    }
}

/// Upstream `MonthToNumberDef`: `Jan`…`Dec`, any case; 0 for others.
pub fn month_by_name(name: &[u8]) -> u32 {
    const NAMES: [&[u8]; 12] = [
        b"jan", b"feb", b"mar", b"apr", b"may", b"jun", b"jul", b"aug", b"sep", b"oct", b"nov",
        b"dec",
    ];
    let name = trim(name).to_ascii_lowercase();
    NAMES
        .iter()
        .position(|n| *n == name.as_slice())
        .map_or(0, |i| i as u32 + 1)
}

/// Upstream `TwelveToTwentyFour`.
pub fn twelve_to_twenty_four(hour: u32, modifier: &[u8]) -> u32 {
    match modifier.first().map(u8::to_ascii_lowercase) {
        Some(b'a') if hour == 12 => 0,
        Some(b'p') if hour < 12 => hour + 12,
        _ => hour,
    }
}

/// Pascal `Trim`: control characters and blanks at both ends.
pub fn trim(text: &[u8]) -> &[u8] {
    let start = text.iter().position(|b| *b > b' ').unwrap_or(text.len());
    let end = text
        .iter()
        .rposition(|b| *b > b' ')
        .map_or(start, |e| e + 1);
    &text[start..end]
}

/// `StrToIntDef(…, default)` for what the parsers read.
fn to_int(text: &[u8], default: i64) -> i64 {
    std::str::from_utf8(trim(text))
        .ok()
        .and_then(super::ini::parse_int)
        .unwrap_or(default)
}

fn to_u32(text: &[u8]) -> u32 {
    u32::try_from(to_int(text, 0)).unwrap_or(0)
}

/// Pascal `Copy(text, index, count)`, 1-based: clipped to the text.
fn copy(text: &[u8], index: i64, count: i64) -> &[u8] {
    let start = (index.max(1) - 1) as usize;
    if start >= text.len() || count <= 0 {
        return &[];
    }
    let end = start.saturating_add(count as usize).min(text.len());
    &text[start..end]
}

/// Upstream `CleanSize`: trimmed, `SizeStripChars` removed.
fn clean_size(text: &[u8], strip: &str) -> Vec<u8> {
    trim(text)
        .iter()
        .filter(|b| !strip.as_bytes().contains(b))
        .copied()
        .collect()
}

fn size(text: &[u8], strip: &str) -> i64 {
    to_int(&clean_size(text, strip), -1)
}

/// Names as this system writes them (upstream `GetWinFileName` and
/// `GetUnixFileName`): `\` becomes `/` for addons that say they write
/// Windows paths.
fn file_name(addon: &MultiArcAddon, name: &[u8]) -> Vec<u8> {
    if addon.form_mode & form_mode::WIN_PATH != 0 {
        name.iter()
            .map(|b| if *b == b'\\' { b'/' } else { *b })
            .collect()
    } else {
        name.to_vec()
    }
}

/// Upstream `UpdateFileName`: a link's target comes after ` -> `; the
/// extension is appended to the name.
fn finish_name(item: &mut ArchiveItem, ext: &[u8], attrs: AttrKind) {
    if attrs.is_link(item.attributes)
        && let Some(at) = find(&item.name, b" -> ")
    {
        item.link = item.name[at + 4..].to_vec();
        item.name.truncate(at);
    }
    if !ext.is_empty() {
        item.name.push(b'.');
        item.name.extend_from_slice(ext);
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Where a field is (upstream `TKeyPos`).
#[derive(Clone, Copy, Debug, Default)]
struct KeyPos {
    /// The format line; `None` if no line has the field.
    index: Option<usize>,
    /// 1-based column.
    start: i64,
    count: i64,
}

/// The fixed parser: fields at the columns of the format lines.
#[derive(Debug)]
pub struct StaticParser {
    formats: Vec<Vec<u8>>,
    attrs: AttrKind,
    keys: [KeyPos; 14],
    line: usize,
    item: ArchiveItem,
    ext: Vec<u8>,
}

/// The letters in the order of `keys`.
const KEYS: &[u8; 14] = b"enzpytTdhHmsac";

impl StaticParser {
    /// For `addon`'s format lines (upstream `Prepare`).
    pub fn new(addon: &MultiArcAddon) -> Self {
        let formats: Vec<Vec<u8>> = addon.format.iter().map(|f| f.as_bytes().to_vec()).collect();
        let mut keys = [KeyPos::default(); 14];
        for (slot, key) in keys.iter_mut().zip(KEYS) {
            *slot = key_pos(&formats, *key);
        }
        Self {
            formats,
            attrs: AttrKind::of(addon),
            keys,
            line: 0,
            item: new_item(),
            ext: Vec::new(),
        }
    }

    fn key(&self, key: u8) -> KeyPos {
        let i = KEYS.iter().position(|k| *k == key).unwrap_or(0);
        self.keys[i]
    }

    /// Upstream `FixPosition`: every `*` before the field is a word of any
    /// length, which moves the field to the right. Ported with its quirks:
    /// the next `*` is looked for from a position that mixes format and
    /// line columns.
    fn fix_position(&self, text: &[u8], key: KeyPos, format: &[u8]) -> i64 {
        let mut i: i64 = 0;
        let mut shift: i64 = 0;
        let mut result = key.start;
        loop {
            let from = (i + 1).max(1) as usize;
            let next = format
                .get(from - 1..)
                .and_then(|rest| rest.iter().position(|b| *b == b'*'))
                .map_or(0, |p| (p + from) as i64);
            i = next;
            if i == 0 || i >= result {
                return result;
            }
            i += shift;
            let mut k = i;
            let mut c = 0;
            while k >= 1 && (k as usize) <= text.len() && text[k as usize - 1] != b' ' {
                c += 1;
                k += 1;
            }
            shift = if c > 0 { c - 1 } else { 0 };
            result += shift;
        }
    }

    fn value<'t>(&self, text: &'t [u8], key: u8) -> Option<&'t [u8]> {
        let pos = self.key(key);
        if pos.index != Some(self.line) {
            return None;
        }
        let at = self.fix_position(text, pos, &self.formats[self.line]);
        Some(copy(text, at, pos.count))
    }

    /// Takes one line; an entry when its last format line was read
    /// (upstream `AddLine`).
    pub fn add_line(&mut self, addon: &MultiArcAddon, text: &[u8]) -> Option<ArchiveItem> {
        if self.formats.is_empty() {
            return None;
        }
        let strip = addon.size_strip_chars.as_str();
        if let Some(v) = self.value(text, b'e') {
            self.ext = file_name(addon, trim(v));
        }
        if let Some(v) = self.value(text, b'n') {
            self.item.name = file_name(addon, trim(v));
        }
        if let Some(v) = self.value(text, b'z') {
            self.item.size = size(v, strip);
        }
        if let Some(v) = self.value(text, b'p') {
            self.item.pack_size = size(v, strip);
        }
        if let Some(v) = self.value(text, b'y') {
            self.item.year = year_short_to_long(to_u32(v));
        }
        if let Some(v) = self.value(text, b't') {
            self.item.month = to_u32(v);
        }
        if let Some(v) = self.value(text, b'T') {
            self.item.month = month_by_name(v);
        }
        if let Some(v) = self.value(text, b'd') {
            self.item.day = to_u32(v);
        }
        if let Some(v) = self.value(text, b'h') {
            self.item.hour = to_u32(v);
        }
        if let Some(v) = self.value(text, b'H') {
            self.item.hour = twelve_to_twenty_four(self.item.hour, v);
        }
        if let Some(v) = self.value(text, b'm') {
            self.item.minute = to_u32(v);
        }
        if let Some(v) = self.value(text, b's') {
            self.item.second = to_u32(v);
        }
        if let Some(v) = self.value(text, b'a') {
            self.item.attributes = self.attrs.parse(v);
        }
        if let Some(v) = self.value(text, b'c') {
            self.item.comment = trim(v).to_vec();
        }
        self.line += 1;
        if self.line < self.formats.len() {
            return None;
        }
        self.line = 0;
        let mut item = std::mem::replace(&mut self.item, new_item());
        let ext = std::mem::take(&mut self.ext);
        finish_name(&mut item, &ext, self.attrs);
        Some(item)
    }
}

fn new_item() -> ArchiveItem {
    ArchiveItem {
        size: -1,
        pack_size: -1,
        ..ArchiveItem::default()
    }
}

/// Upstream `KeyPos`: the first format line with the letter, its first
/// column, and how many columns it has; `n+` and the like at the end of the
/// line take the rest.
fn key_pos(formats: &[Vec<u8>], key: u8) -> KeyPos {
    for (index, format) in formats.iter().enumerate() {
        let Some(at) = format.iter().position(|b| *b == key) else {
            continue;
        };
        let start = at as i64 + 1;
        let len = format.len() as i64;
        let count = if start == len - 1 && format[format.len() - 1] == b'+' {
            i64::MAX / 2
        } else {
            format[at..].iter().take_while(|b| **b == key).count() as i64
        };
        return KeyPos {
            index: Some(index),
            start,
            count,
        };
    }
    KeyPos::default()
}

/// Upstream `NeedDynamic`: a `+` before the end of a line, or one of `$`,
/// `x`, `=`, `\`.
pub fn needs_dynamic(formats: &[String]) -> bool {
    formats.iter().any(|format| {
        let plus = format.find('+');
        plus.is_some_and(|p| p + 1 < format.len()) || format.contains(['$', 'x', '=', '\\'])
    })
}

/// What one format took from a line (upstream: the fields of
/// `TMultiArchiveDynamicParser`).
#[derive(Debug, Default)]
struct Fields {
    block_size: Vec<u8>,
    pack_block_size: Vec<u8>,
    name: Vec<u8>,
    ext: Vec<u8>,
    day: Vec<u8>,
    month: Vec<u8>,
    month_name: Vec<u8>,
    year: Vec<u8>,
    hour: Vec<u8>,
    hour_modifier: Vec<u8>,
    minute: Vec<u8>,
    second: Vec<u8>,
    size: Vec<u8>,
    pack_size: Vec<u8>,
    attributes: Vec<u8>,
    comment: Vec<u8>,
}

fn size_char(byte: u8, strip: &str) -> bool {
    byte.is_ascii_digit() || strip.as_bytes().contains(&byte)
}

/// Upstream `ParseByMask`: 0 if `mask` does not fit `value`, 1 if it does,
/// 2 if it also took the next line (`\`).
fn parse_by_mask(
    value: &[u8],
    next: &[u8],
    mask: &[u8],
    strip: &str,
    fields: &mut Fields,
) -> usize {
    *fields = Fields::default();
    if value.is_empty() || mask.is_empty() {
        return 0;
    }
    let mut value = value;
    let mut result = 1;
    // 0-based positions here.
    let mut iv: usize = 0;
    let mut im: usize = 0;
    let mut last = b' ';
    while im < mask.len() {
        let mask_char = mask[im];
        if mask_char != b'+' && iv >= value.len() {
            return 0;
        }
        if iv >= value.len() {
            return result;
        }
        let c = value[iv];
        let mut step_value = true;
        match mask_char {
            b'n' => fields.name.push(c),
            b'e' => fields.ext.push(c),
            b'd' => fields.day.push(c),
            b't' => fields.month.push(c),
            b'T' => fields.month_name.push(c),
            b'y' => fields.year.push(c),
            b'h' => fields.hour.push(c),
            b'H' => fields.hour_modifier.push(c),
            b'm' => fields.minute.push(c),
            b's' => fields.second.push(c),
            b'z' => fields.size.push(c),
            b'p' => fields.pack_size.push(c),
            b'a' => fields.attributes.push(c),
            b'c' => fields.comment.push(c),
            b'x' if c != b' ' => return 0,
            b'+' => {
                let mut taken = Vec::new();
                if matches!(last, b'n' | b'e') {
                    if im + 1 == mask.len() {
                        taken.extend_from_slice(&value[iv..]);
                        iv = value.len();
                    } else {
                        while iv < value.len() && value[iv] != b' ' {
                            taken.push(value[iv]);
                            iv += 1;
                        }
                    }
                    match last {
                        b'n' => fields.name.extend(taken),
                        _ => fields.ext.extend(taken),
                    }
                } else {
                    while iv < value.len() && size_char(value[iv], strip) {
                        taken.push(value[iv]);
                        iv += 1;
                    }
                    match last {
                        b'z' => fields.size.extend(taken),
                        b'p' => fields.pack_size.extend(taken),
                        _ => {}
                    }
                }
                step_value = false;
            }
            b'*' => {
                while iv < value.len() && value[iv] != b' ' {
                    iv += 1;
                }
                while iv < value.len() && value[iv] == b' ' {
                    iv += 1;
                }
                step_value = false;
            }
            b'$' => {
                while iv < value.len() && matches!(value[iv], b' ' | b'\t') {
                    iv += 1;
                }
                step_value = false;
            }
            b'=' => {
                // `z=512`: sizes are in blocks of 512 bytes. Upstream looks
                // for the digits at the `=` itself and finds none; here they
                // are taken from after it.
                let mut digits = Vec::new();
                while im + 1 < mask.len() && mask[im + 1].is_ascii_digit() {
                    digits.push(mask[im + 1]);
                    im += 1;
                }
                match last {
                    b'z' => fields.block_size = digits,
                    b'p' => fields.pack_block_size = digits,
                    _ => {}
                }
                // `last` stays the size letter.
                im += 1;
                continue;
            }
            b'\\' => {
                value = next;
                iv = 0;
                result = 2;
                im += 1;
                last = mask_char;
                continue;
            }
            // `?` and any other character: one character of the line.
            _ => {}
        }
        if step_value {
            iv += 1;
        }
        im += 1;
        last = mask_char;
    }
    result
}

/// Upstream `CheckValues`: whether the fields make sense.
fn check_values(fields: &Fields, strip: &str) -> bool {
    if fields.name.is_empty() {
        return false;
    }
    let in_range = |text: &[u8], low: i64, high: i64| {
        text.is_empty() || (low..=high).contains(&to_int(text, -1))
    };
    if !in_range(&fields.day, 1, 31)
        || !in_range(&fields.month, 1, 12)
        || !in_range(&fields.hour, 0, 24)
        || !in_range(&fields.minute, 0, 59)
        || !in_range(&fields.second, 0, 59)
    {
        return false;
    }
    if let Some(first) = fields.hour_modifier.first()
        && !matches!(first, b'a' | b'A' | b'p' | b'P')
    {
        return false;
    }
    if !trim(&fields.size).iter().all(|b| size_char(*b, strip)) {
        return false;
    }
    if !fields.month_name.is_empty() && month_by_name(&fields.month_name) == 0 {
        return false;
    }
    if !fields.year.is_empty() {
        let year = trim(&fields.year);
        let x = to_int(year, -1);
        let fits = match year.len() {
            4 => x > 1900 && x < 2100,
            2 => (0..=99).contains(&x),
            3 => (100..=110).contains(&x),
            _ => false,
        };
        if x == -1 || !fits {
            return false;
        }
    }
    true
}

/// Upstream `FillRecord`.
fn fill_record(addon: &MultiArcAddon, fields: &Fields, attrs: AttrKind) -> ArchiveItem {
    let strip = addon.size_strip_chars.as_str();
    let mut item = ArchiveItem {
        name: file_name(addon, &fields.name),
        pack_size: size(&fields.pack_size, strip),
        size: size(&fields.size, strip),
        year: year_short_to_long(to_u32(&fields.year)),
        month: to_u32(&fields.month),
        day: to_u32(&fields.day),
        hour: to_u32(&fields.hour),
        minute: to_u32(&fields.minute),
        second: to_u32(&fields.second),
        attributes: attrs.parse(&fields.attributes),
        comment: fields.comment.clone(),
        link: Vec::new(),
    };
    if !fields.month_name.is_empty() {
        item.month = month_by_name(&fields.month_name);
    }
    if !fields.hour_modifier.is_empty() {
        item.hour = twelve_to_twenty_four(item.hour, &fields.hour_modifier);
    }
    if !fields.block_size.is_empty() && item.size >= 0 {
        item.size = item.size.saturating_mul(to_int(&fields.block_size, 1));
    }
    if !fields.pack_block_size.is_empty() && item.pack_size >= 0 {
        item.pack_size = item
            .pack_size
            .saturating_mul(to_int(&fields.pack_block_size, 1));
    }
    let ext = file_name(addon, &fields.ext);
    finish_name(&mut item, &ext, attrs);
    item
}

/// Upstream `ParseLines`: each line against each format, the first that
/// fits wins; lines no format fits are left out.
pub fn parse_dynamic(addon: &MultiArcAddon, lines: &[Vec<u8>]) -> Vec<ArchiveItem> {
    let attrs = AttrKind::of(addon);
    let strip = addon.size_strip_chars.as_str();
    let masks: Vec<&[u8]> = addon.format.iter().map(|f| f.as_bytes()).collect();
    let mut fields = Fields::default();
    let mut items = Vec::new();
    let mut n = 0;
    while n < lines.len() {
        let next: &[u8] = lines.get(n + 1).map_or(&[], Vec::as_slice);
        let mut x = 0;
        for mask in &masks {
            x = parse_by_mask(&lines[n], next, mask, strip, &mut fields);
            if x > 0 && check_values(&fields, strip) {
                items.push(fill_record(addon, &fields, attrs));
                break;
            }
        }
        n += 1;
        // As upstream: the result of the last format tried counts.
        if x > 1 {
            n += x - 1;
        }
    }
    items
}

/// Upstream `CheckOut`: `^text` at the start of the line, else anywhere.
pub fn check_out(pattern: &str, line: &[u8]) -> bool {
    match pattern.strip_prefix('^') {
        Some(start) => line.starts_with(start.as_bytes()),
        None => find(line, pattern.as_bytes()).is_some(),
    }
}

/// Upstream `TOutputParser`: the lines between `Start` and `End`, without
/// blank ones and `IgnoreString`s, to the parser the formats want.
#[derive(Debug)]
pub struct OutputParser<'a> {
    addon: &'a MultiArcAddon,
    started: bool,
    ended: bool,
    fixed: Option<StaticParser>,
    lines: Vec<Vec<u8>>,
    items: Vec<ArchiveItem>,
}

impl<'a> OutputParser<'a> {
    /// For `addon`.
    pub fn new(addon: &'a MultiArcAddon) -> Self {
        let fixed = (!needs_dynamic(&addon.format)).then(|| StaticParser::new(addon));
        Self {
            addon,
            started: false,
            ended: false,
            fixed,
            lines: Vec::new(),
            items: Vec::new(),
        }
    }

    /// Whether the `End` line was seen.
    pub fn ended(&self) -> bool {
        self.ended
    }

    /// Takes one line of output, without its line end (upstream `OnReadLn`).
    pub fn line(&mut self, line: &[u8]) {
        if self.ended || trim(line).is_empty() {
            return;
        }
        let addon = self.addon;
        if !self.started && addon.start.is_empty() {
            self.started = true;
        }
        if !self.started {
            self.started = check_out(&addon.start, line);
            return;
        }
        if !addon.end.is_empty() && check_out(&addon.end, line) {
            self.ended = true;
            return;
        }
        if addon.ignore_strings.iter().any(|s| check_out(s, line)) {
            return;
        }
        match &mut self.fixed {
            Some(parser) => {
                if let Some(item) = parser.add_line(addon, line) {
                    self.items.push(item);
                }
            }
            None => self.lines.push(line.to_vec()),
        }
    }

    /// The entries (upstream `OnProcessExit`, `ParseLines`).
    pub fn finish(mut self) -> Vec<ArchiveItem> {
        if self.fixed.is_none() {
            self.items = parse_dynamic(self.addon, &self.lines);
        }
        self.items
    }
}

impl ArchiveItem {
    /// The time as local time, if the date is there (upstream `CreateFile`:
    /// none without month or day).
    pub fn modified(&self) -> Option<SystemTime> {
        if self.month == 0 || self.day == 0 {
            return None;
        }
        let civil = jiff::civil::DateTime::new(
            i16::try_from(self.year).ok()?,
            i8::try_from(self.month).ok()?,
            i8::try_from(self.day).ok()?,
            i8::try_from(self.hour).ok()?,
            i8::try_from(self.minute).ok()?,
            i8::try_from(self.second).ok()?,
            0,
        )
        .ok()?;
        let zoned = civil.to_zoned(jiff::tz::TimeZone::system()).ok()?;
        Some(SystemTime::from(zoned.timestamp()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addon(formats: &[&str], form_mode: i32) -> MultiArcAddon {
        MultiArcAddon {
            name: "test".into(),
            format: formats.iter().map(|f| f.to_string()).collect(),
            form_mode,
            ..MultiArcAddon::default()
        }
    }

    fn parse(addon: &MultiArcAddon, output: &str) -> Vec<ArchiveItem> {
        let mut parser = OutputParser::new(addon);
        for line in output.lines() {
            parser.line(line.as_bytes());
        }
        parser.finish()
    }

    fn names(items: &[ArchiveItem]) -> Vec<String> {
        items
            .iter()
            .map(|i| String::from_utf8_lossy(&i.name).into_owned())
            .collect()
    }

    /// The 7Z addon of the shipped file.
    fn seven() -> MultiArcAddon {
        let list = super::super::ini::MultiArcList::defaults();
        list.addons[0].clone()
    }

    #[test]
    fn helpers() {
        assert_eq!(year_short_to_long(79), 2079);
        assert_eq!(year_short_to_long(80), 1980);
        assert_eq!(year_short_to_long(2024), 2024);
        assert_eq!(month_by_name(b"Mar"), 3);
        assert_eq!(month_by_name(b"DEC"), 12);
        assert_eq!(month_by_name(b"xyz"), 0);
        assert_eq!(twelve_to_twenty_four(12, b"am"), 0);
        assert_eq!(twelve_to_twenty_four(3, b"P"), 15);
        assert_eq!(twelve_to_twenty_four(12, b"pm"), 12);
        assert_eq!(unix_attributes(b"drwxr-xr-x"), 0o40755);
        assert_eq!(unix_attributes(b"lrwxrwxrwx"), 0o120777);
        assert_eq!(unix_attributes(b"-rwsr-sr-t"), 0o7755);
        assert_eq!(unix_attributes(b"-rwSr-Sr-T"), 0o7644);
        assert_eq!(unix_attributes(b"-rw"), 0);
        assert_eq!(windows_attributes(b"D...."), win::DIRECTORY);
        assert_eq!(windows_attributes(b"..HSA"), 0x26);
        assert_eq!(windows_attributes(b"rl"), 0x401);
        assert_eq!(copy(b"abcdef", 0, 2), b"ab");
        assert_eq!(copy(b"abcdef", 5, 100), b"ef");
        assert_eq!(copy(b"abc", 9, 1), b"");
        assert_eq!(trim(b"\t x \r"), b"x");
        assert!(check_out("^--", b"-- x"));
        assert!(!check_out("^--", b" -- x"));
        assert!(check_out("listed:", b"  12 files listed: 3"));
    }

    /// A line as `format` pictures it: each run of a letter holds its
    /// value (sizes right-aligned), other letters are blanks, the rest is
    /// copied; a value for a letter followed by `+` is appended whole.
    fn fill(format: &str, values: &[(char, &str)]) -> String {
        let chars: Vec<char> = format.chars().collect();
        let mut out = String::new();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            let run = chars[i..].iter().take_while(|x| **x == c).count();
            let value = values.iter().find(|(k, _)| *k == c).map(|(_, v)| *v);
            if c.is_ascii_alphabetic() || c == '?' {
                let value = value.unwrap_or("");
                if chars.get(i + run) == Some(&'+') {
                    out.push_str(value);
                    i += run + 1;
                    continue;
                }
                assert!(value.len() <= run, "{value} does not fit {c}");
                if matches!(c, 'z' | 'p') {
                    out.push_str(&format!("{value:>run$}"));
                } else {
                    out.push_str(&format!("{value:<run$}"));
                }
            } else {
                for _ in 0..run {
                    out.push(c);
                }
            }
            i += run;
        }
        out
    }

    #[test]
    fn seven_zip_listing() {
        let f = &seven().format[0];
        let row = |date: [&str; 6], attr, size, packed, name| {
            let [y, t, d, h, m, s] = date;
            let line = fill(
                f,
                &[
                    ('y', y),
                    ('t', t),
                    ('d', d),
                    ('h', h),
                    ('m', m),
                    ('s', s),
                    ('a', attr),
                    ('z', size),
                    ('p', packed),
                    ('n', name),
                ],
            );
            // 7-Zip writes dashes and colons in the date.
            if y.is_empty() {
                line
            } else {
                format!("{y}-{t}-{d} {h}:{m}:{s}{}", &line[19..])
            }
        };
        let rows = [
            row(
                ["2026", "12", "21", "16", "02", "33"],
                "D....",
                "0",
                "0",
                "a dir",
            ),
            row(
                ["2026", "12", "21", "16", "02", "33"],
                "....A",
                "3",
                "11",
                "a dir/f 1.txt",
            ),
            row(
                ["2026", "01", "02", "03", "04", "05"],
                "....A",
                "1234567890",
                "",
                "a dir/  spaced  ",
            ),
            row(["", "", "", "", "", ""], "....A", "2", "", "no date"),
        ];
        assert_eq!(
            rows[0],
            "2026-12-21 16:02:33 D....            0            0  a dir"
        );
        let output = format!(
            "7-Zip 26.00 (x64) : Copyright (c) 1999-2026 Igor Pavlov : 2026-02-12\n\n\
             --\nPath = /tmp/x.7z\n\n   Date      Time    Attr         Size   Compressed  Name\n\
             ------------------- ----- ------------ ------------  ------------------------\n\
             {}\n\
             ------------------- ----- ------------ ------------  ------------------------\n\
             2026-12-21 16:02:33                  7           11  3 files, 2 folders\n",
            rows.join("\n")
        );
        let items = parse(&seven(), &output);
        assert_eq!(
            names(&items),
            ["a dir", "a dir/f 1.txt", "a dir/  spaced", "no date"]
        );
        let attrs = AttrKind::Windows;
        assert!(attrs.is_dir(items[0].attributes));
        assert!(!attrs.is_dir(items[1].attributes));
        assert_eq!((items[1].size, items[1].pack_size), (3, 11));
        assert_eq!((items[2].size, items[2].pack_size), (1_234_567_890, -1));
        assert_eq!((items[2].year, items[2].month, items[2].day), (2026, 1, 2));
        assert_eq!((items[2].hour, items[2].minute, items[2].second), (3, 4, 5));
        assert!(items[2].modified().is_some());
        assert_eq!(items[3].modified(), None);
    }

    #[test]
    fn arj_listing_over_several_lines() {
        let list = super::super::ini::MultiArcList::defaults();
        let arj = &list.addons[3];
        let details = |size, packed, y, t, d, attr| {
            fill(
                &arj.format[1],
                &[
                    ('?', " 11 UNIX"),
                    ('z', size),
                    ('p', packed),
                    ('y', y),
                    ('t', t),
                    ('d', d),
                    ('h', "13"),
                    ('m', "45"),
                    ('s', "10"),
                    ('a', attr),
                ],
            )
        };
        let output = format!(
            "ARJ32 v 3.15, Copyright (c) 1998-2004, ARJ Software Russia.\n\
             Processing archive: test.arj\n\
             ------------ ---------- ---------- ----- -----------------\n\
             001) docs/read me.txt\n{}\n          24-03-15 13:45:10\n          24-03-15\n\
             002) b.bin\n{}\n x\n y\n\
             ------------ ---------- ---------- -----\n     2 files      12445       6889 0.554\n",
            details("12345", "6789", "24", "03", "15", "-rw-r-"),
            details("100", "100", "99", "12", "31", "")
        );
        let items = parse(arj, &output);
        assert_eq!(names(&items), ["docs/read me.txt", "b.bin"]);
        assert_eq!((items[0].size, items[0].pack_size), (12345, 6789));
        assert_eq!((items[0].year, items[0].month, items[0].day), (2024, 3, 15));
        assert_eq!(
            (items[0].hour, items[0].minute, items[0].second),
            (13, 45, 10)
        );
        assert_eq!(items[1].year, 1999);
        // Six columns of attributes are too few for `ls -l` letters: none,
        // as upstream.
        assert_eq!(items[0].attributes, 0);
    }

    #[test]
    fn rar_like_listing_with_names_by_month() {
        // A RAR 2 style addon: the name on its own line, then the details;
        // sizes with thousands separators, the month by name, 12-hour time.
        let formats = [
            " n+",
            "zzzzzzzzzzzz pppppppppppp dd-TTT-yy hh:mmH aaaaaaaaaa",
        ];
        let rar = MultiArcAddon {
            start: "^-----".into(),
            end: "^-----".into(),
            size_strip_chars: ",".into(),
            ignore_strings: vec!["skip me".into()],
            ..addon(&formats, form_mode::UNIX_ATTR)
        };
        let details = |size, packed, d, t, y, h, m, mh, attr| {
            fill(
                formats[1],
                &[
                    ('z', size),
                    ('p', packed),
                    ('d', d),
                    ('T', t),
                    ('y', y),
                    ('h', h),
                    ('m', m),
                    ('H', mh),
                    ('a', attr),
                ],
            )
        };
        let output = format!(
            "header\n------------------------------------------------\n\
             \x20dir/file one.txt\n{}\n skip me please\n \
             link -> target\n{}\n\n sub\n{}\n\
             ------------------------------------------------\n not an entry\n{}\n",
            details(
                "12,345,678",
                "1,234",
                "07",
                "Mar",
                "24",
                "01",
                "30",
                "p",
                "-rw-r--r--"
            ),
            details("0", "0", "31", "Dec", "79", "12", "00", "a", "lrwxrwxrwx"),
            details("0", "0", "01", "jan", "80", "11", "59", "a", "drwxr-xr-x"),
            details("1", "1", "01", "Jan", "80", "11", "59", "a", "-rw-r--r--"),
        );
        let items = parse(&rar, &output);
        assert_eq!(names(&items), ["dir/file one.txt", "link", "sub"]);
        assert_eq!((items[0].size, items[0].pack_size), (12_345_678, 1234));
        assert_eq!(
            (items[0].month, items[0].hour, items[0].minute),
            (3, 13, 30)
        );
        assert_eq!(items[0].attributes, 0o644);
        assert_eq!(items[1].link, b"target");
        assert_eq!((items[1].year, items[1].hour), (2079, 0));
        assert!(AttrKind::Unix.is_link(items[1].attributes));
        assert!(AttrKind::Unix.is_dir(items[2].attributes));
        assert_eq!((items[2].year, items[2].month), (1980, 1));
    }

    #[test]
    fn lha_like_listing_with_words_of_any_length() {
        // `*`: the permission column of `lha l`, then fixed columns after.
        let lha = MultiArcAddon {
            start: "^----------".into(),
            end: "^----------".into(),
            ..addon(&["* zzzzzzz pppppp dd ttt yyyy n+"], 0)
        };
        let rest = |z, p, d, t, y, n| {
            fill(
                &lha.format[0][1..],
                &[('z', z), ('p', p), ('d', d), ('t', t), ('y', y), ('n', n)],
            )
        };
        let output = format!(
            "PERMISSION  UID  GID    PACKED    SIZE  RATIO     STAMP           NAME\n\
             ---------- ----------- ------- ------ ---------- ------------ ----------\n\
             [generic]{}\n-rw-r--r--{}\n\
             ---------- ----------- ------- ------ ---------- ------------ ----------\n",
            rest("200", "150", "12", "1", "2024", "short.txt"),
            rest("300", "250", "13", "2", "2023", "dir/name with spaces"),
        );
        let items = parse(&lha, &output);
        assert_eq!(names(&items), ["short.txt", "dir/name with spaces"]);
        assert_eq!(items[0].size, 200);
        assert_eq!(items[1].pack_size, 250);
        assert_eq!((items[1].day, items[1].month, items[1].year), (13, 2, 2023));
    }

    #[test]
    fn extension_column_and_windows_paths() {
        let a = addon(&["nnnnnnnn eee zzzz"], form_mode::WIN_PATH);
        let items = parse(&a, "dir\\file txt   12\nnoext        3\n");
        assert_eq!(names(&items), ["dir/file.txt", "noext"]);
        assert_eq!(items[0].size, 12);
    }

    #[test]
    fn names_that_are_not_utf8() {
        let seven = seven();
        let mut parser = OutputParser::new(&seven);
        parser.line(b"-------------------");
        parser.line(b"2026-12-21 16:02:33 ....A            3           11  caf\xe9.txt");
        let items = parser.finish();
        assert_eq!(items[0].name, b"caf\xe9.txt");
    }

    #[test]
    fn dynamic_zpaq_listing() {
        let list = super::super::ini::MultiArcList::defaults();
        let zpaq = &list.addons[4];
        assert!(needs_dynamic(&zpaq.format));
        let output = "\
zpaq v7.15 journaling archiver, compiled Aug 17 2016
x.zpaq: 1 versions, 3 files, 3 fragments, 0.001046 MB

- 2024-05-06 07:08:09         1234  A     docs/read me.txt
- 2024-05-06 07:08:10            0 D      docs/
- 2024-05-06 07:08:11           12  A     b
not a line
            1246 (0.000 MB) of 1246 (0.000 MB) in 3 files shown
";
        let items = parse(zpaq, output);
        assert_eq!(names(&items), ["docs/read me.txt", "docs/", "b"]);
        assert_eq!(items[0].size, 1234);
        assert_eq!((items[2].minute, items[2].second), (8, 11));
    }

    #[test]
    fn dynamic_masks_blanks_next_lines_and_blocks() {
        let a = MultiArcAddon {
            size_strip_chars: ".".into(),
            ..addon(&["n+\\z+$dd.tt.yyyy", "x*$z=512+ n+"], 0)
        };
        let lines: Vec<Vec<u8>> = [
            // `\` needs a character left on the line.
            "first_name.txt -",
            "1.024   01.02.2024",
            " anything   4 blocks.bin",
            "bad",
        ]
        .iter()
        .map(|l| l.as_bytes().to_vec())
        .collect();
        let items = parse_dynamic(&a, &lines);
        assert_eq!(names(&items), ["first_name.txt", "blocks.bin"]);
        assert_eq!(items[0].size, 1024);
        assert_eq!((items[0].day, items[0].month, items[0].year), (1, 2, 2024));
        assert_eq!(items[1].size, 4 * 512);
    }

    #[test]
    fn no_start_means_from_the_first_line() {
        let a = addon(&["zzzz n+"], 0);
        let items = parse(&a, "  12 a\n\n   3 b c\n");
        assert_eq!(names(&items), ["a", "b c"]);
    }
}
