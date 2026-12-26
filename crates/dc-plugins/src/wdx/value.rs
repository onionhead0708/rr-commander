// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What a content plugin says about a file (upstream
//! `TPluginWDX.CallContentGetValue` and `CallContentGetValueV`,
//! `doublecmd/src/uwdxmodule.pas`).

use std::{
    cmp::Ordering,
    time::{Duration, SystemTime},
};

use crate::{contents::system_time, header::from_windows_time, wdx::wire::RawValue};

/// 1 January 10000 as `FILETIME`: later ones are not times.
const MAX_FILE_TIME: u64 = 2_650_467_744_000_000_000;

/// A date as the plugin gave it, in local time; always a valid one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    /// 1 to 9999.
    pub year: u16,
    /// 1 to 12.
    pub month: u8,
    /// 1 to 31.
    pub day: u8,
}

/// A time of day as the plugin gave it, in local time; always a valid one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Time {
    /// 0 to 23.
    pub hour: u8,
    /// 0 to 59.
    pub minute: u8,
    /// 0 to 59.
    pub second: u8,
}

/// The value of a field. It need not be of the type the field is said to
/// have.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Value {
    /// There is none: the file does not have the field, the plugin cannot
    /// read the file, or it did not want to say now.
    #[default]
    Empty,
    /// A whole number, in the unit asked for.
    Int(i64),
    /// Another number.
    Float {
        /// For sorting and comparing.
        value: f64,
        /// What to show instead of it, if the plugin gave that.
        text: Option<String>,
    },
    /// A date.
    Date(Date),
    /// A time of day.
    Time(Time),
    /// A moment.
    DateTime(SystemTime),
    /// Yes or no.
    Bool(bool),
    /// Text, or one of the choices of the field.
    Text(String),
}

impl Date {
    fn new((year, month, day): (u16, u16, u16)) -> Option<Self> {
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let days = match month {
            2 if leap => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            1..=12 => 31,
            _ => return None,
        };
        ((1..=9999).contains(&year) && (1..=days).contains(&day)).then_some(Self {
            year,
            month: month as u8,
            day: day as u8,
        })
    }
}

impl Time {
    fn new((hour, minute, second): (u16, u16, u16)) -> Option<Self> {
        (hour < 24 && minute < 60 && second < 60).then_some(Self {
            hour: hour as u8,
            minute: minute as u8,
            second: second as u8,
        })
    }
}

/// Dates and times that do not exist count as empty.
impl From<RawValue> for Value {
    fn from(raw: RawValue) -> Self {
        let value = match raw {
            RawValue::Empty => None,
            RawValue::Int(value) => Some(Self::Int(value)),
            RawValue::Float { bits, text } => Some(Self::Float {
                value: f64::from_bits(bits),
                text,
            }),
            RawValue::Date(year, month, day) => Date::new((year, month, day)).map(Self::Date),
            RawValue::Time(hour, minute, second) => {
                Time::new((hour, minute, second)).map(Self::Time)
            }
            RawValue::FileTime(time) => Some(time)
                .filter(|time| *time < MAX_FILE_TIME)
                .and_then(from_windows_time)
                .and_then(system_time)
                .map(Self::DateTime),
            RawValue::Bool(value) => Some(Self::Bool(value)),
            RawValue::Text(text) => Some(Self::Text(text)),
        };
        value.unwrap_or_default()
    }
}

impl Value {
    /// Whether there is nothing to show.
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Empty) || matches!(self, Self::Text(text) if text.is_empty())
    }

    /// For display. Dates are like `2026-12-13`. A moment is given in UTC
    /// (`2026-12-13 08:30:00Z`): whoever knows the user's time zone and
    /// format should format [`Value::DateTime`] itself.
    pub fn to_text(&self) -> String {
        match self {
            Self::Empty => String::new(),
            Self::Int(value) => value.to_string(),
            Self::Float {
                text: Some(text), ..
            } => text.clone(),
            Self::Float { value, text: None } => float_text(*value),
            Self::Date(date) => format!("{:04}-{:02}-{:02}", date.year, date.month, date.day),
            Self::Time(time) => {
                format!("{:02}:{:02}:{:02}", time.hour, time.minute, time.second)
            }
            Self::DateTime(time) => utc_text(*time),
            Self::Bool(value) => if *value { "True" } else { "False" }.to_owned(),
            Self::Text(text) => text.clone(),
        }
    }

    /// The order for sorting, ascending. Empty values come first (so last
    /// when descending), as upstream; then numbers, with `NaN` after all
    /// others, yes and no, dates, times, moments, and text, ignoring case
    /// unless nothing else differs.
    pub fn cmp_for_sort(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Text(a), Self::Text(b)) => {
                let fold = |text: &str| text.to_lowercase();
                fold(a).cmp(&fold(b)).then_with(|| a.cmp(b))
            }
            (Self::Int(a), Self::Int(b)) => a.cmp(b),
            (Self::Float { value: a, .. }, Self::Float { value: b, .. }) => cmp_floats(*a, *b),
            (Self::Int(a), Self::Float { value: b, .. }) => cmp_int_float(*a, *b),
            (Self::Float { value: a, .. }, Self::Int(b)) => cmp_int_float(*b, *a).reverse(),
            (Self::Bool(a), Self::Bool(b)) => a.cmp(b),
            (Self::Date(a), Self::Date(b)) => a.cmp(b),
            (Self::Time(a), Self::Time(b)) => a.cmp(b),
            (Self::DateTime(a), Self::DateTime(b)) => a.cmp(b),
            _ => self.rank().cmp(&other.rank()),
        }
    }

    fn rank(&self) -> u8 {
        match self {
            _ if self.is_empty() => 0,
            Self::Empty | Self::Int(_) | Self::Float { .. } => 1,
            Self::Bool(_) => 2,
            Self::Date(_) => 3,
            Self::Time(_) => 4,
            Self::DateTime(_) => 5,
            Self::Text(_) => 6,
        }
    }
}

/// `NaN` is equal to itself and more than anything else.
fn cmp_floats(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b)
        .unwrap_or_else(|| a.is_nan().cmp(&b.is_nan()))
}

/// Without rounding, or the order would not be one.
fn cmp_int_float(int: i64, float: f64) -> Ordering {
    const LIMIT: f64 = 9_223_372_036_854_775_808.0; // 2^63
    if float.is_nan() || float >= LIMIT {
        Ordering::Less
    } else if float < -LIMIT {
        Ordering::Greater
    } else {
        // In range, so exact.
        int.cmp(&(float.trunc() as i64)).then_with(|| {
            0.0f64
                .partial_cmp(&float.fract())
                .unwrap_or(Ordering::Equal)
        })
    }
}

/// `FloatToStr`: up to 15 digits, so that 0.1 + 0.2 is 0.3, and very large
/// or small numbers with an exponent.
fn float_text(value: f64) -> String {
    if !value.is_finite() {
        return value.to_string();
    }
    let digits = format!("{value:.14e}");
    let Some((mantissa, Ok(exponent))) = digits.split_once('e').map(|(m, e)| (m, e.parse::<i32>()))
    else {
        return value.to_string();
    };
    let trim = |number: &str| -> String {
        let number = match number.contains('.') {
            true => number.trim_end_matches('0').trim_end_matches('.'),
            false => number,
        };
        if number == "-0" { "0" } else { number }.to_owned()
    };
    if (-4..15).contains(&exponent) {
        trim(&format!("{value:.*}", (14 - exponent) as usize))
    } else {
        format!("{}E{exponent}", trim(mantissa))
    }
}

fn utc_text(time: SystemTime) -> String {
    let secs = match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => after.as_secs() as i64,
        Err(before) => {
            let before = before.duration();
            let whole = before.as_secs() as i64;
            -whole - i64::from(before > Duration::from_secs(before.as_secs()))
        }
    };
    let (days, secs) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Days since 1 March 0000 to a date of the Gregorian calendar, with
    // years that start in March.
    let days = days + 719_468;
    let (era, day) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn float(value: f64) -> Value {
        Value::Float { value, text: None }
    }

    fn file_time(secs: i64) -> RawValue {
        RawValue::FileTime(((secs + 11_644_473_600) * 10_000_000) as u64)
    }

    #[test]
    fn what_does_not_exist_is_empty() {
        for raw in [
            RawValue::Empty,
            RawValue::Date(0, 1, 1),
            RawValue::Date(2026, 0, 1),
            RawValue::Date(2026, 13, 1),
            RawValue::Date(2026, 2, 29),
            RawValue::Date(1900, 2, 29),
            RawValue::Date(2026, 4, 31),
            RawValue::Date(10000, 1, 1),
            RawValue::Date(2026, 257, 1),
            RawValue::Time(24, 0, 0),
            RawValue::Time(0, 60, 0),
            RawValue::Time(0, 0, 60),
            RawValue::Time(256, 0, 0),
            RawValue::FileTime(0),
            RawValue::FileTime(MAX_FILE_TIME),
            RawValue::FileTime(u64::MAX),
        ] {
            assert_eq!(Value::from(raw.clone()), Value::Empty, "{raw:?}");
        }
        assert!(Value::Text(String::new()).is_empty());
        assert!(!Value::Bool(false).is_empty());
    }

    #[test]
    fn texts() {
        for (raw, text) in [
            (RawValue::Empty, ""),
            (RawValue::Int(-5), "-5"),
            (RawValue::Date(2024, 2, 29), "2024-02-29"),
            (RawValue::Date(45, 1, 2), "0045-01-02"),
            (RawValue::Time(7, 8, 9), "07:08:09"),
            (RawValue::Bool(true), "True"),
            (RawValue::Bool(false), "False"),
            (RawValue::Text("x y ".into()), "x y "),
            (file_time(0), "1970-01-01 00:00:00Z"),
            (file_time(951_782_400), "2000-02-29 00:00:00Z"),
            (file_time(1_765_614_645), "2025-12-13 08:30:45Z"),
            (file_time(-1), "1969-12-31 23:59:59Z"),
            (file_time(-11_644_473_599), "1601-01-01 00:00:01Z"),
            (
                RawValue::FileTime(MAX_FILE_TIME - 1),
                "9999-12-31 23:59:59Z",
            ),
            // Half a second before 1970.
            (
                RawValue::FileTime(116_444_736_000_000_000 - 5_000_000),
                "1969-12-31 23:59:59Z",
            ),
        ] {
            assert_eq!(Value::from(raw.clone()).to_text(), text, "{raw:?}");
        }
    }

    #[test]
    fn utc_agrees_with_jiff() {
        for step in -100..2000i64 {
            let secs = step * 86_400 * 37 + step * 4321;
            let time = jiff::Timestamp::from_second(secs).unwrap();
            assert_eq!(
                Value::from(file_time(secs)).to_text(),
                time.strftime("%Y-%m-%d %H:%M:%SZ").to_string()
            );
        }
    }

    #[test]
    fn floats() {
        for (value, text) in [
            (0.0, "0"),
            (-0.0, "0"),
            (0.1 + 0.2, "0.3"),
            (1.5, "1.5"),
            (-12.25, "-12.25"),
            (100.0, "100"),
            (0.0001, "0.0001"),
            (0.00001, "1E-5"),
            (123_456_789_012_345.0, "123456789012345"),
            (1e15, "1E15"),
            (1.5e300, "1.5E300"),
            (f64::NAN, "NaN"),
            (f64::INFINITY, "inf"),
        ] {
            assert_eq!(float(value).to_text(), text);
        }
        let shown = Value::Float {
            value: 0.000_002,
            text: Some("2*10^-6".into()),
        };
        assert_eq!(shown.to_text(), "2*10^-6");
    }

    #[test]
    fn sorting() {
        let text = |text: &str| Value::Text(text.into());
        let moment = |secs| Value::from(file_time(secs));
        // Strictly ascending, so every pair tells.
        let sorted = [
            Value::Empty,
            float(f64::NEG_INFINITY),
            Value::Int(i64::MIN),
            float(-1.5),
            Value::Int(-1),
            float(-0.5),
            Value::Int(0),
            float(0.5),
            Value::Int(9_007_199_254_740_992),
            // Would be the same as the one before when rounded.
            Value::Int(9_007_199_254_740_993),
            Value::Int(i64::MAX),
            float(9_223_372_036_854_775_808.0),
            float(f64::INFINITY),
            float(f64::NAN),
            Value::Bool(false),
            Value::Bool(true),
            Value::from(RawValue::Date(2025, 12, 31)),
            Value::from(RawValue::Date(2026, 1, 1)),
            Value::from(RawValue::Time(1, 59, 0)),
            Value::from(RawValue::Time(2, 0, 0)),
            moment(1),
            moment(2),
            text("A"),
            text("a"),
            text("B"),
            text("ä"),
        ];
        for (i, a) in sorted.iter().enumerate() {
            for (j, b) in sorted.iter().enumerate() {
                assert_eq!(a.cmp_for_sort(b), i.cmp(&j), "{a:?} {b:?}");
            }
        }
        assert_eq!(text("").cmp_for_sort(&Value::Empty), Ordering::Equal);
        assert_eq!(float(-0.0).cmp_for_sort(&Value::Int(0)), Ordering::Equal);
    }
}
