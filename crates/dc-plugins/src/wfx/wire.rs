// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The part of the protocol ([`crate::wire`]) for file system plugins. Paths
//! in the plugin start with `/` and do not end with one.

use serde::{Deserialize, Serialize};

use crate::{
    wdx::wire::{RawValue, WdxInfo},
    wfx::view::ViewColumn,
    wire::RawText,
};

/// One call of the app.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WfxCall {
    /// Load the plugin; the first call. → `Loaded`
    Load {
        plugin: RawText,
        config_dir: RawText,
        /// Also `FsInit` and what follows it; not needed to see what the
        /// plugin offers.
        init: bool,
        /// Whether there is a place for passwords
        /// (`FS_CRYPTOPT_MASTERPASS_SET`).
        passwords: bool,
    },
    /// `FsFindFirst` to `FsFindClose`. → `Found`…, `Listed`
    List {
        path: RawText,
        /// Within `FsStatusInfo` for a listing of this directory.
        status: Option<RawText>,
    },
    /// `FsStatusInfo`. → `Done(true)`
    Status {
        path: RawText,
        end: bool,
        operation: i32,
    },
    /// `FsGetFile`. → `Code`
    Get {
        remote: RawText,
        local: RawText,
        flags: i32,
        info: Info,
    },
    /// `FsPutFile`. → `Code`
    Put {
        local: RawText,
        remote: RawText,
        flags: i32,
    },
    /// `FsRenMovFile`. → `Code`
    RenMov {
        from: RawText,
        to: RawText,
        move_: bool,
        overwrite: bool,
        info: Info,
    },
    /// `FsDeleteFile`. → `Done`
    Delete { path: RawText },
    /// `FsRemoveDir`. → `Done`
    RemoveDir { path: RawText },
    /// `FsMkDir`, within `FsStatusInfo` for `parent`. → `Done`
    MakeDir { path: RawText, parent: RawText },
    /// `FsSetTime`, for the last change only. → `Done`
    SetTime { path: RawText, modified: u64 },
    /// `FsExecuteFile`, within `FsStatusInfo` for `dir`. → `Executed`
    Execute {
        path: RawText,
        verb: String,
        dir: RawText,
    },
    /// `FsGetLocalName`. → `LocalName`
    LocalName { path: RawText },
    /// `FsDisconnect`. → `Done`
    Disconnect { path: RawText },
    /// `FsContentGetValue` for some fields, by index and unit. → `Values` or
    /// `Cancelled`
    Values {
        path: RawText,
        fields: Vec<(i32, i32)>,
    },
    /// `FsExtractCustomIcon`; a directory ends with a separator. → `Icon`
    Icon { path: RawText, size: u32 },
}

/// What came of it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WfxReply {
    Loaded(WfxInfo),
    /// All entries were sent.
    Listed {
        /// `FsFindFirst` gave a handle.
        found: bool,
        /// The plugin logged an error instead of the first or next entry.
        broken: bool,
    },
    /// `FS_FILE_*`
    Code(i32),
    /// Whether the plugin says it worked.
    Done(bool),
    /// `FS_EXEC_*`, and the name afterwards.
    Executed {
        code: i32,
        path: RawText,
    },
    LocalName(Option<RawText>),
    /// As many as fields were asked for, in the same order.
    Values(Vec<RawValue>),
    Icon(RawIcon),
    /// It was cancelled before it was done.
    Cancelled,
    /// The plugin does not have the function.
    Missing,
}

/// The icon of an entry.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RawIcon {
    Default,
    Delayed,
    Picture {
        /// The name the plugin gave it, if it did.
        name: Option<RawText>,
        data: Blob,
    },
    /// An absolute path.
    File(RawText),
}

/// Bytes, two hexadecimal digits each: an array of numbers is twice as long.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct Blob(#[serde(serialize_with = "hex")] pub Vec<u8>);

fn hex<S: serde::Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let digits = |byte: &u8| [byte >> 4, byte & 15].map(|d| char::from(DIGITS[usize::from(d)]));
    let text: String = bytes.iter().flat_map(digits).collect();
    serializer.serialize_str(&text)
}

impl TryFrom<String> for Blob {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let digit = |c: u8| char::from(c).to_digit(16).map(|digit| digit as u8);
        let (pairs, rest) = text.as_bytes().as_chunks();
        let byte = |&[high, low]: &[u8; 2]| Some(digit(high)? << 4 | digit(low)?);
        let bytes = pairs.iter().map(byte).collect::<Option<_>>();
        bytes
            .filter(|_| rest.is_empty())
            .map(Self)
            .ok_or("not hexadecimal")
    }
}

/// What a file system plugin offers, by the functions it has.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WfxInfo {
    /// Files can be copied out (`FsGetFile`).
    pub get: bool,
    /// Files can be copied in (`FsPutFile`).
    pub put: bool,
    /// Copy, move and rename within the plugin (`FsRenMovFile`).
    pub rename_move: bool,
    /// `FsDeleteFile`
    pub delete: bool,
    /// `FsRemoveDir`
    pub remove_dir: bool,
    /// `FsMkDir`
    pub make_dir: bool,
    /// `FsExecuteFile`
    pub execute: bool,
    /// `FsSetTime`
    pub set_time: bool,
    /// `FsGetLocalName`
    pub local_names: bool,
    /// `FsDisconnect`
    pub disconnect: bool,
    /// The entries stand for local files, which must not be deleted after
    /// copying them in or out (`FsLinksToLocalFiles`).
    pub links_to_local_files: bool,
    /// The name it suggests for itself (`FsGetDefRootName`).
    pub root_name: Option<String>,
    /// Its content fields (`FsContentGetValue`), for
    /// [`WfxSession::values`](crate::wfx::WfxSession::values); `None` if it
    /// has none. They stay the same for as long as a session lives.
    pub content: Option<WdxInfo>,
    /// The columns it proposes (`FsContentGetDefaultView`), Name first; empty
    /// if it proposes none. Only known once the plugin was started, so not
    /// from [`WfxPlugin::info`](crate::wfx::WfxPlugin::info).
    pub default_view: Vec<ViewColumn>,
    /// `FsExtractCustomIcon`
    pub icons: bool,
}

/// `RemoteInfoStruct`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Info {
    pub size: u64,
    /// `FILETIME` as one number.
    pub modified: u64,
    pub attr: u32,
}

/// What the plugin said about one entry, with times as `FILETIME`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub name: RawText,
    pub attr: u32,
    /// `dwReserved0`: the Unix mode if `attr` says so.
    pub mode: u32,
    pub size: u64,
    pub modified: u64,
    pub accessed: u64,
    pub created: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_survive_the_pipe() {
        for bytes in [vec![], (0..=255).collect::<Vec<u8>>()] {
            let json = serde_json::to_string(&Blob(bytes.clone())).unwrap();
            assert_eq!(json.len(), 2 * bytes.len() + 2);
            assert_eq!(serde_json::from_str::<Blob>(&json).unwrap(), Blob(bytes));
        }
        for wrong in ["\"0\"", "\"0g\"", "\"ä\"", "\"+1\"", "[1]"] {
            assert!(serde_json::from_str::<Blob>(wrong).is_err(), "{wrong}");
        }
    }
}
