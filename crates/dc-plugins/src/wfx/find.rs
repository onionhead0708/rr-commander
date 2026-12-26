// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Reading the find data a plugin fills in (upstream `ConvertFindData`,
//! `doublecmd/src/uwfxmodule.pas`).

use std::{ffi::c_void, mem::offset_of};

use crate::{
    wfx::{
        abi::{FIND_DATA_MAX, FindData, MAX_PATH_PASCAL},
        wire::Found,
    },
    wire::RawText,
};

type Layout = FindData<u16, MAX_PATH_PASCAL>;

/// Room after the largest structure, for plugins that write too much.
const SPARE: usize = 1024;
const WORDS: usize = (FIND_DATA_MAX + SPARE) / size_of::<u32>();

/// A zeroed buffer that takes find data of any plugin.
pub struct FindBuffer(Box<[u32; WORDS]>);

impl FindBuffer {
    pub fn new() -> Self {
        Self(Box::new([0; WORDS]))
    }

    /// Zeroed again, for the plugin to fill.
    pub fn clear(&mut self) -> *mut c_void {
        self.0.fill(0);
        self.0.as_mut_ptr().cast()
    }

    fn u32(&self, offset: usize) -> u32 {
        self.0[offset / 4]
    }

    /// Two numbers, the low one first.
    fn u64(&self, low: usize, high: usize) -> u64 {
        u64::from(self.u32(high)) << 32 | u64::from(self.u32(low))
    }

    fn name_words(&self) -> impl Iterator<Item = [u8; 4]> {
        let from = offset_of!(Layout, name) / 4;
        self.0[from..].iter().map(|word| word.to_ne_bytes())
    }

    /// The name, as filled in by `FsFindFirst`. Where it has no end, it
    /// stops at the longest there can be.
    fn ansi_name(&self) -> RawText {
        let bytes: Vec<u8> = self
            .name_words()
            .flatten()
            .take(MAX_PATH_PASCAL)
            .take_while(|&b| b != 0)
            .collect();
        RawText::from_bytes(&bytes)
    }

    /// As filled in by `FsFindFirstW`.
    fn wide_name(&self) -> RawText {
        let units: Vec<u16> = self
            .name_words()
            .flat_map(|[a, b, c, d]| [u16::from_ne_bytes([a, b]), u16::from_ne_bytes([c, d])])
            .take(MAX_PATH_PASCAL)
            .take_while(|&unit| unit != 0)
            .collect();
        RawText::from_wide(&units)
    }

    pub fn read(&self, wide: bool) -> Found {
        let time = |offset| self.u64(offset, offset + 4);
        Found {
            name: if wide {
                self.wide_name()
            } else {
                self.ansi_name()
            },
            attr: self.u32(offset_of!(Layout, attributes)),
            mode: self.u32(offset_of!(Layout, reserved0)),
            size: self.u64(offset_of!(Layout, size_low), offset_of!(Layout, size_high)),
            modified: time(offset_of!(Layout, modified)),
            accessed: time(offset_of!(Layout, accessed)),
            created: time(offset_of!(Layout, created)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_fill_their_array() {
        // No terminator at all: the name ends with the longest array.
        let mut buffer = FindBuffer::new();
        buffer.0.fill(u32::from_ne_bytes(*b"aaaa"));
        assert_eq!(
            buffer.read(false).name,
            RawText::Text("a".repeat(MAX_PATH_PASCAL))
        );
        let RawText::Text(name) = buffer.read(true).name else {
            panic!("valid UTF-16");
        };
        assert_eq!(name.chars().count(), MAX_PATH_PASCAL);
        buffer.clear();
        assert_eq!(buffer.read(true).name, RawText::Text(String::new()));
    }

    #[test]
    fn numbers() {
        let mut buffer = FindBuffer::new();
        buffer.0[..11].copy_from_slice(&[0x10, 1, 2, 3, 4, 5, 6, 7, 8, 9, 0]);
        let found = buffer.read(true);
        assert_eq!(found.attr, 0x10);
        assert_eq!(found.created, 2 << 32 | 1);
        assert_eq!(found.accessed, 4 << 32 | 3);
        assert_eq!(found.modified, 6 << 32 | 5);
        assert_eq!(found.size, 7 << 32 | 8);
        assert_eq!(found.mode, 9);
    }
}
