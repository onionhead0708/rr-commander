// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! MIME types and their encodings (freedesktop/X11/Wayland naming).

use std::path::Path;

use url::Url;
use uuid::Uuid;

/// RFC 2483 URI list.
pub const URI_LIST: &str = "text/uri-list";
/// Plain text.
pub const TEXT_PLAIN: &str = "text/plain";
/// Plain text, explicitly UTF-8 (some GTK/Qt targets ask for this one).
pub const TEXT_PLAIN_UTF8: &str = "text/plain;charset=utf-8";
/// xdg-desktop-portal FileTransfer key, for sandboxed targets.
pub const PORTAL_FILE_TRANSFER: &str = "application/vnd.portal.filetransfer";
/// Private format that lets a dblcmdr window recognise its own drags.
pub const SESSION: &str = "application/x-dblcmdr-drag-session";

const CRLF: &str = "\r\n";

/// `text/uri-list`: percent-encoded `file://` URIs separated by CRLF, without
/// a trailing line break, as in `doublecmd/src/platform/uClipboard.pas:312`
/// (`FormatUriList`). Paths that are not absolute are skipped.
pub fn uri_list<P: AsRef<Path>>(paths: &[P]) -> String {
    paths
        .iter()
        .filter_map(|path| Url::from_file_path(path.as_ref()).ok())
        .map(String::from)
        .collect::<Vec<_>>()
        .join(CRLF)
}

/// `text/plain`: one absolute path per line, CRLF separated.
///
/// Deliberate difference from upstream `FormatTextPlain`
/// (`uClipboard.pas:330`), which emits `file://` + the raw path: a bare path
/// is what text targets (terminals, editors, shells) can use as is, and what
/// Nautilus, Dolphin and Thunar offer.
pub fn text_plain<P: AsRef<Path>>(paths: &[P]) -> String {
    paths
        .iter()
        .map(|path| path.as_ref().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(CRLF)
}

/// Payload of [`SESSION`]: `<pid> <session uuid>`. The pid tells a receiving
/// window whether the drag comes from its own process.
pub fn session(pid: u32, session_id: Uuid) -> String {
    format!("{pid} {session_id}")
}

/// Parses a [`SESSION`] payload into `(pid, session id)`.
pub fn parse_session(data: &str) -> Option<(u32, Uuid)> {
    let (pid, id) = data.trim().split_once(' ')?;
    Some((pid.parse().ok()?, id.parse().ok()?))
}

/// Payload of [`PORTAL_FILE_TRANSFER`]: the transfer key followed by a NUL
/// byte, as GTK and upstream (`ufiletransferportal.pas:38`) write it.
pub fn portal_key(key: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(key.len() + 1);
    bytes.extend_from_slice(key.as_bytes());
    bytes.push(0);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn uri_list_percent_encodes_and_uses_crlf_without_trailing_break() {
        let list = uri_list(&["/tmp/a b.txt", "/tmp/ünï#cøde%.txt"]);
        assert_eq!(
            list,
            "file:///tmp/a%20b.txt\r\nfile:///tmp/%C3%BCn%C3%AF%23c%C3%B8de%25.txt"
        );
    }

    #[cfg(windows)]
    #[test]
    fn uri_list_with_drives() {
        assert_eq!(
            uri_list(&[r"C:\a b\ü.txt", "relative", r"\\server\share\x"]),
            "file:///C:/a%20b/%C3%BC.txt\r\nfile://server/share/x"
        );
    }

    #[cfg(unix)]
    #[test]
    fn uri_list_skips_relative_paths() {
        assert_eq!(uri_list(&["relative", "/abs"]), "file:///abs");
    }

    #[cfg(unix)]
    #[test]
    fn uri_list_encodes_non_utf8_bytes() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};
        let path = Path::new(OsStr::from_bytes(b"/tmp/\xff"));
        assert_eq!(uri_list(&[path]), "file:///tmp/%FF");
    }

    #[test]
    fn text_plain_is_bare_paths() {
        assert_eq!(text_plain(&["/a b", "/c"]), "/a b\r\n/c");
    }

    #[test]
    fn session_round_trips() {
        let id = Uuid::new_v4();
        assert_eq!(parse_session(&session(42, id)), Some((42, id)));
        assert_eq!(parse_session("garbage"), None);
    }

    #[test]
    fn portal_key_is_nul_terminated() {
        assert_eq!(portal_key("abc"), b"abc\0");
    }
}
