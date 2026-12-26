// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Telling an archive by its contents: `ID` at `IDPos`, or anywhere in the
//! first `IDSeekRange` bytes for `<SeekID>` (upstream `SetSignature`,
//! `SetSignaturePosition`, `CanYouHandleThisFile`,
//! `doublecmd/src/umultiarc.pas`).

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

use super::ini::{DEFAULT_SEEK_RANGE, MultiArcAddon, parse_int};

/// Upstream `MaxSignSize`: the longest signature.
const MAX_SIGN_SIZE: usize = 1024;

/// Where to look for a signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    /// This many bytes from the start.
    FromStart(u64),
    /// This many bytes before the end (`-38`).
    FromEnd(u64),
}

/// `ID`: the signatures, each a list of hex bytes. One that does not parse
/// is left out, as upstream.
pub fn signatures(id: &str) -> Vec<Vec<u8>> {
    id.split(',')
        .filter_map(|sign| {
            let bytes: Option<Vec<u8>> = sign
                .split_whitespace()
                .take(MAX_SIGN_SIZE)
                .map(|hex| u8::from_str_radix(hex.trim_start_matches('$'), 16).ok())
                .collect();
            bytes.filter(|b| !b.is_empty())
        })
        .collect()
}

/// `IDPos`: the positions, and whether `<SeekID>` is among them.
pub fn positions(id_pos: &str) -> (Vec<Position>, bool) {
    let mut seek = false;
    let mut out = Vec::new();
    for part in id_pos.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if part == "<SeekID>" {
            seek = true;
        } else if let Some(n) = parse_int(part) {
            out.push(if n < 0 {
                Position::FromEnd(n.unsigned_abs())
            } else {
                Position::FromStart(n as u64)
            });
        }
    }
    (out, seek)
}

/// `IDSeekRange`, with the default for an empty or wrong one.
pub fn seek_range(text: &str) -> u64 {
    match parse_int(text) {
        Some(n) if n >= 0 => n as u64,
        _ => DEFAULT_SEEK_RANGE,
    }
}

/// Whether `archive` shows one of the addon's signatures.
///
/// At each position as many bytes as the longest signature are read; a
/// file too short for that does not match there, as upstream. A position
/// from the end counts back from it: upstream seeks *past* the end there
/// (an `fsFromEnd` seek by the positive value), which never matches; the
/// shipped FreeArc addon means the archive's footer.
pub fn matches(addon: &MultiArcAddon, archive: &Path) -> io::Result<bool> {
    let signs = signatures(&addon.id);
    if signs.is_empty() {
        return Ok(false);
    }
    let (positions, seek) = positions(&addon.id_pos);
    let longest = signs.iter().map(Vec::len).max().unwrap_or(0);
    let mut file = File::open(archive)?;
    let len = file.metadata()?.len();
    let mut buffer = vec![0u8; longest];
    for position in positions {
        let offset = match position {
            Position::FromStart(n) => n,
            Position::FromEnd(n) if n <= len => len - n,
            Position::FromEnd(_) => continue,
        };
        if offset + longest as u64 > len {
            continue;
        }
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut buffer)?;
        if signs.iter().any(|sign| buffer.starts_with(sign)) {
            return Ok(true);
        }
    }
    if seek {
        let range = seek_range(&addon.id_seek_range);
        // Upstream compares at offsets 0 to the range itself.
        let want = (range.saturating_add(longest as u64)).min(len);
        let mut head = Vec::new();
        file.seek(SeekFrom::Start(0))?;
        (&mut file).take(want).read_to_end(&mut head)?;
        let last = range.min(len) as usize;
        for at in 0..=last.min(head.len()) {
            let rest = &head[at..];
            if signs.iter().any(|sign| rest.starts_with(sign)) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addon(id: &str, id_pos: &str, range: &str) -> MultiArcAddon {
        MultiArcAddon {
            id: id.into(),
            id_pos: id_pos.into(),
            id_seek_range: range.into(),
            ..MultiArcAddon::default()
        }
    }

    fn file(bytes: &[u8]) -> tempfile::NamedTempFile {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        std::io::Write::write_all(&mut f, bytes).unwrap();
        f
    }

    #[test]
    fn parsing() {
        assert_eq!(
            signatures("37 7A BC AF 27 1C, 60 EA ,zz 1, "),
            vec![vec![0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c], vec![0x60, 0xea]]
        );
        assert_eq!(
            positions("0, -38, 0x10, <SeekID>, junk"),
            (
                vec![
                    Position::FromStart(0),
                    Position::FromEnd(38),
                    Position::FromStart(16)
                ],
                true
            )
        );
        assert_eq!(seek_range(""), DEFAULT_SEEK_RANGE);
        assert_eq!(seek_range("0"), 0);
        assert_eq!(seek_range("x"), DEFAULT_SEEK_RANGE);
    }

    #[test]
    fn at_positions() {
        let seven = addon("37 7A BC AF 27 1C", "0", "");
        let f = file(b"7z\xbc\xaf\x27\x1c and more");
        assert!(matches(&seven, f.path()).unwrap());
        let f = file(b"x7z\xbc\xaf\x27\x1c");
        assert!(!matches(&seven, f.path()).unwrap());
        // Too short for the signature.
        let f = file(b"7z");
        assert!(!matches(&seven, f.path()).unwrap());
        // Several signatures: the buffer is as long as the longest.
        let two = addon("60 EA, 01 02 03 04 05", "2", "");
        let f = file(b"..\x60\xea\x00\x00\x00");
        assert!(matches(&two, f.path()).unwrap());
        let f = file(b"..\x60\xea");
        assert!(!matches(&two, f.path()).unwrap());
        // No ID: never by contents.
        assert!(!matches(&addon("", "0", ""), f.path()).unwrap());
    }

    #[test]
    fn from_the_end() {
        let arc = addon("41 72 43 01", "0, -8", "");
        let mut bytes = vec![0u8; 100];
        bytes.extend(b"ArC\x01tail");
        let f = file(&bytes);
        assert!(matches(&arc, f.path()).unwrap());
        let far = addon("41 72 43 01", "-500", "");
        assert!(!matches(&far, f.path()).unwrap());
    }

    #[test]
    fn seeking() {
        let mut bytes = vec![b'x'; 5000];
        bytes.extend(b"ArC\x01");
        bytes.extend([0u8; 10]);
        let f = file(&bytes);
        let seek = addon("41 72 43 01", "<SeekID>", "");
        assert!(matches(&seek, f.path()).unwrap());
        assert!(matches(&addon("41 72 43 01", "<SeekID>", "5000"), f.path()).unwrap());
        assert!(!matches(&addon("41 72 43 01", "<SeekID>", "4999"), f.path()).unwrap());
        assert!(!matches(&addon("41 72 43 01", "3", ""), f.path()).unwrap());
        // At the very end.
        let f = file(b"....ArC\x01");
        assert!(matches(&seek, f.path()).unwrap());
    }
}
