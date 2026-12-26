// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Colours, and upstream's Lazarus `TColor` numbers.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A colour as settings store it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Color {
    /// A fixed colour.
    Rgb(u8, u8, u8),
    /// A theme colour, by upstream's system colour index (`clWindow` = 5,
    /// `clWindowText` = 8, `clHighlight` = 13, …).
    System(u8),
    /// The control's default colour (`clDefault`).
    Default,
    /// No colour (`clNone`).
    None,
}

impl Color {
    /// From a Lazarus `TColor`: `$00BBGGRR`, or `$800000nn` for system
    /// colours (negative as stored), `$1FFFFFFF` none, `$20000000` default.
    pub fn from_tcolor(value: i64) -> Self {
        let v = value as u32;
        match v {
            0x1FFF_FFFF => Self::None,
            0x2000_0000 => Self::Default,
            v if v & 0xFF00_0000 == 0x8000_0000 => Self::System(v as u8),
            v => Self::Rgb(v as u8, (v >> 8) as u8, (v >> 16) as u8),
        }
    }
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rgb(r, g, b) => write!(f, "#{r:02x}{g:02x}{b:02x}"),
            Self::System(n) => write!(f, "system:{n}"),
            Self::Default => f.write_str("default"),
            Self::None => f.write_str("none"),
        }
    }
}

impl std::str::FromStr for Color {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let bad = || format!("not a colour: {s:?} (#rrggbb, system:N, default, none)");
        match s {
            "default" => Ok(Self::Default),
            "none" => Ok(Self::None),
            _ => {
                if let Some(n) = s.strip_prefix("system:") {
                    return n.parse().map(Self::System).map_err(|_| bad());
                }
                let hex = s
                    .strip_prefix('#')
                    .filter(|h| h.len() == 6)
                    .ok_or_else(bad)?;
                let v = u32::from_str_radix(hex, 16).map_err(|_| bad())?;
                Ok(Self::Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
            }
        }
    }
}

impl Serialize for Color {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tcolors() {
        assert_eq!(Color::from_tcolor(255), Color::Rgb(255, 0, 0)); // clRed
        assert_eq!(Color::from_tcolor(0x00C0C0C0), Color::Rgb(192, 192, 192));
        assert_eq!(Color::from_tcolor(-2147483643), Color::System(5)); // clWindow
        assert_eq!(Color::from_tcolor(0x1FFFFFFF), Color::None);
        assert_eq!(Color::from_tcolor(0x20000000), Color::Default);
    }

    #[test]
    fn text_round_trip() {
        for c in [
            Color::Rgb(1, 2, 255),
            Color::System(13),
            Color::Default,
            Color::None,
        ] {
            assert_eq!(c.to_string().parse::<Color>(), Ok(c));
        }
        assert!("#12345".parse::<Color>().is_err());
    }
}
