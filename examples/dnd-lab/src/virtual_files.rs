// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A virtual folder for testing file promises before archive and remote
//! sources exist: entries that are generated, slowly, only when written, as
//! an archive entry is extracted or a remote file downloaded.

use std::{
    io::{self, Write as _},
    path::Path,
    sync::Arc,
    time::Duration,
};

use dc_dnd::{Cancel, FilePromise};

/// Name shown for the virtual folder in the header.
pub const FOLDER_NAME: &str = "virtual:/";

/// A generated file: `size` bytes of a repeating pattern, written in chunks
/// with a pause after each, so writing takes about `duration`.
pub struct GeneratedFile {
    name: String,
    size: u64,
    duration: Duration,
}

impl GeneratedFile {
    pub fn new(name: &str, size: u64, duration: Duration) -> Self {
        Self {
            name: name.to_owned(),
            size,
            duration,
        }
    }

    fn write(&self, dest: &Path, cancel: &Cancel) -> io::Result<()> {
        const CHUNK: u64 = 64 * 1024;
        let chunks = self.size.div_ceil(CHUNK).max(1);
        let pause = self.duration / u32::try_from(chunks).unwrap_or(u32::MAX);
        let mut file = std::fs::File::create_new(dest)?;
        let mut left = self.size;
        let mut offset = 0u64;
        while left > 0 {
            cancel.check()?;
            let len = left.min(CHUNK);
            let chunk: Vec<u8> = (offset..offset + len).map(pattern_byte).collect();
            file.write_all(&chunk)?;
            left -= len;
            offset += len;
            std::thread::sleep(pause);
        }
        if self.size == 0 {
            std::thread::sleep(self.duration);
        }
        file.sync_all()
    }
}

/// The byte at `offset` of every generated file, so tests can check content.
pub fn pattern_byte(offset: u64) -> u8 {
    b"dblcmdr virtual file\n"[(offset % 21) as usize]
}

impl FilePromise for GeneratedFile {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_dir(&self) -> bool {
        false
    }

    fn size_hint(&self) -> Option<u64> {
        Some(self.size)
    }

    fn write_to(&self, dest: &Path, cancel: &Cancel) -> io::Result<()> {
        self.write(dest, cancel)
    }
}

/// A generated directory tree.
pub struct GeneratedDir {
    name: String,
    /// Relative paths (with `/`) and their content.
    files: Vec<(String, Vec<u8>)>,
}

impl FilePromise for GeneratedDir {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_dir(&self) -> bool {
        true
    }

    fn write_to(&self, dest: &Path, cancel: &Cancel) -> io::Result<()> {
        std::fs::create_dir(dest)?;
        for (relative, content) in &self.files {
            cancel.check()?;
            let path = dest.join(relative);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, content)?;
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }
}

/// The entries of the virtual folder, as listed (directories first).
pub fn entries() -> Vec<Arc<dyn FilePromise>> {
    vec![
        Arc::new(GeneratedDir {
            name: "virtual folder".to_owned(),
            files: vec![
                ("inside.txt".to_owned(), b"inside\n".to_vec()),
                ("sub/deeper.txt".to_owned(), b"deeper\n".to_vec()),
            ],
        }),
        // Big enough that hovering, dropping and cancelling while it is
        // written can be tried by hand.
        Arc::new(GeneratedFile::new(
            "virtual big.bin",
            16 * 1024 * 1024,
            Duration::from_secs(3),
        )),
        Arc::new(GeneratedFile::new(
            "virtual note.txt",
            42,
            Duration::from_millis(300),
        )),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_file_has_its_size_and_pattern() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f");
        GeneratedFile::new("f", 100_000, Duration::ZERO)
            .write_to(&dest, &Cancel::new())
            .unwrap();
        let data = std::fs::read(&dest).unwrap();
        assert_eq!(data.len(), 100_000);
        assert!(
            data.iter()
                .enumerate()
                .all(|(i, b)| *b == pattern_byte(i as u64))
        );
    }

    #[test]
    fn generated_file_stops_when_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = Cancel::new();
        cancel.cancel();
        let err = GeneratedFile::new("f", 10, Duration::ZERO)
            .write_to(&dir.path().join("f"), &cancel)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn generated_dir_writes_nested_files() {
        let dir = tempfile::tempdir().unwrap();
        let folder = &entries()[0];
        assert!(folder.is_dir());
        let dest = dir.path().join(folder.name());
        folder.write_to(&dest, &Cancel::new()).unwrap();
        assert_eq!(
            std::fs::read(dest.join("sub/deeper.txt")).unwrap(),
            b"deeper\n"
        );
    }
}
