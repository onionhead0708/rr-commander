// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The buffer a plugin writes values to, read without trusting it.

use std::ffi::c_void;

use crate::wdx::{abi::*, decode, wire::RawValue};

/// The size plugins are told, in bytes: upstream's `WDX_MAX_LEN` and the
/// terminator.
pub const MAX_LEN: usize = 2049;

/// Eight times as much, for plugins that count characters, or nothing.
const WORDS: usize = 8 * MAX_LEN / size_of::<u64>();

/// Aligned for all types there are.
pub struct ValueBuffer(Box<[u64; WORDS]>);

/// A part of a full text.
pub enum Piece {
    Bytes(Vec<u8>),
    Wide(Vec<u16>),
}

impl ValueBuffer {
    pub fn new() -> Self {
        Self(Box::new([0; WORDS]))
    }

    /// Zeroed again, for the plugin to fill.
    pub fn clear(&mut self) -> *mut c_void {
        self.0.fill(0);
        self.0.as_mut_ptr().cast()
    }

    /// `N` bytes at the start.
    fn start<const N: usize>(&self) -> [u8; N] {
        let mut bytes = [0; N];
        for (to, from) in bytes.iter_mut().zip(self.0[0].to_ne_bytes()) {
            *to = from;
        }
        bytes
    }

    fn u16s(&self) -> (u16, u16, u16) {
        let [a, b, c, d, e, f] = self.start();
        let u16 = |a, b| u16::from_ne_bytes([a, b]);
        (u16(a, b), u16(c, d), u16(e, f))
    }

    fn i32(&self) -> i32 {
        i32::from_ne_bytes(self.start())
    }

    /// The string at word `from`, at most to the end of the size told.
    fn bytes(&self, from: usize) -> Vec<u8> {
        let max = MAX_LEN - from * size_of::<u64>();
        let bytes = self.0[from..].iter().flat_map(|word| word.to_ne_bytes());
        bytes.take(max).take_while(|&byte| byte != 0).collect()
    }

    fn units(&self, from: usize) -> Vec<u16> {
        let max = (MAX_LEN - from * size_of::<u64>()) / size_of::<u16>();
        let units = self.0[from..].iter().flat_map(|word| {
            let [a, b, c, d, e, f, g, h] = word.to_ne_bytes();
            [[a, b], [c, d], [e, f], [g, h]].map(u16::from_ne_bytes)
        });
        units.take(max).take_while(|&unit| unit != 0).collect()
    }

    /// The value after a call that returned `code`; `wide` if it was the
    /// Unicode function. All errors are empty values, as upstream.
    pub fn value(&self, code: i32, wide: bool) -> RawValue {
        match code {
            FT_NUMERIC_32 => RawValue::Int(self.i32().into()),
            FT_NUMERIC_64 => RawValue::Int(self.0[0] as i64),
            FT_NUMERIC_FLOATING => {
                let text = if wide {
                    decode::wide_text(&self.units(1))
                } else {
                    decode::text(&self.bytes(1))
                };
                RawValue::Float {
                    bits: self.0[0],
                    text: (!text.is_empty()).then_some(text),
                }
            }
            FT_DATE => {
                let (year, month, day) = self.u16s();
                RawValue::Date(year, month, day)
            }
            FT_TIME => {
                let (hour, minute, second) = self.u16s();
                RawValue::Time(hour, minute, second)
            }
            FT_BOOLEAN => RawValue::Bool(self.i32() != 0),
            FT_DATETIME => {
                let [a, b, c, d, e, f, g, h] = self.start();
                let time = FileTime {
                    low: u32::from_ne_bytes([a, b, c, d]),
                    high: u32::from_ne_bytes([e, f, g, h]),
                };
                RawValue::FileTime(time.value())
            }
            FT_MULTIPLECHOICE | FT_STRING | FT_FULLTEXT => {
                RawValue::Text(decode::text(&self.bytes(0)))
            }
            FT_STRINGW | FT_FULLTEXTW => RawValue::Text(decode::wide_text(&self.units(0))),
            _ => RawValue::Empty,
        }
    }

    /// The part of a full text after a call that returned `code`; `None` at
    /// its end.
    pub fn piece(&self, code: i32) -> Option<Piece> {
        match code {
            FT_FULLTEXT => Some(self.bytes(0))
                .filter(|bytes| !bytes.is_empty())
                .map(Piece::Bytes),
            FT_FULLTEXTW => Some(self.units(0))
                .filter(|units| !units.is_empty())
                .map(Piece::Wide),
            _ => None,
        }
    }
}

impl Piece {
    /// By how much the offset grows.
    pub fn len(&self) -> usize {
        match self {
            Self::Bytes(bytes) => bytes.len(),
            Self::Wide(units) => units.len() * size_of::<u16>(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unterminated_strings_end_with_the_size_told() {
        let mut buffer = ValueBuffer::new();
        buffer.0.fill(u64::from_ne_bytes([b'a'; 8]));
        let len = |value| match value {
            RawValue::Text(text) => text.chars().count(),
            RawValue::Float {
                text: Some(text), ..
            } => text.chars().count(),
            other => panic!("{other:?}"),
        };
        assert_eq!(len(buffer.value(FT_STRING, false)), 2049);
        assert_eq!(len(buffer.value(FT_STRINGW, true)), 1024);
        assert_eq!(len(buffer.value(FT_NUMERIC_FLOATING, false)), 2041);
        assert_eq!(len(buffer.value(FT_NUMERIC_FLOATING, true)), 1020);
        assert_eq!(buffer.piece(FT_FULLTEXT).unwrap().len(), 2049);
        assert_eq!(buffer.piece(FT_FULLTEXTW).unwrap().len(), 2048);
        buffer.clear();
        assert_eq!(buffer.value(FT_STRINGW, true), RawValue::Text("".into()));
        assert!(buffer.piece(FT_FULLTEXT).is_none());
    }

    #[test]
    fn unknown_types_are_empty() {
        let mut buffer = ValueBuffer::new();
        buffer.0.fill(!0);
        for code in [0, -1, -2, -3, -4, -5, -6, 13, 99, i32::MIN, i32::MAX] {
            assert_eq!(buffer.value(code, true), RawValue::Empty);
            assert!(buffer.piece(code).is_none());
        }
    }
}
