// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Archives end to end, on temp dirs.

use std::{
    ffi::OsStr,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use dc_core::{
    ask::{Answer, Choice, Question, QuestionKind},
    control::Control,
    operation::{OpContext, OpError, OpOutcome, Operation},
    options::FileExists,
    source::{Capabilities, FileSource, SourceError},
};

use crate::{
    ArchiveFileSource, ArchiveToArchiveOperation, Compression, DeleteInArchiveOperation,
    ExtractOperation, ExtractOptions, Format, MakeArchiveDirOperation, MoveInOperation,
    MoveOutOperation, PackOperation, PackOptions, Rename, TestArchiveOperation,
};

type Log = Arc<Mutex<Vec<QuestionKind>>>;

fn run(
    op: &mut dyn Operation,
    answers: Vec<Choice>,
) -> (Result<OpOutcome, OpError>, Vec<QuestionKind>) {
    let log = Log::default();
    let seen = log.clone();
    let answers = Mutex::new(answers.into_iter());
    let asker = Box::new(move |q: &Question| {
        seen.lock().unwrap().push(q.kind.clone());
        Answer::from(answers.lock().unwrap().next().expect("unexpected question"))
    });
    let mut ctx = OpContext::new(Control::new(), asker, None);
    let result = op.run(&mut ctx);
    let asked = log.lock().unwrap().clone();
    (result, asked)
}

fn ok(op: &mut dyn Operation) -> OpOutcome {
    let (result, asked) = run(op, vec![]);
    assert!(asked.is_empty(), "{asked:?}");
    result.unwrap()
}

/// 2023-11-14 22:13:20 UTC, an even second for zip's DOS times.
fn fixed_time() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
}

/// `dir/a.txt`, `dir/sub/b.bin`, `dir/empty/`, and on Unix `dir/link -> a.txt`.
fn source_tree(root: &Path) -> PathBuf {
    let dir = root.join("dir");
    fs::create_dir_all(dir.join("sub")).unwrap();
    fs::create_dir_all(dir.join("empty")).unwrap();
    fs::write(dir.join("a.txt"), b"alpha").unwrap();
    let big: Vec<u8> = (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect();
    fs::write(dir.join("sub/b.bin"), &big).unwrap();
    let f = fs::File::options()
        .write(true)
        .open(dir.join("a.txt"))
        .unwrap();
    f.set_modified(fixed_time()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir.join("a.txt"), fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink("a.txt", dir.join("link")).unwrap();
    }
    dir
}

fn names(source: &ArchiveFileSource, dir: &str) -> Vec<String> {
    let mut names: Vec<String> = source
        .list(Path::new(dir), 2)
        .unwrap()
        .flat_map(|batch| batch.unwrap())
        .map(|e| e.name.into_string().unwrap())
        .collect();
    names.sort();
    names
}

const WRITABLE: &[(&str, Format)] = &[
    ("t.zip", Format::Zip),
    ("t.tar", Format::Tar(Compression::None)),
    ("t.tar.gz", Format::Tar(Compression::Gzip)),
    ("t.tar.bz2", Format::Tar(Compression::Bzip2)),
    ("t.tar.xz", Format::Tar(Compression::Xz)),
    ("t.tar.zst", Format::Tar(Compression::Zstd)),
];

#[test]
fn pack_list_and_extract_every_writable_format() {
    for (name, format) in WRITABLE {
        let tmp = tempfile::tempdir().unwrap();
        let dir = source_tree(tmp.path());
        let archive = tmp.path().join(name);
        assert_eq!(Format::from_name(OsStr::new(name)), Some(*format));
        ok(&mut PackOperation::new(
            archive.clone(),
            *format,
            "",
            vec![dir],
            PackOptions::default(),
        ));

        let source = ArchiveFileSource::open(&archive).unwrap();
        assert_eq!(source.format(), *format, "{name}");
        assert!(source.capabilities().contains(Capabilities::COPY_IN));
        assert_eq!(names(&source, "/"), vec!["dir"], "{name}");
        let mut expected = vec!["a.txt", "empty", "link", "sub"];
        if !cfg!(unix) {
            expected.retain(|n| *n != "link");
        }
        assert_eq!(names(&source, "/dir"), expected, "{name}");
        assert_eq!(names(&source, "dir/sub"), vec!["b.bin"], "{name}");
        assert!(matches!(
            source.list(Path::new("/nope"), 10),
            Err(SourceError::Io { .. })
        ));

        let out = tmp.path().join("out");
        fs::create_dir(&out).unwrap();
        ok(&mut ExtractOperation::new(
            archive.clone(),
            *format,
            "",
            vec!["dir".into()],
            out.clone(),
            ExtractOptions::default(),
        ));
        assert_eq!(fs::read(out.join("dir/a.txt")).unwrap(), b"alpha", "{name}");
        assert_eq!(
            fs::read(out.join("dir/sub/b.bin")).unwrap(),
            fs::read(tmp.path().join("dir/sub/b.bin")).unwrap(),
            "{name}"
        );
        assert!(out.join("dir/empty").is_dir(), "{name}");
        let meta = fs::metadata(out.join("dir/a.txt")).unwrap();
        assert_eq!(meta.modified().unwrap(), fixed_time(), "{name}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(meta.permissions().mode() & 0o777, 0o640, "{name}");
            assert_eq!(
                fs::read_link(out.join("dir/link")).unwrap(),
                Path::new("a.txt"),
                "{name}"
            );
        }
    }
}

#[test]
fn extract_relative_to_the_panel_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = source_tree(tmp.path());
    let archive = tmp.path().join("t.zip");
    ok(&mut PackOperation::new(
        archive.clone(),
        Format::Zip,
        "",
        vec![dir],
        PackOptions::default(),
    ));
    let out = tmp.path().join("out");
    fs::create_dir(&out).unwrap();
    ok(&mut ExtractOperation::new(
        archive,
        Format::Zip,
        "dir",
        vec!["dir/sub".into(), "dir/a.txt".into()],
        out.clone(),
        ExtractOptions::default(),
    ));
    assert!(out.join("sub/b.bin").is_file());
    assert!(out.join("a.txt").is_file());
    assert!(!out.join("dir").exists());
    assert!(!out.join("empty").exists());
}

#[test]
fn extract_applies_the_file_exists_rules() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = source_tree(tmp.path());
    let archive = tmp.path().join("t.tar.gz");
    let format = Format::Tar(Compression::Gzip);
    ok(&mut PackOperation::new(
        archive.clone(),
        format,
        "",
        vec![dir],
        PackOptions::default(),
    ));
    let out = tmp.path().join("out");
    fs::create_dir(&out).unwrap();
    let extract = |file_exists| {
        ExtractOperation::new(
            archive.clone(),
            format,
            "dir",
            vec!["dir/a.txt".into()],
            out.clone(),
            ExtractOptions {
                file_exists,
                ..ExtractOptions::default()
            },
        )
    };
    fs::write(out.join("a.txt"), b"mine").unwrap();
    let (result, asked) = run(&mut extract(FileExists::Skip), vec![]);
    assert!(!result.unwrap().complete);
    assert!(asked.is_empty());
    assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"mine");

    let (result, asked) = run(
        &mut extract(FileExists::Ask),
        vec![Choice::AutoRenameSource],
    );
    assert!(result.unwrap().complete);
    assert!(matches!(asked[..], [QuestionKind::FileExists { .. }]));
    assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"mine");
    assert_eq!(fs::read(out.join("Copy (1) a.txt")).unwrap(), b"alpha");

    let (result, _) = run(&mut extract(FileExists::Ask), vec![Choice::Overwrite]);
    assert!(result.unwrap().complete);
    assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"alpha");
}

#[test]
fn packing_over_an_entry_asks_and_never_duplicates() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("note.txt");
    let archive = tmp.path().join("t.zip");
    fs::write(&file, b"one").unwrap();
    let pack = || {
        PackOperation::new(
            archive.clone(),
            Format::Zip,
            "docs",
            vec![file.clone()],
            PackOptions::default(),
        )
    };
    ok(&mut pack());
    fs::write(&file, b"two").unwrap();

    let (result, asked) = run(&mut pack(), vec![Choice::Skip]);
    assert!(!result.unwrap().complete);
    assert!(
        matches!(&asked[..], [QuestionKind::FileExists { target, .. }] if target.path.ends_with("docs/note.txt"))
    );
    let source = ArchiveFileSource::open(&archive).unwrap();
    assert_eq!(read_entry(&archive, Format::Zip, "docs/note.txt"), b"one");

    let (result, _) = run(&mut pack(), vec![Choice::Overwrite]);
    assert!(result.unwrap().complete);
    assert_eq!(read_entry(&archive, Format::Zip, "docs/note.txt"), b"two");
    assert_eq!(names(&source, "/docs"), vec!["note.txt"]);
    assert_eq!(source.index().unwrap().items().len(), 2);
}

#[test]
fn a_cancelled_pack_leaves_the_archive_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("x");
    fs::write(&file, b"1").unwrap();
    let archive = tmp.path().join("t.tar");
    let format = Format::Tar(Compression::None);
    let pack = || {
        PackOperation::new(
            archive.clone(),
            format,
            "",
            vec![file.clone()],
            PackOptions::default(),
        )
    };
    ok(&mut pack());
    let before = fs::read(&archive).unwrap();
    let (result, _) = run(&mut pack(), vec![Choice::Cancel]);
    assert!(matches!(result, Err(OpError::Aborted)));
    assert_eq!(fs::read(&archive).unwrap(), before);
    let mut left: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, vec!["t.tar", "x"]);
}

#[test]
fn deleting_entries_rewrites_the_archive() {
    for (name, format) in WRITABLE {
        let tmp = tempfile::tempdir().unwrap();
        let dir = source_tree(tmp.path());
        let archive = tmp.path().join(name);
        ok(&mut PackOperation::new(
            archive.clone(),
            *format,
            "",
            vec![dir],
            PackOptions::default(),
        ));
        ok(&mut DeleteInArchiveOperation::new(
            archive.clone(),
            *format,
            vec!["dir/sub".into(), "/dir/a.txt".into()],
        ));
        let source = ArchiveFileSource::open(&archive).unwrap();
        let mut expected = vec!["empty"];
        if cfg!(unix) {
            expected.push("link");
        }
        assert_eq!(names(&source, "/dir"), expected, "{name}");
    }
}

#[test]
fn seven_zip_is_read_and_extracted_but_not_changed() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(src.join("inner")).unwrap();
    fs::write(src.join("inner/x.txt"), b"seven").unwrap();
    fs::write(src.join("top.txt"), b"top").unwrap();
    let archive = tmp.path().join("t.7z");
    sevenz_rust2::compress_to_path(&src, &archive).unwrap();

    let source = ArchiveFileSource::open(&archive).unwrap();
    assert_eq!(source.format(), Format::SevenZ);
    assert!(!source.capabilities().contains(Capabilities::COPY_IN));
    assert_eq!(names(&source, "/"), vec!["inner", "top.txt"]);
    let out = tmp.path().join("out");
    fs::create_dir(&out).unwrap();
    ok(&mut ExtractOperation::new(
        archive.clone(),
        Format::SevenZ,
        "",
        vec![],
        out.clone(),
        ExtractOptions::default(),
    ));
    assert_eq!(fs::read(out.join("inner/x.txt")).unwrap(), b"seven");
    assert_eq!(fs::read(out.join("top.txt")).unwrap(), b"top");

    let (result, _) = run(
        &mut PackOperation::new(
            archive,
            Format::SevenZ,
            "",
            vec![src],
            PackOptions::default(),
        ),
        vec![],
    );
    assert!(matches!(result, Err(OpError::Invalid(_))));
}

#[test]
fn names_that_climb_out_are_never_listed_or_extracted() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("evil.zip");
    {
        let mut w = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        w.start_file("../evil.txt", options).unwrap();
        w.write_all(b"evil").unwrap();
        w.start_file("ok.txt", options).unwrap();
        w.write_all(b"ok").unwrap();
        w.finish().unwrap();
    }
    let source = ArchiveFileSource::open(&archive).unwrap();
    assert_eq!(names(&source, "/"), vec!["ok.txt"]);
    let out = tmp.path().join("out");
    fs::create_dir(&out).unwrap();
    ok(&mut ExtractOperation::new(
        archive,
        Format::Zip,
        "",
        vec![],
        out.clone(),
        ExtractOptions::default(),
    ));
    assert!(out.join("ok.txt").exists());
    assert!(!tmp.path().join("evil.txt").exists());
}

#[cfg(unix)]
#[test]
fn files_are_never_written_through_an_extracted_link() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = tmp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let archive = tmp.path().join("evil.tar");
    {
        let mut b = tar::Builder::new(fs::File::create(&archive).unwrap());
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        b.append_link(&mut h, "link", &outside).unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_size(5);
        h.set_mode(0o644);
        b.append_data(&mut h, "link/pwned", &b"pwned"[..]).unwrap();
        b.finish().unwrap();
    }
    let out = tmp.path().join("out");
    fs::create_dir(&out).unwrap();
    let (result, asked) = run(
        &mut ExtractOperation::new(
            archive,
            Format::Tar(Compression::None),
            "",
            vec![],
            out.clone(),
            ExtractOptions::default(),
        ),
        vec![Choice::Skip],
    );
    assert!(!result.unwrap().complete);
    assert!(matches!(
        &asked[..],
        [QuestionKind::Error {
            action: "extract",
            ..
        }]
    ));
    assert!(
        fs::symlink_metadata(out.join("link"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(!outside.join("pwned").exists());
}

#[test]
fn formats_are_told_by_content() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("f");
    fs::write(&file, b"x").unwrap();
    let archive = tmp.path().join("t.tar.zst");
    let format = Format::Tar(Compression::Zstd);
    ok(&mut PackOperation::new(
        archive.clone(),
        format,
        "",
        vec![file.clone()],
        PackOptions::default(),
    ));
    let renamed = tmp.path().join("data.bin");
    fs::rename(&archive, &renamed).unwrap();
    assert_eq!(Format::detect(&renamed).unwrap(), Some(format));
    assert!(matches!(
        ArchiveFileSource::open(&file),
        Err(SourceError::Unsupported)
    ));
}

/// The data of one archive entry.
fn read_entry(archive: &Path, format: Format, path: &str) -> Vec<u8> {
    let mut out = None;
    crate::read::for_each(archive, format, false, &mut |item, data| {
        if item.path == path {
            let mut buf = Vec::new();
            std::io::Read::read_to_end(data.unwrap(), &mut buf)?;
            out = Some(buf);
            return Ok(false);
        }
        Ok(true)
    })
    .unwrap();
    out.expect("entry not found")
}

#[test]
fn one_entry_is_written_at_the_given_path() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = source_tree(tmp.path());
    for (name, format) in [
        ("t.zip", Format::Zip),
        ("t.tar.gz", Format::from_name("t.tar.gz".as_ref()).unwrap()),
    ] {
        let archive = tmp.path().join(name);
        ok(&mut PackOperation::new(
            archive.clone(),
            format,
            "",
            vec![dir.clone()],
            PackOptions::default(),
        ));
        let out = tmp.path().join(format!("out-{name}"));
        fs::create_dir(&out).unwrap();
        crate::extract_entry(
            &archive,
            format,
            "dir/a.txt",
            &out.join("renamed.txt"),
            &|| false,
        )
        .unwrap();
        assert_eq!(fs::read(out.join("renamed.txt")).unwrap(), b"alpha");
        assert_eq!(
            fs::metadata(out.join("renamed.txt"))
                .unwrap()
                .modified()
                .unwrap(),
            fixed_time()
        );
        crate::extract_entry(&archive, format, "dir/sub", &out.join("sub"), &|| false).unwrap();
        assert_eq!(fs::read(out.join("sub/b.bin")).unwrap().len(), 200_000);
        assert!(
            crate::extract_entry(&archive, format, "dir/missing", &out.join("m"), &|| false)
                .is_err()
        );
        let cancelled = crate::extract_entry(&archive, format, "dir/sub", &out.join("c"), &|| true);
        assert_eq!(
            cancelled.unwrap_err().kind(),
            std::io::ErrorKind::Interrupted
        );
        // Never over an existing file.
        assert!(
            crate::extract_entry(
                &archive,
                format,
                "dir/a.txt",
                &out.join("renamed.txt"),
                &|| false
            )
            .is_err()
        );
    }
}

#[test]
fn testing_finds_intact_and_damaged_archives() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = source_tree(tmp.path());
    for (name, format) in [
        ("t.zip", Format::Zip),
        ("t.tar.gz", Format::Tar(Compression::Gzip)),
        ("t.tar.xz", Format::Tar(Compression::Xz)),
    ] {
        let archive = tmp.path().join(name);
        ok(&mut PackOperation::new(
            archive.clone(),
            format,
            "",
            vec![dir.clone()],
            PackOptions::default(),
        ));
        ok(&mut TestArchiveOperation::new(vec![archive.clone()]));
        // Flip a byte in the middle, inside the compressed data of b.bin.
        let mut bytes = fs::read(&archive).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0x55;
        let damaged = tmp.path().join(format!("bad-{name}"));
        fs::write(&damaged, bytes).unwrap();
        let (result, _) = run(&mut TestArchiveOperation::new(vec![damaged]), vec![]);
        assert!(
            matches!(result, Err(OpError::Io { .. })),
            "{name}: damage not found: {result:?}"
        );
    }
}

#[test]
fn testing_refuses_non_archives() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("plain.txt");
    fs::write(&file, "not an archive").unwrap();
    let (result, _) = run(&mut TestArchiveOperation::new(vec![file]), vec![]);
    assert!(matches!(result, Err(OpError::Invalid(_))), "{result:?}");
}

fn packed_tree(tmp: &Path, name: &str, format: Format) -> PathBuf {
    let dir = source_tree(tmp);
    let archive = tmp.join(name);
    ok(&mut PackOperation::new(
        archive.clone(),
        format,
        "",
        vec![dir.clone()],
        PackOptions::default(),
    ));
    fs::remove_dir_all(dir).unwrap();
    archive
}

#[test]
fn moving_out_deletes_only_what_was_extracted() {
    for (name, format) in WRITABLE {
        let tmp = tempfile::tempdir().unwrap();
        let archive = packed_tree(tmp.path(), name, *format);
        let out = tmp.path().join("out");
        fs::create_dir_all(out.join("sub")).unwrap();
        fs::write(out.join("sub/b.bin"), b"mine").unwrap();
        let mut op = MoveOutOperation::new(
            archive.clone(),
            *format,
            "dir",
            vec!["dir/a.txt".into(), "dir/sub".into(), "dir/empty".into()],
            out.clone(),
            ExtractOptions {
                file_exists: FileExists::Skip,
                ..ExtractOptions::default()
            },
        );
        let (result, asked) = run(&mut op, vec![]);
        assert!(asked.is_empty());
        assert!(!result.unwrap().complete, "{name}");
        assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"alpha");
        assert_eq!(fs::read(out.join("sub/b.bin")).unwrap(), b"mine");
        let source = ArchiveFileSource::open(&archive).unwrap();
        let mut expected = vec!["link", "sub"];
        if !cfg!(unix) {
            expected.retain(|n| *n != "link");
        }
        assert_eq!(names(&source, "dir"), expected, "{name}");
        assert_eq!(names(&source, "dir/sub"), vec!["b.bin"], "{name}");
    }
}

#[test]
fn moving_out_of_seven_zip_is_refused_before_extracting() {
    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join("out");
    let mut op = MoveOutOperation::new(
        tmp.path().join("x.7z"),
        Format::SevenZ,
        "",
        vec!["a".into()],
        out.clone(),
        ExtractOptions::default(),
    );
    assert!(matches!(run(&mut op, vec![]).0, Err(OpError::Invalid(_))));
    assert!(!out.exists());
}

#[test]
fn moving_in_deletes_the_packed_local_items() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = source_tree(tmp.path());
    let archive = tmp.path().join("t.zip");
    // An entry in the way: the local file it would replace stays.
    ok(&mut PackOperation::new(
        archive.clone(),
        Format::Zip,
        "",
        vec![dir.join("a.txt")],
        PackOptions::default(),
    ));
    let mut op = MoveInOperation::new(
        archive.clone(),
        Format::Zip,
        "",
        vec![dir.join("a.txt"), dir.join("sub"), dir.join("empty")],
        PackOptions {
            file_exists: FileExists::Skip,
            rename: None,
        },
    );
    assert!(!ok(&mut op).complete);
    assert!(dir.join("a.txt").exists());
    assert!(!dir.join("sub").exists());
    assert!(!dir.join("empty").exists());
    let source = ArchiveFileSource::open(&archive).unwrap();
    assert_eq!(names(&source, ""), vec!["a.txt", "empty", "sub"]);
    assert_eq!(names(&source, "sub"), vec!["b.bin"]);

    let mut op = MoveInOperation::new(
        archive,
        Format::Zip,
        "",
        vec![dir.join("a.txt")],
        PackOptions {
            file_exists: FileExists::Overwrite,
            rename: None,
        },
    );
    assert!(ok(&mut op).complete);
    assert!(!dir.join("a.txt").exists());
}

#[test]
fn copying_and_moving_between_archives() {
    let tmp = tempfile::tempdir().unwrap();
    let from = packed_tree(tmp.path(), "from.tar.gz", Format::Tar(Compression::Gzip));
    let from = (from, Format::Tar(Compression::Gzip));
    let to = (tmp.path().join("to.zip"), Format::Zip);
    let mut copy = ArchiveToArchiveOperation::new(
        from.clone(),
        "dir",
        vec!["dir/sub".into()],
        to.clone(),
        "in",
        PackOptions::default(),
        false,
    );
    assert!(ok(&mut copy).complete);
    let target = ArchiveFileSource::open(&to.0).unwrap();
    assert_eq!(names(&target, "in/sub"), vec!["b.bin"]);
    let source = ArchiveFileSource::open(&from.0).unwrap();
    assert!(names(&source, "dir").contains(&"sub".to_owned()));

    let mut move_ = ArchiveToArchiveOperation::new(
        from.clone(),
        "dir",
        vec!["dir/sub".into(), "dir/a.txt".into()],
        to.clone(),
        "",
        PackOptions::default(),
        true,
    );
    assert!(ok(&mut move_).complete);
    let target = ArchiveFileSource::open(&to.0).unwrap();
    assert_eq!(names(&target, ""), vec!["a.txt", "in", "sub"]);
    assert_eq!(read_entry(&to.0, Format::Zip, "a.txt"), b"alpha");
    let source = ArchiveFileSource::open(&from.0).unwrap();
    let mut expected = vec!["empty", "link"];
    if !cfg!(unix) {
        expected.retain(|n| *n != "link");
    }
    assert_eq!(names(&source, "dir"), expected);

    // Within one archive, into another directory.
    let mut within = ArchiveToArchiveOperation::new(
        to.clone(),
        "",
        vec!["a.txt".into()],
        to.clone(),
        "in",
        PackOptions::default(),
        true,
    );
    assert!(ok(&mut within).complete);
    let target = ArchiveFileSource::open(&to.0).unwrap();
    assert_eq!(names(&target, ""), vec!["in", "sub"]);
    assert_eq!(names(&target, "in"), vec!["a.txt", "sub"]);
}

/// An archive that makes a link and then writes "through" it.
#[cfg(unix)]
#[test]
fn promises_never_write_through_a_link_of_the_archive() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let archive = dir.path().join("evil.tar");
    let mut tar = tar::Builder::new(fs::File::create(&archive).unwrap());
    let mut link = tar::Header::new_gnu();
    link.set_entry_type(tar::EntryType::Symlink);
    link.set_size(0);
    link.set_mode(0o777);
    tar.append_link(&mut link, "d/x", &outside).unwrap();
    for (name, kind) in [
        ("d/x/evil", tar::EntryType::Regular),
        ("d/x/sub", tar::EntryType::Directory),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_size(0);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, name, std::io::empty())
            .unwrap();
    }
    tar.into_inner().unwrap();
    let format = Format::Tar(crate::Compression::None);

    // The link is inside the promised directory, or is the promised entry.
    for (entry, name) in [("d", "d"), ("d/x", "x")] {
        let dest = dir.path().join("drop").join(name);
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        let result = crate::extract_entry(&archive, format, entry, &dest, &|| false);
        assert!(result.is_err(), "{entry}");
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0, "{entry}");
    }
}

/// Files named `names`, each with its name and some more as contents.
fn files(dir: &Path, names: &[&str]) -> Vec<PathBuf> {
    fs::create_dir_all(dir).unwrap();
    names
        .iter()
        .map(|name| {
            let path = dir.join(name);
            fs::write(&path, format!("contents of {name}")).unwrap();
            path
        })
        .collect()
}

fn left_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn tar() -> Format {
    Format::Tar(Compression::None)
}

#[cfg(unix)]
#[test]
fn a_link_to_an_archive_stays_a_link() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    let tmp = tempfile::tempdir().unwrap();
    let (real, links) = (tmp.path().join("real"), tmp.path().join("links"));
    fs::create_dir(&real).unwrap();
    fs::create_dir(&links).unwrap();
    let sources = files(&tmp.path().join("src"), &["a", "b"]);
    symlink("../real/t.zip", links.join("second.zip")).unwrap();
    symlink("second.zip", links.join("first.zip")).unwrap();
    let link = links.join("first.zip");
    let pack = |source: &PathBuf| {
        ok(&mut PackOperation::new(
            link.clone(),
            Format::Zip,
            "",
            vec![source.clone()],
            PackOptions::default(),
        ))
    };
    // The file the links lead to is created, then replaced.
    pack(&sources[0]);
    let archive = real.join("t.zip");
    fs::set_permissions(&archive, fs::Permissions::from_mode(0o640)).unwrap();
    pack(&sources[1]);
    ok(&mut DeleteInArchiveOperation::new(
        link.clone(),
        Format::Zip,
        vec!["a".into()],
    ));
    for link in [&link, &links.join("second.zip")] {
        assert!(fs::symlink_metadata(link).unwrap().is_symlink());
    }
    let metadata = fs::symlink_metadata(&archive).unwrap();
    assert!(metadata.is_file());
    assert_eq!(metadata.permissions().mode() & 0o777, 0o640);
    let source = ArchiveFileSource::open(&archive).unwrap();
    assert_eq!(names(&source, ""), ["b"]);
    assert_eq!(left_in(&real), ["t.zip"]);
    assert_eq!(left_in(&links), ["first.zip", "second.zip"]);
}

#[test]
fn an_archive_changed_meanwhile_is_not_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    let sources = files(tmp.path(), &["a"]);
    let archive = tmp.path().join("t.tar");
    let pack = || {
        PackOperation::new(
            archive.clone(),
            tar(),
            "",
            sources.clone(),
            PackOptions::default(),
        )
    };
    ok(&mut pack());
    // While the question is open.
    let other = archive.clone();
    let asker = Box::new(move |_: &Question| {
        fs::write(&other, "somebody else's").unwrap();
        Answer::from(Choice::Overwrite)
    });
    let mut ctx = OpContext::new(Control::new(), asker, None);
    assert!(matches!(pack().run(&mut ctx), Err(OpError::Io { .. })));
    assert_eq!(fs::read(&archive).unwrap(), b"somebody else's");
    assert_eq!(left_in(tmp.path()), ["a", "t.tar"]);
}

#[test]
fn sources_of_the_same_name() {
    let tmp = tempfile::tempdir().unwrap();
    let one = files(&tmp.path().join("1"), &["x"]).remove(0);
    let two = files(&tmp.path().join("2"), &["x"]).remove(0);
    fs::write(&two, "two").unwrap();
    for (choice, stays) in [(Choice::Overwrite, &one), (Choice::Skip, &two)] {
        let archive = tmp.path().join(format!("{choice:?}.tar"));
        let mut op = MoveInOperation::new(
            archive.clone(),
            tar(),
            "",
            vec![one.clone(), two.clone()],
            PackOptions::default(),
        );
        let (result, asked) = run(&mut op, vec![choice]);
        assert!(!result.unwrap().complete);
        assert_eq!(asked.len(), 1);
        assert_eq!(one.exists(), *stays == one, "{choice:?}");
        assert_eq!(two.exists(), *stays == two, "{choice:?}");
        // For the next round.
        fs::write(&one, "contents of x").unwrap();
        fs::write(&two, "two").unwrap();
    }
    let packed = |name| read_entry(&tmp.path().join(name), tar(), "x");
    assert_eq!(packed("Overwrite.tar"), b"two");
    assert_eq!(packed("Skip.tar"), b"contents of x");
}

/// A tar with these files, also several of the same name.
fn raw_tar(path: &Path, entries: &[(&str, &str)]) {
    let mut b = tar::Builder::new(fs::File::create(path).unwrap());
    for (name, data) in entries {
        let mut h = tar::Header::new_gnu();
        h.set_mode(0o644);
        if let Some(target) = data.strip_prefix("->") {
            h.set_entry_type(tar::EntryType::Link);
            h.set_size(0);
            b.append_link(&mut h, name, target).unwrap();
        } else {
            h.set_size(data.len() as u64);
            b.append_data(&mut h, name, data.as_bytes()).unwrap();
        }
    }
    b.finish().unwrap();
}

#[test]
fn an_entry_there_twice_is_only_moved_whole() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("t.tar");
    raw_tar(&archive, &[("x", "one"), ("x", "two")]);
    let before = fs::read(&archive).unwrap();
    let mut op = MoveOutOperation::new(
        archive.clone(),
        tar(),
        "",
        vec!["x".into()],
        tmp.path().join("out"),
        ExtractOptions::default(),
    );
    // The second one is not wanted: both stay.
    let (result, _) = run(&mut op, vec![Choice::Skip]);
    assert!(!result.unwrap().complete);
    assert_eq!(fs::read(&archive).unwrap(), before);
}

#[test]
fn data_of_a_deleted_entry_goes_to_its_hard_links() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("t.tar");
    raw_tar(
        &archive,
        &[
            ("a", "shared"),
            ("d/gone", "->a"),
            ("d/b", "->a"),
            ("c", "->a"),
            ("z", "z"),
        ],
    );
    ok(&mut DeleteInArchiveOperation::new(
        archive.clone(),
        tar(),
        vec!["a".into(), "d/gone".into()],
    ));
    let out = tmp.path().join("out");
    ok(&mut ExtractOperation::new(
        archive.clone(),
        tar(),
        "",
        vec![],
        out.clone(),
        ExtractOptions::default(),
    ));
    assert_eq!(left_in(&out), ["c", "d", "z"]);
    assert_eq!(left_in(&out.join("d")), ["b"]);
    for name in ["c", "d/b"] {
        assert_eq!(fs::read(out.join(name)).unwrap(), b"shared", "{name}");
    }
}

#[test]
fn moving_within_an_archive_never_loses_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("t.tar");
    let reset = || {
        raw_tar(
            &archive,
            &[("x/x/f", "outer"), ("x/x/x/f", "inner"), ("x/g", "g")],
        );
    };
    let op = |item: &str, dest: &str| {
        ArchiveToArchiveOperation::new(
            (archive.clone(), tar()),
            item.rsplit_once('/').map_or("", |(base, _)| base),
            vec![item.into()],
            (archive.clone(), tar()),
            dest,
            PackOptions::default(),
            true,
        )
    };
    // Where it is, and into itself.
    reset();
    let before = fs::read(&archive).unwrap();
    for (item, dest) in [("x/g", "x"), ("x", "x"), ("x", "x/x")] {
        let (result, _) = run(&mut op(item, dest), vec![]);
        assert!(matches!(result, Err(OpError::Invalid(_))), "{item} {dest}");
        assert_eq!(fs::read(&archive).unwrap(), before);
    }
    // What lands inside the moved directory is not deleted with it.
    let (result, asked) = run(&mut op("x/x", ""), vec![Choice::Overwrite]);
    result.unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(read_entry(&archive, tar(), "x/f"), b"outer");
    assert_eq!(read_entry(&archive, tar(), "x/x/f"), b"inner");
    let source = ArchiveFileSource::open(&archive).unwrap();
    assert_eq!(names(&source, "x/x"), ["f"]);
}

/// Files that appear in the archive while it is being moved out stay there.
#[test]
fn moving_out_of_an_archive_changed_meanwhile() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("t.tar");
    raw_tar(&archive, &[("d/a", "a")]);
    let out = tmp.path().join("out");
    files(&out.join("d"), &["a"]);
    let other = archive.clone();
    let asker = Box::new(move |_: &Question| {
        raw_tar(&other, &[("d/a", "a"), ("d/new", "new")]);
        Answer::from(Choice::Overwrite)
    });
    let mut ctx = OpContext::new(Control::new(), asker, None);
    let mut op = MoveOutOperation::new(
        archive.clone(),
        tar(),
        "",
        vec!["d".into()],
        out,
        ExtractOptions::default(),
    );
    assert!(matches!(op.run(&mut ctx), Err(OpError::Io { .. })));
    let source = ArchiveFileSource::open(&archive).unwrap();
    assert_eq!(names(&source, "d"), ["a", "new"]);
}

fn renamed(to: &str) -> PackOptions {
    PackOptions {
        rename: Some(to.into()),
        ..PackOptions::default()
    }
}

#[test]
fn folders_are_made_in_archives() {
    let tmp = tempfile::tempdir().unwrap();
    for (name, format) in [("t.zip", Format::Zip), ("t.tar", tar())] {
        let archive = packed_tree(tmp.path(), name, format);
        let access = (archive.clone(), format);
        let before = names(&ArchiveFileSource::open(&archive).unwrap(), "dir");
        let make = |path: &str| MakeArchiveDirOperation::new(access.clone(), "dir", path.into());
        assert!(ok(&mut make("new/deep")).complete);
        // Existing ones are left alone.
        assert!(ok(&mut make("sub")).complete);
        let source = ArchiveFileSource::open(&archive).unwrap();
        assert_eq!(names(&source, "dir/new"), ["deep"]);
        assert_eq!(names(&source, "dir/sub"), ["b.bin"]);
        assert_eq!(names(&source, "dir").len(), before.len() + 1);
        // A file is in the way.
        assert!(run(&mut make("a.txt"), vec![]).0.is_err());
        for bad in ["../x", "", "/x"] {
            assert!(run(&mut make(bad), vec![]).0.is_err(), "{bad}");
        }
    }
}

#[test]
fn new_names_into_out_of_and_within_archives() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = source_tree(tmp.path());
    let archive = tmp.path().join("t.zip");
    let access = (archive.clone(), Format::Zip);
    let list = |dir: &str| names(&ArchiveFileSource::open(&archive).unwrap(), dir);
    let into = |source: PathBuf, to: &str| {
        MoveInOperation::with_access(access.clone(), "in", vec![source], renamed(to))
    };
    assert!(ok(&mut into(dir.join("sub"), "folder")).complete);
    assert!(ok(&mut into(dir.join("a.txt"), "b.txt")).complete);
    assert_eq!(list("in"), ["b.txt", "folder"]);
    assert_eq!(list("in/folder"), ["b.bin"]);
    assert!(!dir.join("sub").exists() && !dir.join("a.txt").exists());
    // One name for two.
    let both = vec![dir.join("empty"), dir.join("link")];
    let mut two = PackOperation::new(archive.clone(), Format::Zip, "", both, renamed("x"));
    assert!(run(&mut two, vec![]).0.is_err());

    // Renamed where they are; the own name is refused.
    let within = |item: &str, dest: &str, to: &str, move_: bool| {
        let items = vec![item.to_owned()];
        let (from, into) = (access.clone(), access.clone());
        ArchiveToArchiveOperation::new(from, "in", items, into, dest, renamed(to), move_)
    };
    assert!(ok(&mut within("in/folder", "in", "other", true)).complete);
    assert!(ok(&mut within("in/b.txt", "in", "c.txt", false)).complete);
    assert_eq!(list("in"), ["b.txt", "c.txt", "other"]);
    assert_eq!(list("in/other"), ["b.bin"]);
    for (dest, to) in [("in", "other"), ("in/other", "deeper")] {
        let mut op = within("in/other", dest, to, true);
        assert!(run(&mut op, vec![]).0.is_err(), "{dest} {to}");
    }

    let out = tmp.path().join("out");
    let get = |item: &str, from: &str, to: &str| {
        let options = ExtractOptions {
            rename: Some(Rename {
                from: from.into(),
                to: to.into(),
            }),
            ..ExtractOptions::default()
        };
        let items = vec![item.to_owned()];
        MoveOutOperation::new(
            archive.clone(),
            Format::Zip,
            "in",
            items,
            out.clone(),
            options,
        )
    };
    assert!(ok(&mut get("in/other", "other", "mine")).complete);
    assert!(ok(&mut get("in/c.txt", "c.txt", "d.txt")).complete);
    assert!(out.join("mine/b.bin").is_file() && out.join("d.txt").is_file());
    assert!(!out.join("other").exists());
    assert_eq!(list("in"), ["b.txt"]);
    // From a flat view: without the folder.
    assert!(ok(&mut into(out.join("mine"), "deep")).complete);
    assert!(ok(&mut get("in/deep/b.bin", "deep/b.bin", "flat")).complete);
    assert!(out.join("flat").is_file() && !out.join("deep").exists());
}
