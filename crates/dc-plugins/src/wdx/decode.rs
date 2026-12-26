// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Text that plugins give in pieces, which may end in the middle of a
//! character.

/// Puts pieces of UTF-8 or UTF-16 together. What is no Unicode becomes
/// U+FFFD.
#[derive(Default)]
pub struct Decoder {
    /// The start of a character, less than 4 bytes.
    bytes: Vec<u8>,
    /// The first half of a surrogate pair.
    high: Option<u16>,
}

impl Decoder {
    pub fn bytes(&mut self, piece: &[u8], text: &mut String) {
        self.end_wide(text);
        self.bytes.extend_from_slice(piece);
        let all = std::mem::take(&mut self.bytes);
        let mut rest = &all[..];
        loop {
            match std::str::from_utf8(rest) {
                Ok(valid) => return text.push_str(valid),
                Err(err) => {
                    let (valid, bad) = rest.split_at(err.valid_up_to());
                    text.push_str(&String::from_utf8_lossy(valid));
                    let Some(len) = err.error_len() else {
                        self.bytes = bad.to_owned();
                        return;
                    };
                    text.push(char::REPLACEMENT_CHARACTER);
                    rest = &bad[len..];
                }
            }
        }
    }

    pub fn wide(&mut self, piece: &[u16], text: &mut String) {
        self.end_bytes(text);
        let units = self.high.take().into_iter().chain(piece.iter().copied());
        let mut decoded = char::decode_utf16(units).peekable();
        while let Some(c) = decoded.next() {
            match c {
                Ok(c) => text.push(c),
                Err(err)
                    if decoded.peek().is_none()
                        && (0xd800..0xdc00).contains(&err.unpaired_surrogate()) =>
                {
                    self.high = Some(err.unpaired_surrogate());
                }
                Err(_) => text.push(char::REPLACEMENT_CHARACTER),
            }
        }
    }

    /// The text is over.
    pub fn end(&mut self, text: &mut String) {
        self.end_bytes(text);
        self.end_wide(text);
    }

    fn end_bytes(&mut self, text: &mut String) {
        if !std::mem::take(&mut self.bytes).is_empty() {
            text.push(char::REPLACEMENT_CHARACTER);
        }
    }

    fn end_wide(&mut self, text: &mut String) {
        if self.high.take().is_some() {
            text.push(char::REPLACEMENT_CHARACTER);
        }
    }
}

/// A whole value. Plugins shorten long ones to the size of the buffer
/// without looking at characters, so a piece of one at the end is dropped.
pub fn text(bytes: &[u8]) -> String {
    let mut text = String::new();
    Decoder::default().bytes(bytes, &mut text);
    text
}

/// [`text`] in UTF-16.
pub fn wide_text(units: &[u16]) -> String {
    let mut text = String::new();
    Decoder::default().wide(units, &mut text);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_anywhere() {
        let whole = "aä€😀z";
        let units: Vec<u16> = whole.encode_utf16().collect();
        for size in 1..6 {
            let (mut narrow, mut wide) = (String::new(), String::new());
            let mut decoder = Decoder::default();
            for piece in whole.as_bytes().chunks(size) {
                decoder.bytes(piece, &mut narrow);
            }
            decoder.end(&mut narrow);
            for piece in units.chunks(size) {
                decoder.wide(piece, &mut wide);
            }
            decoder.end(&mut wide);
            assert_eq!((&*narrow, &*wide), (whole, whole), "{size}");
        }
    }

    #[test]
    fn broken() {
        let mut decoder = Decoder::default();
        let mut text = String::new();
        decoder.bytes(b"a\xffb\xe2\x82", &mut text);
        assert_eq!(text, "a\u{fffd}b");
        // Another encoding, or the end, in the middle of a character.
        decoder.wide(&[0x63, 0xdc00, 0xd800, 0xd800], &mut text);
        assert_eq!(text, "a\u{fffd}b\u{fffd}c\u{fffd}\u{fffd}");
        decoder.end(&mut text);
        assert_eq!(text, "a\u{fffd}b\u{fffd}c\u{fffd}\u{fffd}\u{fffd}");
        decoder.bytes(b"d", &mut text);
        assert!(text.ends_with("\u{fffd}d"));
    }

    #[test]
    fn shortened_values() {
        assert_eq!(super::text(b"ab\xe2\x82"), "ab");
        assert_eq!(super::text(b"\xe4b"), "\u{fffd}b");
        assert_eq!(wide_text(&[97, 0xd83d]), "a");
    }
}
