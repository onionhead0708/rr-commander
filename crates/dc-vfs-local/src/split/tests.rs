// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Split and combine against temp dirs, after the rules in
//! `ufilesystemsplitoperation.pas` and `ufilesystemcombineoperation.pas`.

use dc_core::ask::Answer;

use super::*;
use crate::checksum::tests::{Script, listing, none, read, run_and_cancel, write};

struct Fixture {
    _tmp: tempfile::TempDir,
    src: PathBuf,
    dst: PathBuf,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let (src, dst) = (tmp.path().join("src"), tmp.path().join("dst"));
    fs::create_dir(&src).unwrap();
    fs::create_dir(&dst).unwrap();
    Fixture {
        _tmp: tmp,
        src,
        dst,
    }
}

fn split(source: &Path, dir: &Path, size: PartSize, summary: bool) -> SplitOperation {
    let options = SplitOptions { size, summary };
    SplitOperation::new(source.into(), dir.into(), options)
}

/// Splits `text` as `name` into parts of 4 bytes with a summary in `dst`.
fn parts_of(f: &Fixture, name: &str, text: &str) {
    write(&f.src.join(name), text);
    let mut operation = split(&f.src.join(name), &f.dst, PartSize::Bytes(4), true);
    assert!(none().run(&mut operation).unwrap().complete);
}

fn invalid(result: Result<OpOutcome, OpError>, what: &str) {
    match result {
        Err(OpError::Invalid(message)) => assert!(message.contains(what), "{message}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn plans() {
    let plan = |len, size| split_plan(len, size).map(|p| (p.part_size, p.parts));
    assert_eq!(plan(10, PartSize::Bytes(4)), Some((4, 3)));
    assert_eq!(plan(8, PartSize::Bytes(4)), Some((4, 2)));
    assert_eq!(plan(3, PartSize::Bytes(4)), Some((4, 1)));
    assert_eq!(plan(10, PartSize::Parts(3)), Some((4, 3)));
    // Five bytes do not make four parts of the same size.
    assert_eq!(plan(5, PartSize::Parts(4)), Some((2, 3)));
    assert_eq!(plan(2, PartSize::Parts(9)), Some((1, 2)));
    assert_eq!(plan(0, PartSize::Parts(3)), None);
    assert_eq!(plan(5, PartSize::Parts(0)), None);
    assert_eq!(plan(5, PartSize::Bytes(0)), None);
}

#[test]
fn part_sizes_as_text() {
    let sizes: Vec<_> = PART_SIZE_PRESETS
        .iter()
        .map(|text| parse_part_size(text, 1).unwrap())
        .collect();
    assert_eq!(
        sizes,
        [
            1_457_664,
            1_213_952,
            730_112,
            362_496,
            98_078 << 10,
            650 << 20,
            700 << 20,
            4482 << 20
        ]
    );
    assert_eq!(parse_part_size("10 000", 1), Some(10_000));
    assert_eq!(parse_part_size("5", 1 << 10), Some(5 << 10));
    assert_eq!(parse_part_size("2 GB", 1), Some(2 << 30));
    for wrong in ["", "x", "0", "-5", "5 x", "1.5M", "99999999999T"] {
        assert_eq!(parse_part_size(wrong, 1), None, "{wrong}");
    }
}

#[test]
fn part_names() {
    let name = |source: &str, number, parts, summary| {
        part_path(Path::new(source), Path::new("/d"), number, parts, summary)
    };
    assert_eq!(
        name("/s/a.tar.gz", 1, 2, false),
        Path::new("/d/a.tar.gz.001")
    );
    assert_eq!(name("/s/a.tar.gz", 1, 2, true), Path::new("/d/a.tar.001"));
    assert_eq!(name("/s/a.b", 7, 999, true), Path::new("/d/a.007"));
    assert_eq!(name("/s/a.b", 7, 1000, true), Path::new("/d/a.0007"));
    assert_eq!(name("/s/.rc", 1, 1, true), Path::new("/d/.rc.001"));
    let summary = |source: &str| summary_path(Path::new(source), Path::new("/d"));
    assert_eq!(summary("/s/Setup.EXE"), Path::new("/d/Setup.crc"));
    assert_eq!(summary("/s/SETUP.exe"), Path::new("/d/SETUP.CRC"));
}

#[test]
fn split_and_combine_with_a_summary() {
    let f = fixture();
    parts_of(&f, "näme.txt", "0123456789");
    assert_eq!(
        listing(&f.dst),
        ["näme.001", "näme.002", "näme.003", "näme.crc"]
    );
    assert_eq!(read(f.dst.join("näme.003")), "89");
    let end = if cfg!(windows) { "\r\n" } else { "\n" };
    assert_eq!(
        read(f.dst.join("näme.crc")),
        [
            "filename=n_me.txt",
            "filenameutf8=näme.txt",
            "size=10",
            "crc32=A684C7C6",
            ""
        ]
        .join(end)
    );
    // Any part, or the summary.
    let back = f.src.join("back/deep");
    for (i, start) in ["näme.002", "näme.crc"].iter().enumerate() {
        let dir = back.join(i.to_string());
        let mut operation = CombineOperation::series(f.dst.join(start), dir.clone());
        assert!(none().run(&mut operation).unwrap().complete);
        assert_eq!(listing(&dir), ["näme.txt"]);
        assert_eq!(read(dir.join("näme.txt")), "0123456789");
    }
    // The parts stay.
    assert_eq!(listing(&f.dst).len(), 4);
}

#[test]
fn split_without_a_summary() {
    let f = fixture();
    let source = f.src.join("a.txt");
    write(&source, "0123456789");
    let mut operation = split(&source, &f.dst, PartSize::Parts(2), false);
    none().run(&mut operation).unwrap();
    assert_eq!(listing(&f.dst), ["a.txt.001", "a.txt.002"]);
    let mut operation = CombineOperation::series(f.dst.join("a.txt.001"), f.dst.clone());
    none().run(&mut operation).unwrap();
    assert_eq!(read(f.dst.join("a.txt")), "0123456789");
}

#[test]
fn larger_than_the_buffer() {
    let f = fixture();
    let source = f.src.join("big.bin");
    let data: Vec<u8> = (0..3 * BUFFER + 5).map(|i| (i % 251) as u8).collect();
    write(&source, &data);
    let size = PartSize::Bytes(BUFFER as u64 + 3);
    none().run(&mut split(&source, &f.dst, size, true)).unwrap();
    let mut operation = CombineOperation::series(f.dst.join("big.001"), f.dst.clone());
    none().run(&mut operation).unwrap();
    assert!(fs::read(f.dst.join("big.bin")).unwrap() == data);
}

#[test]
fn nothing_to_split() {
    let f = fixture();
    let source = f.src.join("a");
    write(&source, "");
    let run = |size| none().run(&mut split(&source, &f.dst, size, true));
    invalid(run(PartSize::Bytes(4)), "empty");
    write(&source, "x");
    invalid(run(PartSize::Bytes(0)), "size");
    write(&source, vec![0; 2_000_000]);
    invalid(run(PartSize::Bytes(1)), "too many");
    let result = none().run(&mut split(&f.src, &f.dst, PartSize::Bytes(1), true));
    assert!(matches!(result, Err(OpError::Io { .. })));
    assert!(listing(&f.dst).is_empty());
}

#[test]
fn a_part_never_replaces_the_source() {
    let f = fixture();
    let source = f.src.join("a.002");
    write(&source, "0123456789");
    let result = none().run(&mut split(&source, &f.src, PartSize::Bytes(4), true));
    invalid(result, "itself");
    let source = f.src.join("b.crc");
    write(&source, "0123456789");
    let result = none().run(&mut split(&source, &f.src, PartSize::Bytes(4), true));
    invalid(result, "itself");
    assert_eq!(read(source), "0123456789");
    assert_eq!(listing(&f.src), ["a.002", "b.crc"]);
}

#[test]
fn existing_parts_are_asked_about() {
    let f = fixture();
    let source = f.src.join("a.txt");
    write(&source, "0123456789");
    for name in ["a.001", "a.002", "a.crc"] {
        write(&f.dst.join(name), "old");
    }
    let run = |script: &Script| script.run(&mut split(&source, &f.dst, PartSize::Bytes(4), true));
    let script = Script::new([Choice::Overwrite, Choice::Abort]);
    assert!(matches!(run(&script), Err(OpError::Aborted)));
    assert_eq!(script.asked()[0].on_close, Choice::Abort);
    assert_eq!(listing(&f.dst), ["a.001", "a.002", "a.crc"]);
    assert_eq!(read(f.dst.join("a.001")), "old");
    let script = Script::new([Choice::OverwriteAll]);
    assert!(run(&script).unwrap().complete);
    assert_eq!(script.asked().len(), 1);
    assert_eq!(read(f.dst.join("a.001")), "0123");
}

#[test]
fn a_part_of_an_older_split_is_asked_about() {
    let f = fixture();
    let source = f.src.join("a");
    write(&source, "0123456789");
    write(&f.dst.join("a.004"), "old");
    let run = |script: &Script, summary| {
        script.run(&mut split(&source, &f.dst, PartSize::Bytes(4), summary))
    };
    let script = Script::new([Choice::Abort]);
    assert!(matches!(run(&script, false), Err(OpError::Aborted)));
    assert_eq!(script.asked().len(), 1);
    assert_eq!(listing(&f.dst), ["a.004"]);
    // With the size in the summary it does no harm.
    run(&none(), true).unwrap();
    let mut operation = CombineOperation::series(f.dst.join("a.001"), f.src.join("back"));
    none().run(&mut operation).unwrap();
    assert_eq!(read(f.src.join("back/a")), "0123456789");
}

#[test]
fn cancelling_a_split_leaves_nothing() {
    let f = fixture();
    let source = f.src.join("a.txt");
    write(&source, vec![7; 3 * BUFFER]);
    let mut operation = split(&source, &f.dst, PartSize::Bytes(BUFFER as u64), true);
    assert!(matches!(
        run_and_cancel(&mut operation),
        Err(OpError::Aborted)
    ));
    assert!(listing(&f.dst).is_empty());
}

#[test]
fn cancelling_a_combine_keeps_the_old_target() {
    let f = fixture();
    for name in ["a.001", "a.002"] {
        write(&f.src.join(name), vec![7; 2 * BUFFER]);
    }
    let mut operation = CombineOperation::series(f.src.join("a.001"), f.dst.clone());
    assert!(matches!(
        run_and_cancel(&mut operation),
        Err(OpError::Aborted)
    ));
    assert!(listing(&f.dst).is_empty());

    write(&f.dst.join("a"), "old");
    let script = Script::new([Choice::Abort]);
    assert!(matches!(script.run(&mut operation), Err(OpError::Aborted)));
    assert!(matches!(
        &script.asked()[0].kind,
        QuestionKind::FileExists { source, .. } if source.size == 4 * BUFFER as u64
    ));
    assert_eq!(read(f.dst.join("a")), "old");
    let script = Script::new([Choice::Overwrite]);
    assert!(script.run(&mut operation).unwrap().complete);
    assert_eq!(
        fs::metadata(f.dst.join("a")).unwrap().len(),
        4 * BUFFER as u64
    );
    assert_eq!(listing(&f.dst), ["a"]);
}

fn asks_for(question: &Question, missing: &Path) {
    assert!(matches!(
        &question.kind,
        QuestionKind::Error { path, action: "find", .. } if path == missing
    ));
    assert_eq!(question.choices, [Choice::Retry, Choice::Abort]);
}

#[test]
fn a_missing_part_is_asked_for() {
    let f = fixture();
    parts_of(&f, "a.txt", "0123456789");
    let run = |start: &str, script: &Script| {
        script.run(&mut CombineOperation::series(
            f.dst.join(start),
            f.src.join("back"),
        ))
    };
    for (missing, start) in [("a.001", "a.002"), ("a.002", "a.001"), ("a.003", "a.001")] {
        let path = f.dst.join(missing);
        let text = read(&path);
        fs::remove_file(&path).unwrap();
        let script = Script::new([Choice::Retry, Choice::Abort]);
        assert!(matches!(run(start, &script), Err(OpError::Aborted)));
        let asked = script.asked();
        assert_eq!(asked.len(), 2);
        asks_for(&asked[0], &path);
        write(&path, text);
    }
    assert!(!f.src.join("back").exists());

    // Without a summary a gap still shows.
    fs::remove_file(f.dst.join("a.crc")).unwrap();
    fs::remove_file(f.dst.join("a.002")).unwrap();
    let script = Script::new([Choice::Abort]);
    assert!(run("a.001", &script).is_err());
    asks_for(&script.asked()[0], &f.dst.join("a.002"));
}

#[test]
fn the_part_comes_after_the_question() {
    let f = fixture();
    write(&f.src.join("a.001"), "one");
    write(&f.src.join("a.003"), "three");
    let part = f.src.join("a.002");
    let asker = move |_: &Question| {
        write(&part, "two");
        Answer::from(Choice::Retry)
    };
    let mut ctx = OpContext::new(dc_core::Control::new(), Box::new(asker), None);
    CombineOperation::series(f.src.join("a.001"), f.dst.clone())
        .run(&mut ctx)
        .unwrap();
    assert_eq!(read(f.dst.join("a")), "onetwothree");
}

#[test]
fn a_bad_crc_asks_whether_to_keep_the_file() {
    let f = fixture();
    parts_of(&f, "a.txt", "0123456789");
    write(&f.dst.join("a.002"), "45x7");
    let back = f.src.join("back");
    let mut operation = CombineOperation::series(f.dst.join("a.001"), back.clone());
    let script = Script::new([Choice::No]);
    assert!(matches!(script.run(&mut operation), Err(OpError::Aborted)));
    let asked = script.asked();
    assert_eq!(
        (asked[0].default, asked[0].on_close),
        (Choice::No, Choice::No)
    );
    assert!(listing(&back).is_empty());
    let script = Script::new([Choice::Yes]);
    assert!(!script.run(&mut operation).unwrap().complete);
    assert_eq!(read(back.join("a.txt")), "012345x789");
}

#[test]
fn a_wrong_size_is_an_error() {
    let f = fixture();
    parts_of(&f, "a.txt", "0123456789");
    write(&f.dst.join("a.003"), "890");
    let back = f.src.join("back");
    let mut operation = CombineOperation::series(f.dst.join("a.001"), back.clone());
    invalid(none().run(&mut operation), "11 bytes");
    assert!(!back.exists());
}

#[test]
fn a_list_is_combined_in_its_order() {
    let f = fixture();
    write(&f.src.join("x"), "1");
    write(&f.src.join("a.txt"), "2");
    let paths = [f.src.join("x"), f.src.join("a.txt")];
    let proposal = propose_combine(&paths, &f.dst).unwrap();
    assert_eq!(proposal.parts, paths);
    assert_eq!(proposal.total, 2);
    assert_eq!(proposal.target, f.dst.join("x"));
    let mut operation = CombineOperation::files(proposal.parts, f.dst.join("y"), None);
    none().run(&mut operation).unwrap();
    assert_eq!(read(f.dst.join("y")), "12");
    // Onto one of its parts.
    let mut operation = CombineOperation::files(paths.to_vec(), f.src.join("a.txt"), None);
    invalid(none().run(&mut operation), "replace one of its parts");
    invalid(
        none().run(&mut CombineOperation::files(vec![], f.dst.join("z"), None)),
        "no parts",
    );
    // A part that is gone.
    let gone = vec![f.src.join("x"), f.src.join("gone")];
    let script = Script::new([Choice::Abort]);
    let mut operation = CombineOperation::files(gone, f.dst.join("z"), None);
    assert!(script.run(&mut operation).is_err());
    assert_eq!(script.asked().len(), 1);
    assert_eq!(listing(&f.dst), ["y"]);
}

#[test]
fn proposals() {
    let f = fixture();
    parts_of(&f, "a.txt", "0123456789");
    let at = |name: &str| f.dst.join(name);
    let proposal = propose_combine(&[at("a.003")], &f.src).unwrap();
    let parts = [at("a.001"), at("a.002"), at("a.003")];
    assert_eq!(proposal.parts, parts);
    assert_eq!(proposal.total, 10);
    assert_eq!(proposal.target, f.src.join("a.txt"));
    assert_eq!(proposal.missing, None);
    assert_eq!(proposal.summary.as_ref().unwrap().size, Some(10));
    // Selected together, in whatever order the panel has.
    let selected = [at("a.crc"), at("a.003"), at("a.001"), at("a.002")];
    assert_eq!(propose_combine(&selected, &f.src).unwrap(), proposal);

    write(&at("b.7"), "x");
    let proposal = propose_combine(&[at("b.7")], &f.src).unwrap();
    assert_eq!(proposal.missing, Some(at("b.1")));
    // A date is no reason to count up to it.
    write(&at("log.20261222"), "x");
    let proposal = propose_combine(&[at("log.20261222")], &f.src).unwrap();
    assert_eq!(proposal.missing, Some(at("log.00000001")));
    for other in ["a.txt", "a", "a.000", "a.+01"] {
        assert!(propose_combine(&[at(other)], &f.src).is_err(), "{other}");
    }
    assert!(propose_combine(&[], &f.src).is_err());
}

#[test]
fn summaries_of_others() {
    let summary = SplitSummary::parse(
        b"\xef\xbb\xbffilename=caf\xe9.txt\r\nSize=5\r\nfoo\r\ncrc32=0000abcd\r\n",
    );
    assert_eq!(summary.name.unwrap(), "caf\u{e9}.txt");
    assert_eq!((summary.size, summary.crc32), (Some(5), Some(0xabcd)));
    // The UTF-8 name counts, in either order.
    for text in [
        "filenameutf8=é\nfilename=_\n",
        "filename=_\nfilenameutf8=é\n",
    ] {
        assert_eq!(SplitSummary::parse(text.as_bytes()).name.unwrap(), "é");
    }
    // The name cannot lead out of the target directory.
    let name = |text: &str| SplitSummary::parse(text.as_bytes()).name;
    assert_eq!(name("filenameutf8=../../etc/x").unwrap(), "x");
    assert_eq!(name("filenameutf8=/etc/x").unwrap(), "x");
    assert_eq!(name("filenameutf8=.."), None);
    assert_eq!(name("filenameutf8="), None);
}

#[cfg(unix)]
#[test]
fn failing_to_write_names_the_file() {
    use std::os::unix::fs::PermissionsExt as _;
    let f = fixture();
    let source = f.src.join("a");
    write(&source, "0123456789");
    fs::set_permissions(&f.dst, fs::Permissions::from_mode(0o555)).unwrap();
    if fs::write(f.dst.join("probe"), "").is_ok() {
        return; // root writes anyway
    }
    let script = Script::new([Choice::Retry, Choice::Abort]);
    let result = script.run(&mut split(&source, &f.dst, PartSize::Bytes(4), true));
    fs::set_permissions(&f.dst, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(result, Err(OpError::Aborted)));
    assert!(matches!(
        &script.asked()[0].kind,
        QuestionKind::Error { path, action: "create", .. } if *path == f.dst.join("a.001")
    ));
    assert!(listing(&f.dst).is_empty());
}
