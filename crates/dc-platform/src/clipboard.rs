// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! File lists on the clipboard, in the formats other file managers use
//! (upstream `doublecmd/src/platform/uClipboard.pas`): GNOME's
//! `x-special/gnome-copied-files` ("copy"/"cut" then URIs), KDE's
//! `application/x-kde-cutselection` ("1" for cut), `text/uri-list` and plain
//! text. Pure encoding; the GPUI fork moves the bytes (patch 0005).

use std::path::{Path, PathBuf};

#[cfg(target_os = "windows")]
#[path = "clipboard_windows.rs"]
mod windows;

/// Puts `paths` on the clipboard the way of this system, where that is not
/// done with [`encode`]: `None` there.
pub fn write_files(paths: &[PathBuf], cut: bool) -> Option<std::io::Result<()>> {
    #[cfg(target_os = "windows")]
    return Some(windows::write(paths, cut));
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (paths, cut);
        None
    }
}

/// The files that another program, or [`write_files`], put there. Always
/// `None` where [`decode`] is used.
pub fn read_files() -> Option<Pasted> {
    #[cfg(target_os = "windows")]
    return windows::read();
    #[cfg(not(target_os = "windows"))]
    None
}

/// GNOME/Nautilus, also read by Thunar and Nemo.
pub const GNOME: &str = "x-special/gnome-copied-files";
/// KDE: "1" when the files were cut.
pub const KDE_CUT: &str = "application/x-kde-cutselection";
/// RFC 2483 file list.
pub const URI_LIST: &str = "text/uri-list";
/// Plain text: one path per line.
pub const TEXT: &str = "text/plain;charset=utf-8";
/// Plain text, legacy name.
pub const TEXT_LEGACY: &str = "text/plain";

/// The formats to read on paste, most telling first.
pub fn paste_formats() -> Vec<String> {
    [GNOME, URI_LIST].iter().map(|s| (*s).to_owned()).collect()
}

/// `file://` URI of an absolute path, percent-encoded as RFC 8089.
pub fn file_uri(path: &Path) -> String {
    let mut out = String::from("file://");
    for &b in path.as_os_str().as_encoded_bytes() {
        let keep = b.is_ascii_alphanumeric() || b"/-_.~".contains(&b);
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The path of a `file://` URI (local host only).
pub fn path_of_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // `file://localhost/...` and `file:///...`
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(byte) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    // Bytes as they are on Unix; lossily elsewhere.
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt as _;
        Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
    }
    #[cfg(not(unix))]
    {
        Some(PathBuf::from(String::from_utf8_lossy(&out).into_owned()))
    }
}

/// The clipboard formats for `paths`, copied or cut.
pub fn encode(paths: &[PathBuf], cut: bool) -> Vec<(String, Vec<u8>)> {
    let uris: Vec<String> = paths.iter().map(|p| file_uri(p)).collect();
    let mut gnome = String::from(if cut { "cut" } else { "copy" });
    for uri in &uris {
        gnome.push('\n');
        gnome.push_str(uri);
    }
    let mut uri_list = String::new();
    for uri in &uris {
        uri_list.push_str(uri);
        uri_list.push_str("\r\n");
    }
    let text = paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    vec![
        (GNOME.to_owned(), gnome.into_bytes()),
        (
            KDE_CUT.to_owned(),
            if cut { b"1".to_vec() } else { b"0".to_vec() },
        ),
        (URI_LIST.to_owned(), uri_list.into_bytes()),
        (TEXT.to_owned(), text.clone().into_bytes()),
        (TEXT_LEGACY.to_owned(), text.into_bytes()),
    ]
}

/// Files read from the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pasted {
    pub paths: Vec<PathBuf>,
    /// The source cut them: paste moves.
    pub cut: bool,
}

/// Decodes `bytes` of `mime_type`. `kde_cut` is the KDE marker, if read.
pub fn decode(mime_type: &str, bytes: &[u8], kde_cut: Option<&[u8]>) -> Option<Pasted> {
    let text = String::from_utf8_lossy(bytes);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let cut = match mime_type {
        GNOME => match lines.next()? {
            "cut" => true,
            "copy" => false,
            _ => return None,
        },
        URI_LIST => kde_cut.is_some_and(|marker| marker.first() == Some(&b'1')),
        _ => return None,
    };
    let paths: Vec<PathBuf> = lines
        .filter(|l| !l.starts_with('#'))
        .filter_map(path_of_uri)
        .collect();
    (!paths.is_empty()).then_some(Pasted { paths, cut })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_round_trip() {
        let path = Path::new("/tmp/a b/ü%#.txt");
        let uri = file_uri(path);
        assert_eq!(uri, "file:///tmp/a%20b/%C3%BC%25%23.txt");
        assert_eq!(path_of_uri(&uri).unwrap(), path);
        assert_eq!(path_of_uri("file://localhost/x").unwrap(), Path::new("/x"));
        assert!(path_of_uri("http://x/y").is_none());
        assert!(path_of_uri("file://host/x").is_none());
    }

    #[test]
    fn encode_and_decode() {
        let paths = vec![PathBuf::from("/a/x y"), PathBuf::from("/a/z")];
        let formats = encode(&paths, true);
        let get = |m: &str| formats.iter().find(|(k, _)| k == m).unwrap().1.clone();
        assert_eq!(get(GNOME), b"cut\nfile:///a/x%20y\nfile:///a/z");
        assert_eq!(get(URI_LIST), b"file:///a/x%20y\r\nfile:///a/z\r\n");
        assert_eq!(get(TEXT), b"/a/x y\n/a/z");
        let pasted = decode(GNOME, &get(GNOME), None).unwrap();
        assert_eq!(
            pasted,
            Pasted {
                paths: paths.clone(),
                cut: true
            }
        );
        let pasted = decode(URI_LIST, &get(URI_LIST), Some(b"1")).unwrap();
        assert!(pasted.cut);
        assert!(!decode(URI_LIST, &get(URI_LIST), None).unwrap().cut);
        assert!(decode(GNOME, b"paste\nfile:///a", None).is_none());
        assert!(decode(URI_LIST, b"# comment\r\n", None).is_none());
    }
}
