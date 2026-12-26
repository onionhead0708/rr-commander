// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Which archive a file is: by its first bytes, then by its name (upstream
//! picks a WCX plugin or `multiarc.ini` packer by extension, then checks
//! the signature: `doublecmd/src/filesources/uarchivefilesourceutil.pas`).

use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read},
    path::Path,
};

/// Compression around a tar stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Compression {
    /// Plain `.tar`.
    None,
    /// `.tar.gz`, `.tgz`.
    Gzip,
    /// `.tar.bz2`, `.tbz2`, `.tbz`.
    Bzip2,
    /// `.tar.xz`, `.txz`.
    Xz,
    /// `.tar.zst`, `.tzst`.
    Zstd,
}

/// An archive format this crate reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    /// Zip (and `.jar`, `.apk`, `.odt`, … which are zips).
    Zip,
    /// A tar stream, maybe compressed.
    Tar(Compression),
    /// 7-Zip; read-only.
    SevenZ,
}

const ZIP_MAGIC: &[&[u8]] = &[b"PK\x03\x04", b"PK\x05\x06", b"PK\x07\x08"];
const SEVENZ_MAGIC: &[u8] = b"7z\xBC\xAF\x27\x1C";
const GZIP_MAGIC: &[u8] = b"\x1F\x8B";
const BZIP2_MAGIC: &[u8] = b"BZh";
const XZ_MAGIC: &[u8] = b"\xFD7zXZ\x00";
const ZSTD_MAGIC: &[u8] = b"\x28\xB5\x2F\xFD";

/// Documents that are zip archives inside.
const DOCUMENTS: &[&str] = &[".odt", ".ods", ".odp", ".docx", ".xlsx", ".epub"];

impl Format {
    /// Whether entries can be added and deleted (7z is read-only for now).
    pub fn is_writable(self) -> bool {
        !matches!(self, Self::SevenZ)
    }

    /// Whether `archive`, of this format, is encrypted in a way our own
    /// reader cannot read (7z with AES: names or data), so a plugin or an
    /// external archiver should read it. Reads the archive's header: not
    /// for the UI thread.
    pub fn is_encrypted(self, archive: &Path) -> bool {
        if self != Self::SevenZ {
            return false;
        }
        match sevenz_rust2::Archive::open(archive) {
            Ok(info) => (0..info.files.len()).any(|i| info.is_file_encrypted(i)),
            Err(sevenz_rust2::Error::PasswordRequired) => true,
            Err(sevenz_rust2::Error::UnsupportedCompressionMethod(method)) => {
                method.contains("AES")
            }
            Err(_) => false,
        }
    }

    /// The format a new archive gets from its name, e.g. `x.tar.gz`.
    pub fn from_name(name: &OsStr) -> Option<Self> {
        let name = name.to_str()?.to_ascii_lowercase();
        let ends = |suffixes: &[&str]| suffixes.iter().any(|s| name.ends_with(s));
        Some(if ends(&[".tar.gz", ".tgz"]) {
            Self::Tar(Compression::Gzip)
        } else if ends(&[".tar.bz2", ".tbz2", ".tbz"]) {
            Self::Tar(Compression::Bzip2)
        } else if ends(&[".tar.xz", ".txz"]) {
            Self::Tar(Compression::Xz)
        } else if ends(&[".tar.zst", ".tzst"]) {
            Self::Tar(Compression::Zstd)
        } else if ends(&[".tar"]) {
            Self::Tar(Compression::None)
        } else if ends(&[".zip", ".jar", ".apk"]) || ends(DOCUMENTS) {
            Self::Zip
        } else if ends(&[".7z"]) {
            Self::SevenZ
        } else {
            return None;
        })
    }

    /// Whether a file called `name` is a document that is a zip only inside,
    /// e.g. `x.xlsx`: people mean its application, not its contents.
    pub fn is_document(name: &OsStr) -> bool {
        name.to_str().is_some_and(|name| {
            let name = name.to_ascii_lowercase();
            DOCUMENTS.iter().any(|s| name.ends_with(s))
        })
    }

    /// Looks at the start of `path`. A compressed stream counts as a tar if
    /// its first block is a tar header or its name says tar; a bare `.gz`
    /// of one file is not an archive here.
    pub fn detect(path: &Path) -> io::Result<Option<Self>> {
        let mut head = [0u8; 8];
        let n = read_up_to(&mut File::open(path)?, &mut head)?;
        let head = &head[..n];
        if ZIP_MAGIC.iter().any(|m| head.starts_with(m)) {
            return Ok(Some(Self::Zip));
        }
        if head.starts_with(SEVENZ_MAGIC) {
            return Ok(Some(Self::SevenZ));
        }
        let compression = if head.starts_with(GZIP_MAGIC) {
            Compression::Gzip
        } else if head.starts_with(BZIP2_MAGIC) {
            Compression::Bzip2
        } else if head.starts_with(XZ_MAGIC) {
            Compression::Xz
        } else if head.starts_with(ZSTD_MAGIC) {
            Compression::Zstd
        } else {
            Compression::None
        };
        let named_tar = path
            .file_name()
            .and_then(Self::from_name)
            .is_some_and(|f| matches!(f, Self::Tar(_)));
        let mut block = [0u8; 512];
        let looks_like_tar = crate::read::decoder(File::open(path)?, compression)
            .and_then(|mut r| read_up_to(&mut r, &mut block))
            .is_ok_and(|n| n == 512 && is_tar_header(&block));
        Ok((looks_like_tar || named_tar).then_some(Self::Tar(compression)))
    }
}

/// A ustar/GNU magic, or an old-style header with a valid checksum.
fn is_tar_header(block: &[u8; 512]) -> bool {
    if &block[257..262] == b"ustar" {
        return true;
    }
    let stored = std::str::from_utf8(&block[148..156])
        .ok()
        .map(|s| s.trim_matches(|c: char| c == '\0' || c == ' '))
        .and_then(|s| u32::from_str_radix(s, 8).ok());
    let sum: u32 = block
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if (148..156).contains(&i) {
                32
            } else {
                u32::from(*b)
            }
        })
        .sum();
    block[0] != 0 && stored == Some(sum)
}

fn read_up_to(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let f = |n: &str| Format::from_name(OsStr::new(n));
        assert_eq!(f("a.TAR.GZ"), Some(Format::Tar(Compression::Gzip)));
        assert_eq!(f("a.tbz"), Some(Format::Tar(Compression::Bzip2)));
        assert_eq!(f("a.txz"), Some(Format::Tar(Compression::Xz)));
        assert_eq!(f("a.tar.zst"), Some(Format::Tar(Compression::Zstd)));
        assert_eq!(f("a.tar"), Some(Format::Tar(Compression::None)));
        assert_eq!(f("a.jar"), Some(Format::Zip));
        assert_eq!(f("a.7z"), Some(Format::SevenZ));
        assert_eq!(f("a.gz"), None);
        assert_eq!(f("a.txt"), None);
    }
}
