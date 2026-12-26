// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! `LazUtf8` and `Char`: text in UTF-8 for scripts, as Lua 5.1 knows only
//! bytes.

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE};
use mlua::{Function, IntoLua, Lua, LuaString, Table};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory as _};

use super::{Bytes, Int, MaybeInt};

const BOM: &[u8] = b"\xef\xbb\xbf";

/// The characters of `text`; bytes that are no UTF-8 are one each.
fn chars(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    text.utf8_chunks().flat_map(|chunk| {
        let valid = chunk.valid();
        let ends = valid.char_indices().map(|(at, c)| at..at + c.len_utf8());
        ends.map(|range| &valid.as_bytes()[range])
            .chain(chunk.invalid().chunks(1))
    })
}

/// `UTF8Pos`: the first character of `search` in `text` from the character
/// `start` on, counted from 1; 0 if it is not there.
fn position(search: &[u8], text: &[u8], start: i64) -> usize {
    let Ok(start) = usize::try_from(start) else {
        return 0;
    };
    if search.is_empty() || start == 0 {
        return 0;
    }
    let from: usize = chars(text).take(start - 1).map(<[u8]>::len).sum();
    let found = text[from..]
        .windows(search.len())
        .position(|part| part == search);
    found.map_or(0, |at| start + chars(&text[from..from + at]).count())
}

/// `UTF8Copy`: `count` characters from `start` on, counted from 1.
fn copy(text: &[u8], start: i64, count: i64) -> Vec<u8> {
    let (Ok(start), Ok(count)) = (usize::try_from(start - 1), usize::try_from(count)) else {
        return Vec::new();
    };
    chars(text)
        .skip(start)
        .take(count)
        .flatten()
        .copied()
        .collect()
}

/// Changes what is UTF-8 and leaves the rest.
pub(super) fn map_valid(text: &[u8], change: impl Fn(&str) -> String) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for chunk in text.utf8_chunks() {
        out.extend(change(chunk.valid()).bytes());
        out.extend(chunk.invalid());
    }
    out
}

/// `NormalizeEncoding`: `UTF-8` and `utf8` are the same.
fn normalized(name: &[u8]) -> String {
    let name = String::from_utf8_lossy(name).to_lowercase();
    name.replace('-', "")
}

/// The encoding with a normalized name of upstream. The system's is UTF-8.
fn encoding(name: &str) -> Option<&'static Encoding> {
    let label = match name {
        "" | "default" | "ansi" | "oem" | "utf8" | "utf8bom" => return Some(UTF_8),
        "utf16le" | "ucs2le" => return Some(UTF_16LE),
        "utf16be" | "ucs2be" => return Some(UTF_16BE),
        "cp866" => "ibm866".to_owned(),
        "cp932" => "shift_jis".to_owned(),
        "cp936" => "gbk".to_owned(),
        "cp949" => "euc-kr".to_owned(),
        "cp950" => "big5".to_owned(),
        "koi8r" => "koi8-r".to_owned(),
        "koi8u" => "koi8-u".to_owned(),
        name => match (name.strip_prefix("cp"), name.strip_prefix("iso8859")) {
            (Some(number), _) => format!("windows-{number}"),
            (_, Some(number)) => format!("iso-8859-{number}"),
            _ => name.to_owned(),
        },
    };
    Encoding::for_label(label.as_bytes())
}

/// Upstream's normalized name of an encoding.
fn upstream_name(encoding: &'static Encoding) -> String {
    match encoding.name() {
        "IBM866" => "cp866".into(),
        "Shift_JIS" => "cp932".into(),
        "GBK" | "gb18030" => "cp936".into(),
        "EUC-KR" => "cp949".into(),
        "Big5" => "cp950".into(),
        name => normalized(name.as_bytes()).replace("windows", "cp"),
    }
}

/// `ConvertEncoding`: with an unknown encoding the text stays as it is.
/// Characters the target does not have become `?`.
fn convert(text: Vec<u8>, from: &[u8], to: &[u8]) -> Vec<u8> {
    let (from, to) = (normalized(from), normalized(to));
    let (Some(source), Some(target)) = (encoding(&from), encoding(&to)) else {
        return text;
    };
    if from == to {
        return text;
    }
    let decoded = match &*from {
        "utf8bom" => source.decode_with_bom_removal(&text).0,
        _ => source.decode_without_bom_handling(&text).0,
    };
    if target == UTF_16LE || target == UTF_16BE {
        let bytes = match target == UTF_16LE {
            true => u16::to_le_bytes,
            false => u16::to_be_bytes,
        };
        return decoded.encode_utf16().flat_map(bytes).collect();
    }
    let mut out = if to == "utf8bom" {
        BOM.to_vec()
    } else {
        Vec::new()
    };
    if target == UTF_8 {
        out.extend(decoded.bytes());
        return out;
    }
    let (encoded, _, unmappable) = target.encode(&decoded);
    if !unmappable {
        return encoded.into_owned();
    }
    for c in decoded.chars() {
        let mut buffer = [0; 4];
        match target.encode(c.encode_utf8(&mut buffer)) {
            (_, _, true) => out.push(b'?'),
            (encoded, ..) => out.extend(&*encoded),
        }
    }
    out
}

/// `DetectEncoding`
fn detect(text: &[u8]) -> String {
    if text.starts_with(BOM) {
        return "utf8bom".into();
    }
    if text.starts_with(b"\xff\xfe") {
        return "utf16le".into();
    }
    if text.starts_with(b"\xfe\xff") {
        return "utf16be".into();
    }
    // The last character may be cut off.
    if std::str::from_utf8(text).map_or_else(|err| err.error_len().is_none(), |_| true) {
        return "utf8".into();
    }
    let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
    detector.feed(text, true);
    upstream_name(detector.guess(None, Utf8Detection::Deny))
}

pub(super) fn utf8_table(lua: &Lua) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    let set = |name: &str, function: mlua::Result<Function>| table.set(name, function?);
    set(
        "Pos",
        lua.create_function(
            |_, (Bytes(search), Bytes(text), MaybeInt(start)): (Bytes, Bytes, MaybeInt)| {
                Ok(position(&search, &text, start.unwrap_or(1)))
            },
        ),
    )?;
    // An iterator over characters and their places in bytes.
    set(
        "Next",
        lua.create_function(|lua, Bytes(text): Bytes| {
            let mut at = 0;
            lua.create_function_mut(move |lua, ()| {
                let Some(next) = chars(&text[at..]).next() else {
                    return Ok((None, None));
                };
                let place = at + 1;
                at += next.len();
                Ok((Some(place), Some(lua.create_string(next)?)))
            })
        }),
    )?;
    set(
        "Copy",
        lua.create_function(
            |lua, (Bytes(text), Int(start), Int(count)): (Bytes, Int, Int)| {
                lua.create_string(copy(&text, start, count))
            },
        ),
    )?;
    set(
        "Length",
        lua.create_function(|_, Bytes(text): Bytes| Ok(chars(&text).count())),
    )?;
    set(
        "UpperCase",
        lua.create_function(|lua, Bytes(text): Bytes| {
            lua.create_string(map_valid(&text, str::to_uppercase))
        }),
    )?;
    set(
        "LowerCase",
        lua.create_function(|lua, Bytes(text): Bytes| {
            lua.create_string(map_valid(&text, str::to_lowercase))
        }),
    )?;
    set(
        "ConvertEncoding",
        lua.create_function(
            |lua,
             (Bytes(text), Bytes(from), Bytes(to)): (Bytes, Bytes, Bytes)|
             -> mlua::Result<LuaString> {
                lua.create_string(convert(text, &from, &to))
            },
        ),
    )?;
    set(
        "DetectEncoding",
        lua.create_function(|_, Bytes(text): Bytes| Ok(detect(&text))),
    )?;
    Ok(table)
}

/// The category of the UTF-16 unit `index`, counted from 1, or of the pair
/// that starts there; `None` if there is none.
fn category(text: &[u8], index: i64) -> Option<GeneralCategory> {
    let units: Vec<u16> = String::from_utf8_lossy(text).encode_utf16().collect();
    let rest = units.get(usize::try_from(index.checked_sub(1)?).ok()?..)?;
    let first = char::decode_utf16(rest.iter().copied()).next()?;
    Some(first.map_or(GeneralCategory::Surrogate, |c| c.general_category()))
}

/// The place in Free Pascal's `TUnicodeCategory`.
fn category_number(category: GeneralCategory) -> i32 {
    use GeneralCategory::*;
    match category {
        Control => 0,
        Format => 1,
        Unassigned => 2,
        PrivateUse => 3,
        Surrogate => 4,
        LowercaseLetter => 5,
        ModifierLetter => 6,
        OtherLetter => 7,
        TitlecaseLetter => 8,
        UppercaseLetter => 9,
        SpacingMark => 10,
        EnclosingMark => 11,
        NonspacingMark => 12,
        DecimalNumber => 13,
        LetterNumber => 14,
        OtherNumber => 15,
        ConnectorPunctuation => 16,
        DashPunctuation => 17,
        ClosePunctuation => 18,
        FinalPunctuation => 19,
        InitialPunctuation => 20,
        OtherPunctuation => 21,
        OpenPunctuation => 22,
        CurrencySymbol => 23,
        ModifierSymbol => 24,
        MathSymbol => 25,
        OtherSymbol => 26,
        LineSeparator => 27,
        ParagraphSeparator => 28,
        SpaceSeparator => 29,
    }
}

pub(super) fn char_table(lua: &Lua) -> mlua::Result<Table> {
    fn add<R: IntoLua>(
        lua: &Lua,
        table: &Table,
        name: &str,
        test: impl Fn(GeneralCategory) -> R + 'static,
    ) -> mlua::Result<()> {
        let function = move |_: &Lua, (Bytes(text), MaybeInt(index)): (Bytes, MaybeInt)| {
            Ok(category(&text, index.unwrap_or(1)).map(&test))
        };
        table.set(name, lua.create_function(function)?)
    }
    use GeneralCategory::*;
    let is_letter = |category| {
        matches!(
            category,
            UppercaseLetter | LowercaseLetter | TitlecaseLetter | ModifierLetter | OtherLetter
        )
    };
    let table = lua.create_table()?;
    add(lua, &table, "IsLower", |c| c == LowercaseLetter)?;
    add(lua, &table, "IsUpper", |c| c == UppercaseLetter)?;
    add(lua, &table, "IsDigit", |c| c == DecimalNumber)?;
    add(lua, &table, "IsLetter", is_letter)?;
    add(lua, &table, "IsLetterOrDigit", move |c| {
        is_letter(c) || c == DecimalNumber
    })?;
    add(lua, &table, "GetUnicodeCategory", category_number)?;
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn characters() {
        let text = "aä€b€".as_bytes();
        assert_eq!(chars(text).count(), 5);
        assert_eq!(chars(b"a\xff\xc3b").count(), 4);
        let pos = |search: &str, start| position(search.as_bytes(), text, start);
        assert_eq!((pos("€", 1), pos("€", 3), pos("€", 4)), (3, 3, 5));
        assert_eq!((pos("x", 1), pos("a", 2), pos("a", 99)), (0, 0, 0));
        assert_eq!((pos("", 1), pos("a", 0), pos("a", -1)), (0, 0, 0));
        assert_eq!(copy(text, 2, 2), "ä€".as_bytes());
        assert_eq!(copy(text, 5, 99), "€".as_bytes());
        assert!(copy(text, 0, 2).is_empty() && copy(text, 1, -1).is_empty());
        assert_eq!(map_valid(b"a\xffb", str::to_uppercase), b"A\xffB");
    }

    #[test]
    fn encodings() {
        let cyrillic = "Привет, как дела? Это обычный русский текст.";
        let cp1251 = convert(cyrillic.into(), b"UTF-8", b"CP1251");
        assert_eq!(cp1251.len(), cyrillic.chars().count());
        assert_eq!(detect(&cp1251), "cp1251");
        assert_eq!(convert(cp1251, b"cp1251", b"utf8"), cyrillic.as_bytes());
        let utf16 = convert("aä".into(), b"utf-8", b"UTF-16LE");
        assert_eq!(utf16, [0x61, 0, 0xe4, 0]);
        assert_eq!(convert(utf16, b"utf16le", b"utf8"), "aä".as_bytes());
        assert_eq!(convert("a€б".into(), b"utf8", b"iso-8859-1"), b"a\x80?");
        assert_eq!(
            convert("ä".into(), b"utf8", b"utf8bom"),
            b"\xef\xbb\xbf\xc3\xa4"
        );
        assert_eq!(convert("ä".into(), b"utf8", b"nonsense"), "ä".as_bytes());
        for name in ["cp866", "koi8r", "iso88592", "cp1252", "cp932", "cp950"] {
            assert_eq!(upstream_name(encoding(name).unwrap()), name);
        }
        let detected: Vec<_> = [
            &b""[..],
            b"abc",
            b"ab\xc3",
            b"\xef\xbb\xbfa",
            b"\xff\xfea\0",
        ]
        .map(detect)
        .into();
        assert_eq!(detected, ["utf8", "utf8", "utf8", "utf8bom", "utf16le"]);
    }

    #[test]
    fn categories() {
        use GeneralCategory::*;
        let text = "aÄ1 😀".as_bytes();
        let all: Vec<_> = (0..=7).map(|index| category(text, index)).collect();
        assert_eq!(
            all,
            [
                None,
                Some(LowercaseLetter),
                Some(UppercaseLetter),
                Some(DecimalNumber),
                Some(SpaceSeparator),
                Some(OtherSymbol),
                Some(Surrogate),
                None
            ]
        );
    }
}
