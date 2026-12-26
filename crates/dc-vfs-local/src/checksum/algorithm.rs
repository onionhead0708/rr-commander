// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The hash algorithms (upstream `THashAlgorithm`, `doublecmd/src/uhash.pas`).

use std::path::Path;

/// A hash algorithm, or rather a kind of checksum file: [`Algorithm::Sfv`]
/// and [`Algorithm::Crc32`] calculate the same and are written differently.
///
/// Upstream's BLAKE2sp, BLAKE2bp, CHECKSUM32, HAVAL, MD4, RIPEMD and Tiger
/// are not here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum Algorithm {
    /// CRC32 in a "simple file verification" file: `name crc`.
    Sfv,
    /// CRC32 as `crc *name`.
    Crc32,
    Md5,
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
    Sha3_224,
    Sha3_256,
    Sha3_384,
    Sha3_512,
    /// BLAKE2s with 256 bits.
    Blake2s,
    /// BLAKE2b with 512 bits.
    Blake2b,
    /// Upstream's default.
    Blake3,
    /// XXH3 with 128 bits; fast, no protection against forgery.
    Xxh3_128,
}

use Algorithm::*;

impl Default for Algorithm {
    /// `TfrmCheckSumCalc.RestoreProperties`, `doublecmd/src/fchecksumcalc.pas`.
    fn default() -> Self {
        Blake3
    }
}

impl Algorithm {
    /// All, the ones upstream shows as radio buttons (`HashFirst`) first and
    /// in its order; its form shows those in three columns.
    pub const ALL: [Self; 16] = [
        Sfv, Sha224, Sha3_224, Blake3, Sha256, Sha3_256, Xxh3_128, Sha384, Sha3_384, Sha1, Sha512,
        Sha3_512, // the rest, upstream's drop-down
        Blake2s, Blake2b, Crc32, Md5,
    ];

    /// How many of [`Algorithm::ALL`] upstream shows at first sight.
    pub const FIRST: usize = 12;

    /// Upstream's `HashName`, which it also stores in its settings
    /// (`Hash_Type`).
    pub fn name(self) -> &'static str {
        match self {
            Sfv => "sfv",
            Crc32 => "crc32",
            Md5 => "md5",
            Sha1 => "sha1_160",
            Sha224 => "sha2_224",
            Sha256 => "sha2_256",
            Sha384 => "sha2_384",
            Sha512 => "sha2_512",
            Sha3_224 => "sha3_224",
            Sha3_256 => "sha3_256",
            Sha3_384 => "sha3_384",
            Sha3_512 => "sha3_512",
            Blake2s => "blake2s",
            Blake2b => "blake2b",
            Blake3 => "blake3",
            Xxh3_128 => "xxh3_128",
        }
    }

    /// The usual spelling, for people.
    pub fn label(self) -> &'static str {
        match self {
            Sfv => "SFV",
            Crc32 => "CRC32",
            Md5 => "MD5",
            Sha1 => "SHA-1",
            Sha224 => "SHA-224",
            Sha256 => "SHA-256",
            Sha384 => "SHA-384",
            Sha512 => "SHA-512",
            Sha3_224 => "SHA3-224",
            Sha3_256 => "SHA3-256",
            Sha3_384 => "SHA3-384",
            Sha3_512 => "SHA3-512",
            Blake2s => "BLAKE2s",
            Blake2b => "BLAKE2b",
            Blake3 => "BLAKE3",
            Xxh3_128 => "XXH3-128",
        }
    }

    /// The algorithm with this [`Algorithm::name`].
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.name() == name)
    }

    /// The extension of its checksum files, without the dot (`HashFileExt`).
    /// All of SHA-3 share one: the length of the hashes tells them apart.
    pub fn extension(self) -> &'static str {
        match self {
            Sfv => "sfv",
            Crc32 => "crc32",
            Md5 => "md5",
            Sha1 => "sha",
            Sha224 => "sha224",
            Sha256 => "sha256",
            Sha384 => "sha384",
            Sha512 => "sha512",
            Sha3_224 | Sha3_256 | Sha3_384 | Sha3_512 => "sha3",
            Blake2s => "blake2s",
            Blake2b => "blake2b",
            Blake3 => "blake3",
            Xxh3_128 => "xxh128",
        }
    }

    /// Length of the hash in bytes.
    pub fn digest_len(self) -> usize {
        match self {
            Sfv | Crc32 => 4,
            Md5 | Xxh3_128 => 16,
            Sha1 => 20,
            Sha224 | Sha3_224 => 28,
            Sha256 | Sha3_256 | Blake2s | Blake3 => 32,
            Sha384 | Sha3_384 => 48,
            Sha512 | Sha3_512 | Blake2b => 64,
        }
    }

    /// `FileExtToHashAlg`, in any case; also `sha1`.
    /// `sha3` gives [`Algorithm::Sha3_224`], as upstream; the file's lines
    /// decide.
    pub fn from_extension(extension: &str) -> Option<Self> {
        let extension = extension.to_ascii_lowercase();
        if extension == "sha1" {
            return Some(Sha1);
        }
        [
            Sfv, Crc32, Md5, Sha1, Sha224, Sha256, Sha384, Sha512, Sha3_224, Blake2s, Blake2b,
            Blake3, Xxh3_128,
        ]
        .into_iter()
        .find(|a| a.extension() == extension)
    }

    /// The kind of checksum file `path` is by its name: upstream's
    /// extensions, and the `SHA256SUMS`, `name.md5sum` and `md5sum.txt` of
    /// the GNU world. `None`: not a checksum file.
    pub fn of_checksum_file(path: &Path) -> Option<Self> {
        let extension = path.extension().and_then(|e| e.to_str());
        if let Some(found) = extension.and_then(Self::from_extension) {
            return Some(found);
        }
        let name = path.file_name()?.to_str()?.to_ascii_lowercase();
        let name = name.strip_suffix(".txt").unwrap_or(&name);
        let last = name.rsplit('.').next().unwrap_or(name);
        let stem = last
            .strip_suffix("sums")
            .or_else(|| last.strip_suffix("sum"))?;
        // `b2sum` and `b3sum` have short names for theirs.
        match stem {
            "b2" => Some(Blake2b),
            "b3" => Some(Blake3),
            stem => Self::from_extension(stem.trim_end_matches(['-', '_'])),
        }
    }

    /// The algorithm of a pasted hash, by its length
    /// (`TfrmCheckSumCalc.edtSaveToChange`). Several have the same length;
    /// this is the most common one.
    pub fn guess_from_hash(hash: &str) -> Option<Self> {
        Some(match hash.len() {
            8 => Sfv,
            32 => Md5,
            40 => Sha1,
            56 => Sha224,
            64 => Sha256,
            96 => Sha384,
            128 => Sha512,
            _ => return None,
        })
    }

    /// The hash of `data` as lower-case hex digits.
    pub fn hash(self, data: &[u8]) -> String {
        let mut hasher = Hasher::new(self);
        hasher.update(data);
        hasher.finish()
    }
}

/// Reads the hash out of pasted text: a word that is a hash by itself
/// (`hash  name`), else all hex digits of it, as upstream's `TrimHash`
/// (`ab:cd:…`, `abcd ef01 …`).
pub fn trim_hash(text: &str) -> String {
    let hash = text.split_whitespace().find(|word| {
        word.bytes().all(|b| b.is_ascii_hexdigit()) && Algorithm::guess_from_hash(word).is_some()
    });
    match hash {
        // Eight digits may be one group of a hash written in groups.
        Some(hash) if hash.len() > 8 || text.trim() == hash => hash.to_owned(),
        _ => text.chars().filter(char::is_ascii_hexdigit).collect(),
    }
}

trait Digester: Send {
    fn update(&mut self, data: &[u8]);
    fn finish(self: Box<Self>) -> Vec<u8>;
}

/// The crates are of two generations of the `digest` traits.
macro_rules! digester {
    ($($krate:ident :: $ty:ident),* $(,)?) => {$(
        impl Digester for $krate::$ty {
            fn update(&mut self, data: &[u8]) {
                $krate::Digest::update(self, data);
            }
            fn finish(self: Box<Self>) -> Vec<u8> {
                $krate::Digest::finalize(*self).to_vec()
            }
        }
    )*};
}

digester!(
    md5::Md5,
    sha1::Sha1,
    sha2::Sha224,
    sha2::Sha256,
    sha2::Sha384,
    sha2::Sha512,
    sha3::Sha3_224,
    sha3::Sha3_256,
    sha3::Sha3_384,
    sha3::Sha3_512,
    blake2::Blake2s256,
    blake2::Blake2b512,
);

impl Digester for crc32fast::Hasher {
    fn update(&mut self, data: &[u8]) {
        self.update(data);
    }
    fn finish(self: Box<Self>) -> Vec<u8> {
        self.finalize().to_be_bytes().to_vec()
    }
}

impl Digester for blake3::Hasher {
    fn update(&mut self, data: &[u8]) {
        self.update(data);
    }
    fn finish(self: Box<Self>) -> Vec<u8> {
        self.finalize().as_bytes().to_vec()
    }
}

impl Digester for xxhash_rust::xxh3::Xxh3 {
    fn update(&mut self, data: &[u8]) {
        self.update(data);
    }
    fn finish(self: Box<Self>) -> Vec<u8> {
        self.digest128().to_be_bytes().to_vec()
    }
}

/// A running hash.
pub struct Hasher(Box<dyn Digester>);

impl Hasher {
    /// Nothing hashed yet.
    pub fn new(algorithm: Algorithm) -> Self {
        Self(match algorithm {
            Sfv | Crc32 => Box::new(crc32fast::Hasher::new()),
            Md5 => Box::new(md5::Md5::default()),
            Sha1 => Box::new(sha1::Sha1::default()),
            Sha224 => Box::new(sha2::Sha224::default()),
            Sha256 => Box::new(sha2::Sha256::default()),
            Sha384 => Box::new(sha2::Sha384::default()),
            Sha512 => Box::new(sha2::Sha512::default()),
            Sha3_224 => Box::new(sha3::Sha3_224::default()),
            Sha3_256 => Box::new(sha3::Sha3_256::default()),
            Sha3_384 => Box::new(sha3::Sha3_384::default()),
            Sha3_512 => Box::new(sha3::Sha3_512::default()),
            Blake2s => Box::new(blake2::Blake2s256::default()),
            Blake2b => Box::new(blake2::Blake2b512::default()),
            Blake3 => Box::new(blake3::Hasher::new()),
            Xxh3_128 => Box::new(xxhash_rust::xxh3::Xxh3::new()),
        })
    }

    /// Adds data.
    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    /// The hash as lower-case hex digits.
    pub fn finish(self) -> String {
        use std::fmt::Write as _;
        self.0.finish().iter().fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
    }
}
