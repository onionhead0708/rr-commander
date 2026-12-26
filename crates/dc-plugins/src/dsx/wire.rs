// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The part of the protocol ([`crate::wire`]) for search plugins.

use serde::{Deserialize, Serialize};

use crate::wire::RawText;

/// One call of the app.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DsxCall {
    /// Load the plugin; the first call. → `Loaded`
    Load {
        plugin: RawText,
        config_dir: RawText,
    },
    /// Search; once per helper. → [`DsxFound`]…, `Done`
    Search(DsxSearch),
}

/// What to look for; texts are short enough for the record.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct DsxSearch {
    pub start: Vec<u8>,
    pub mask: Vec<u8>,
    pub attributes: Vec<u8>,
    pub case_sensitive: bool,
    /// `TDateTime`
    pub date_from: Option<f64>,
    pub date_to: Option<f64>,
    pub size_from: Option<i64>,
    pub size_to: Option<i64>,
    pub text: Option<Vec<u8>>,
    pub not_containing: bool,
}

/// What came of it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DsxReply {
    Loaded,
    Done,
}

/// Files found since the last message, before the reply.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct DsxFound {
    pub files: Vec<RawText>,
    /// Where the plugin is, if it said so.
    pub current: Option<RawText>,
}
