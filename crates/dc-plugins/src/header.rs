// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Reading the header structures a plugin fills in (upstream `TWCXHeader`,
//! `doublecmd/src/uwcxmodule.pas`).

use std::{ffi::c_void, mem::offset_of};

use crate::{
    abi::{self, HeaderDataEx, HeaderDataExW, MAX_PATH},
    wire::{Header, RawText},
};

/// Room after the largest structure, for plugins that write too much.
const SPARE: usize = 2048;
const WORDS: usize = (size_of::<HeaderDataExW>() + SPARE) / size_of::<u64>();

/// A zeroed buffer that takes any header structure, in either layout.
pub struct HeaderBuffer(Box<[u64; WORDS]>);

impl HeaderBuffer {
    pub fn new() -> Self {
        Self(Box::new([0; WORDS]))
    }

    /// Zeroed again, for the plugin to fill.
    pub fn clear(&mut self) -> *mut c_void {
        self.0.fill(0);
        self.0.as_mut_ptr().cast()
    }

    fn bytes<const N: usize>(&self, offset: usize) -> [u8; N] {
        let mut out = [0; N];
        for (i, byte) in out.iter_mut().enumerate() {
            let at = offset + i;
            *byte = self.0[at / 8].to_ne_bytes()[at % 8];
        }
        out
    }

    fn i32(&self, offset: usize) -> i32 {
        i32::from_ne_bytes(self.bytes(offset))
    }

    fn u64(&self, offset: usize) -> u64 {
        u64::from_ne_bytes(self.bytes(offset))
    }

    fn ansi_name(&self, offset: usize, max: usize) -> RawText {
        let bytes: Vec<u8> = (0..max)
            .map(|i| self.bytes::<1>(offset + i)[0])
            .take_while(|&b| b != 0)
            .collect();
        RawText::from_bytes(&bytes)
    }

    fn wide_name(&self, offset: usize, max: usize) -> RawText {
        let wide: Vec<u16> = (0..max)
            .map(|i| u16::from_ne_bytes(self.bytes(offset + 2 * i)))
            .take_while(|&c| c != 0)
            .collect();
        RawText::from_wide(&wide)
    }

    /// As filled in by `ReadHeader`.
    pub fn plain(&self) -> Header {
        Header {
            name: self.ansi_name(offset_of!(abi::HeaderData, file_name), MAX_PATH),
            attr: self.i32(offset_of!(abi::HeaderData, file_attr)) as u32,
            size: known(self.i32(offset_of!(abi::HeaderData, unp_size)).into()),
            packed: known(self.i32(offset_of!(abi::HeaderData, pack_size)).into()),
            modified: from_file_time(self.i32(offset_of!(abi::HeaderData, file_time))),
        }
    }

    /// As filled in by `ReadHeaderEx`.
    pub fn ex(&self) -> Header {
        Header {
            name: self.ansi_name(offset_of!(HeaderDataEx, file_name), 1024),
            attr: self.i32(offset_of!(HeaderDataEx, file_attr)) as u32,
            size: self.split(
                offset_of!(HeaderDataEx, unp_size_high),
                offset_of!(HeaderDataEx, unp_size),
            ),
            packed: self.split(
                offset_of!(HeaderDataEx, pack_size_high),
                offset_of!(HeaderDataEx, pack_size),
            ),
            modified: from_file_time(self.i32(offset_of!(HeaderDataEx, file_time))),
        }
    }

    /// As filled in by `ReadHeaderExW`.
    pub fn ex_wide(&self) -> Header {
        Header {
            name: self.wide_name(offset_of!(HeaderDataExW, file_name), 1024),
            attr: self.i32(offset_of!(HeaderDataExW, file_attr)) as u32,
            size: self.split(
                offset_of!(HeaderDataExW, unp_size_high),
                offset_of!(HeaderDataExW, unp_size),
            ),
            packed: self.split(
                offset_of!(HeaderDataExW, pack_size_high),
                offset_of!(HeaderDataExW, pack_size),
            ),
            modified: modified(
                self.i32(offset_of!(HeaderDataExW, file_time)),
                self.u64(offset_of!(abi::packed::HeaderDataExW, mfile_time)),
                self.u64(offset_of!(HeaderDataExW, mfile_time)),
            ),
        }
    }

    /// A 64-bit size in two halves (`Combine64`).
    fn split(&self, high: usize, low: usize) -> Option<u64> {
        let high = self.i32(high) as u32;
        let low = self.i32(low) as u32;
        known((u64::from(high) << 32 | u64::from(low)) as i64)
    }
}

/// Negative sizes mean "unknown".
fn known(size: i64) -> Option<u64> {
    u64::try_from(size).ok()
}

type Time = (i64, u32);

/// Seconds between 1601 and 1970.
pub(crate) const WINDOWS_EPOCH: i64 = 11_644_473_600;

/// `MfileTime` if it can be trusted, else `FileTime` (`GetDateTime` prefers
/// `MfileTime`, too).
///
/// Where `MfileTime` is depends on the plugin's layout, which nothing tells.
/// The C place is behind the end of the Pascal structure, so a value there
/// means the C layout. The Pascal place is the end of `Reserved` and some
/// padding in C, where a careless plugin may leave anything: a time counts
/// only between 1970 and 2200, and if it agrees with `FileTime` when that is
/// given as well.
fn modified(file_time: i32, pascal: u64, c: u64) -> Option<Time> {
    let coarse = from_file_time(file_time);
    let fine = from_windows_time(if c != 0 { c } else { pascal })
        .filter(|(secs, _)| (0..7_258_118_400).contains(secs));
    match (fine, coarse) {
        // A day: either may have been made from local time.
        (Some(fine), Some(coarse)) if (fine.0 - coarse.0).abs() > 86_400 => Some(coarse),
        (Some(fine), _) => Some(fine),
        (None, coarse) => coarse,
    }
}

/// 100 ns steps since 1601 (UTC).
pub(crate) fn from_windows_time(time: u64) -> Option<Time> {
    let secs = i64::try_from(time / 10_000_000).ok()? - WINDOWS_EPOCH;
    (time != 0).then_some((secs, (time % 10_000_000) as u32 * 100))
}

/// `FileTime` is Unix time on Unix and a DOS time on Windows; 0 is none
/// (`WcxFileTimeToDateTime`, `dcdatetimeutils.pas`, and the plugins'
/// `UnixFileTimeToWcxTime`).
#[cfg(not(windows))]
fn from_file_time(time: i32) -> Option<Time> {
    (time != 0).then_some((time.into(), 0))
}

#[cfg(windows)]
fn from_file_time(time: i32) -> Option<Time> {
    from_dos_time(time as u32)
}

/// A DOS date and time, in local time.
#[cfg(any(windows, test))]
fn from_dos_time(time: u32) -> Option<Time> {
    let (date, time) = (time >> 16, time & 0xffff);
    let civil = jiff::civil::DateTime::new(
        1980 + (date >> 9) as i16,
        (date >> 5 & 0xf) as i8,
        (date & 0x1f) as i8,
        (time >> 11) as i8,
        (time >> 5 & 0x3f) as i8,
        (time & 0x1f) as i8 * 2,
        0,
    )
    .ok()?;
    let zoned = civil.to_zoned(jiff::tz::TimeZone::system()).ok()?;
    Some((zoned.timestamp().as_second(), 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    const T: i32 = 1_700_000_000;

    #[cfg(not(windows))]
    fn windows(secs: i64) -> u64 {
        ((secs + WINDOWS_EPOCH) * 10_000_000) as u64
    }

    // The numbers of `FileTime` are Unix ones.
    #[cfg(not(windows))]
    #[test]
    fn time_from_either_layout() {
        let fine = windows(T.into()) + 5;
        assert_eq!(modified(0, fine, 0), Some((T.into(), 500)));
        assert_eq!(modified(0, 0, fine), Some((T.into(), 500)));
        assert_eq!(modified(T, fine, 0), Some((T.into(), 500)));
        assert_eq!(modified(T, 0, 0), Some((T.into(), 0)));
        assert_eq!(modified(0, 0, 0), None);
    }

    #[cfg(not(windows))]
    #[test]
    fn garbage_is_not_taken_for_a_time() {
        // Padding of a C structure, read at the Pascal place.
        assert_eq!(modified(T, 0xdead_beef_0000_0000, 0), Some((T.into(), 0)));
        assert_eq!(modified(0, 0x7fff_0000_0000, 0), None);
        assert_eq!(modified(0, u64::MAX, 0), None);
        // Plausible, but not what `FileTime` says.
        let other = windows(1_000_000_000);
        assert_eq!(modified(T, other, 0), Some((T.into(), 0)));
    }

    #[test]
    fn dos_time() {
        let dos = (2026 - 1980) << 25 | 12 << 21 | 12 << 16 | 13 << 11 | 14 << 5 | 8;
        let (secs, _) = from_dos_time(dos).unwrap();
        let back = jiff::Timestamp::from_second(secs)
            .unwrap()
            .to_zoned(jiff::tz::TimeZone::system());
        assert_eq!(
            back.datetime(),
            jiff::civil::date(2026, 12, 12).at(13, 14, 16, 0)
        );
        assert_eq!(from_dos_time(0), None);
    }

    #[test]
    fn names_fill_their_array() {
        // No terminator within the array: it ends there.
        let mut buffer = HeaderBuffer::new();
        buffer.0.fill(u64::from_ne_bytes([b'a'; 8]));
        assert_eq!(buffer.plain().name, RawText::Text("a".repeat(260)));
        assert_eq!(buffer.ex().name, RawText::Text("a".repeat(1024)));
    }

    #[test]
    fn unknown_sizes() {
        let mut buffer = HeaderBuffer::new();
        buffer.0.fill(u64::MAX);
        assert_eq!(buffer.plain().size, None);
        assert_eq!(buffer.ex_wide().size, None);
    }
}
