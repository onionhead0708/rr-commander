// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Byte-wise file comparison for Synchronize directories "by content"
//! (upstream `TSyncDirsCheckContentThread.CompareFiles`).

use std::{fs::File, io::Read, path::Path};

use dc_core::Control;

const BUFFER: usize = 1024 * 1024;

/// Whether `a` and `b` hold the same bytes; `done` gets the bytes read
/// from `a` so far. `Ok(None)` when `control` was cancelled.
pub fn same_content(
    a: &Path,
    b: &Path,
    control: &Control,
    done: &mut dyn FnMut(u64),
) -> std::io::Result<Option<bool>> {
    let (mut fa, mut fb) = (File::open(a)?, File::open(b)?);
    if fa.metadata()?.len() != fb.metadata()?.len() {
        return Ok(Some(false));
    }
    let mut ba = vec![0u8; BUFFER];
    let mut bb = vec![0u8; BUFFER];
    loop {
        if control.is_cancelled() {
            return Ok(None);
        }
        let n = read_full(&mut fa, &mut ba)?;
        let m = read_full(&mut fb, &mut bb)?;
        if n != m || ba[..n] != bb[..m] {
            return Ok(Some(false));
        }
        if n == 0 {
            return Ok(Some(true));
        }
        done(n as u64);
    }
}

fn read_full(file: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dc_core::{
        MaskList,
        sync::{Filter, Flags, Selected, Sides, State, Tree},
    };
    use std::{
        fs,
        time::{Duration, SystemTime},
    };

    fn set_time(path: &Path, secs_ago: u64) {
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(secs_ago))
            .unwrap();
    }

    #[test]
    fn compares_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, c) = (
            dir.path().join("a"),
            dir.path().join("b"),
            dir.path().join("c"),
        );
        fs::write(&a, b"hello").unwrap();
        fs::write(&b, b"hello").unwrap();
        fs::write(&c, b"hellO").unwrap();
        let control = Control::new();
        assert_eq!(
            same_content(&a, &b, &control, &mut |_| {}).unwrap(),
            Some(true)
        );
        assert_eq!(
            same_content(&a, &c, &control, &mut |_| {}).unwrap(),
            Some(false)
        );
    }

    #[test]
    fn scans_two_local_trees() {
        let left = tempfile::tempdir().unwrap();
        let right = tempfile::tempdir().unwrap();
        let (l, r) = (left.path(), right.path());
        fs::write(l.join("same.txt"), "x").unwrap();
        fs::write(r.join("same.txt"), "x").unwrap();
        fs::write(l.join("newer.txt"), "new").unwrap();
        fs::write(r.join("newer.txt"), "old").unwrap();
        set_time(&r.join("newer.txt"), 3600);
        fs::write(r.join("only-right.md"), "r").unwrap();
        fs::create_dir(l.join("sub")).unwrap();
        fs::write(l.join("sub/inner.txt"), "i").unwrap();
        let t = SystemTime::now();
        for p in [l.join("same.txt"), r.join("same.txt")] {
            fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_modified(t)
                .unwrap();
        }

        let source = crate::LocalFileSource;
        let sides = Sides {
            left: (&source, l),
            right: (&source, r),
        };
        let flags = Flags {
            subdirs: true,
            ..Flags::default()
        };
        let tree = Tree::scan(
            &sides,
            flags,
            &MaskList::new("*"),
            &Selected::default(),
            &Control::new(),
            &mut |_| {},
        )
        .unwrap();
        let rows = tree.rows(Filter::default());
        let shown: Vec<(String, State)> = rows
            .iter()
            .map(|&row| (tree.path(row), tree.rec(row).state))
            .collect();
        assert_eq!(
            shown,
            [
                ("newer.txt".to_owned(), State::CopyToRight),
                ("only-right.md".to_owned(), State::CopyToLeft),
                ("same.txt".to_owned(), State::Equal),
                ("sub".to_owned(), State::DoNothing),
                ("sub/inner.txt".to_owned(), State::CopyToRight),
            ]
        );
        // Masks limit the files.
        let txt = Tree::scan(
            &sides,
            flags,
            &MaskList::new("*.txt"),
            &Selected::default(),
            &Control::new(),
            &mut |_| {},
        )
        .unwrap();
        assert!(
            txt.rows(Filter::default())
                .iter()
                .all(|&row| !txt.path(row).ends_with(".md"))
        );
    }
}
