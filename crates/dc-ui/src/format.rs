// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Column texts: sizes, times, attributes (upstream `cnvFormatFileSize`,
//! `doublecmd/src/udcutils.pas`, default `fsfFloat` with one digit, and
//! `FormatUnixAttributes`).

use std::{
    sync::{PoisonError, RwLock},
    time::SystemTime,
};

/// The user's formats for dates and sizes (`[files-view]`): used in every
/// window, and read for every row.
struct Formats {
    date: String,
    size: String,
    brackets: bool,
}

static FORMATS: RwLock<Formats> = RwLock::new(Formats {
    date: String::new(),
    size: String::new(),
    brackets: true,
});

/// Takes the formats from the settings.
pub fn configure(settings: &dc_config::FilesView) {
    let mut formats = FORMATS.write().unwrap_or_else(PoisonError::into_inner);
    *formats = Formats {
        date: settings.date_format.trim().to_owned(),
        size: settings.size_format.clone(),
        brackets: settings.dir_brackets,
    };
}

/// A directory's name (upstream `gDirBrackets`).
pub fn dir_name(name: &str) -> String {
    let formats = FORMATS.read().unwrap_or_else(PoisonError::into_inner);
    match formats.brackets {
        true => format!("[{name}]"),
        false => name.to_owned(),
    }
}

/// A size as upstream's default "float" format shows it: bytes below 1 KiB,
/// then one decimal with K, M, G, T (base 1024).
pub fn size(bytes: u64) -> String {
    let formats = FORMATS.read().unwrap_or_else(PoisonError::into_inner);
    match formats.size.as_str() {
        "" | "FLOAT" => float_size(bytes),
        other => crate::columns::known_size_text(bytes, other).unwrap_or_else(|| float_size(bytes)),
    }
}

fn float_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["K", "M", "G", "T"];
    if bytes < 1024 {
        return bytes.to_string();
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// Bytes with thousands separators, for the status line.
pub fn exact_size(bytes: u64) -> String {
    let digits = bytes.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// A time in the local time zone, in the user's format or as
/// `YYYY-MM-DD HH:MM`.
pub fn time(time: Option<SystemTime>) -> String {
    let Some(time) = time else {
        return String::new();
    };
    let Ok(timestamp) = jiff::Timestamp::try_from(time) else {
        return String::new();
    };
    let zoned = timestamp.to_zoned(jiff::tz::TimeZone::system());
    let formats = FORMATS.read().unwrap_or_else(PoisonError::into_inner);
    match formats.date.as_str() {
        "" => zoned.strftime("%Y-%m-%d %H:%M").to_string(),
        pattern => crate::columns::format_date_time(pattern, &zoned),
    }
}

/// A time in the local time zone as `YYYY-MM-DD HH:MM:SS` (the
/// properties dialog).
pub fn time_seconds(time: Option<SystemTime>) -> Option<String> {
    let timestamp = jiff::Timestamp::try_from(time?).ok()?;
    let zoned = timestamp.to_zoned(jiff::tz::TimeZone::system());
    Some(zoned.strftime("%Y-%m-%d %H:%M:%S").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(size(0), "0");
        assert_eq!(size(1023), "1023");
        assert_eq!(size(1536), "1.5 K");
        assert_eq!(size(5 * 1024 * 1024 * 1024), "5.0 G");
        assert_eq!(exact_size(1234567), "1 234 567");
        assert_eq!(exact_size(123), "123");
    }
}
