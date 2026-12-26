// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Zip's DOS times are local wall-clock times without a zone; they are read
//! and written in the system time zone, as zip tools do.

use std::time::SystemTime;

use jiff::{Timestamp, civil, tz::TimeZone};

/// A DOS date and time, as local time.
pub fn from_dos(dt: zip::DateTime) -> Option<SystemTime> {
    let civil = civil::DateTime::new(
        i16::try_from(dt.year()).ok()?,
        i8::try_from(dt.month()).ok()?,
        i8::try_from(dt.day()).ok()?,
        i8::try_from(dt.hour()).ok()?,
        i8::try_from(dt.minute()).ok()?,
        i8::try_from(dt.second()).ok()?,
        0,
    )
    .ok()?;
    let zoned = civil.to_zoned(TimeZone::system()).ok()?;
    Some(SystemTime::from(zoned.timestamp()))
}

/// `t` as a DOS date and time in local time; `None` outside 1980–2107.
pub fn to_dos(t: SystemTime) -> Option<zip::DateTime> {
    let zoned = Timestamp::try_from(t).ok()?.to_zoned(TimeZone::system());
    zip::DateTime::from_date_and_time(
        u16::try_from(zoned.year()).ok()?,
        u8::try_from(zoned.month()).ok()?,
        u8::try_from(zoned.day()).ok()?,
        u8::try_from(zoned.hour()).ok()?,
        u8::try_from(zoned.minute()).ok()?,
        u8::try_from(zoned.second()).ok()?,
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn round_trip_to_even_seconds() {
        // DOS times have 2-second steps.
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        assert_eq!(from_dos(to_dos(t).unwrap()), Some(t));
        assert_eq!(to_dos(SystemTime::UNIX_EPOCH), None);
    }
}
