// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Checksum files against temp dirs, after the rules in
//! `ufilesystemcalcchecksumoperation.pas`.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use dc_core::{
    ask::{Answer, Choice, Question, QuestionKind},
    control::Control,
    operation::OperationEvent,
};

use super::*;

/// Answers questions from a script and records them.
#[derive(Clone, Default)]
pub(crate) struct Script {
    answers: Arc<Mutex<VecDeque<Answer>>>,
    pub(crate) asked: Arc<Mutex<Vec<Question>>>,
}

impl Script {
    pub(crate) fn new<A: Into<Answer>>(answers: impl IntoIterator<Item = A>) -> Self {
        Self {
            answers: Arc::new(Mutex::new(answers.into_iter().map(Into::into).collect())),
            ..Self::default()
        }
    }

    /// The questions; panics if answers were left over.
    pub(crate) fn asked(&self) -> Vec<Question> {
        assert!(self.answers.lock().unwrap().is_empty(), "answers left over");
        self.asked.lock().unwrap().clone()
    }

    pub(crate) fn run(&self, operation: &mut dyn Operation) -> Result<OpOutcome, OpError> {
        let script = self.clone();
        let asker = move |q: &Question| {
            script.asked.lock().unwrap().push(q.clone());
            let answer = script.answers.lock().unwrap().pop_front();
            answer.unwrap_or_else(|| panic!("unexpected question: {q:?}"))
        };
        operation.run(&mut OpContext::new(Control::new(), Box::new(asker), None))
    }
}

pub(crate) fn none() -> Script {
    Script::default()
}

/// Runs the operation and cancels it once it has begun to read: the first
/// progress is always sent, and comes before the check for cancel.
pub(crate) fn run_and_cancel(operation: &mut dyn Operation) -> Result<OpOutcome, OpError> {
    let control = Control::new();
    let cancel = control.clone();
    operation.run(&mut OpContext::new(
        control,
        Box::new(|q: &Question| -> Answer { panic!("unexpected question: {q:?}") }),
        Some(Box::new(move |event| {
            if let OperationEvent::Progress(_) = event {
                cancel.cancel();
            }
        })),
    ))
}

pub(crate) fn write(path: &Path, text: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

pub(crate) fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).unwrap()
}

/// The names in a directory, sorted.
pub(crate) fn listing(dir: &Path) -> Vec<String> {
    let names = names(dir).unwrap();
    names
        .iter()
        .map(|n| n.to_string_lossy().into_owned())
        .collect()
}

fn collector<E: Send + 'static>() -> (Arc<Mutex<Vec<E>>>, Sink<E>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    (
        events,
        Box::new(move |event| sink.lock().unwrap().push(event)),
    )
}

fn create(
    base: &Path,
    names: &[&str],
    algorithm: Algorithm,
    layout: Layout,
    line_style: LineStyle,
    script: &Script,
) -> (Result<OpOutcome, OpError>, Vec<ChecksumEvent>) {
    let (events, sink) = collector();
    let options = CreateOptions {
        algorithm,
        layout,
        line_style,
    };
    let sources = names.iter().map(|name| base.join(name)).collect();
    let mut operation = CreateChecksumsOperation::new(base.into(), sources, options, sink);
    let result = script.run(&mut operation);
    let events = events.lock().unwrap().clone();
    (result, events)
}

fn create_ok(base: &Path, names: &[&str], algorithm: Algorithm, layout: Layout) -> bool {
    let (result, _) = create(base, names, algorithm, layout, LineStyle::Unix, &none());
    result.unwrap().complete
}

fn verify(lists: &[PathBuf], script: &Script) -> (Vec<(String, FileStatus)>, VerifySummary) {
    let (events, sink) = collector();
    let mut operation = VerifyChecksumsOperation::new(lists.to_vec(), sink);
    script.run(&mut operation).unwrap();
    let mut files = Vec::new();
    let mut summary = None;
    for event in events.lock().unwrap().iter() {
        match event {
            VerifyEvent::File(file) => files.push((file.name.clone(), file.status.clone())),
            VerifyEvent::Done(done) => summary = Some(*done),
            _ => {}
        }
    }
    (files, summary.unwrap())
}

/// With the separators of the system, as names from Windows lists get.
fn native(path: &str) -> String {
    path.replace('/', std::path::MAIN_SEPARATOR_STR)
}

fn statuses(list: &Path) -> Vec<(String, FileStatus)> {
    verify(&[list.to_owned()], &none()).0
}

fn sha256(text: &str) -> String {
    Algorithm::Sha256.hash(text.as_bytes())
}

// --- algorithms ----------------------------------------------------------------

#[test]
fn known_hashes() {
    for (algorithm, expected) in [
        (Algorithm::Sfv, "352441c2"),
        (Algorithm::Crc32, "352441c2"),
        (Algorithm::Md5, "900150983cd24fb0d6963f7d28e17f72"),
        (Algorithm::Sha1, "a9993e364706816aba3e25717850c26c9cd0d89d"),
        (
            Algorithm::Sha224,
            "23097d223405d8228642a477bda255b32aadbce4bda0b3f7e36c9da7",
        ),
        (
            Algorithm::Sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ),
        (
            Algorithm::Sha384,
            "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7",
        ),
        (
            Algorithm::Sha512,
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
        ),
        (
            Algorithm::Sha3_224,
            "e642824c3f8cf24ad09234ee7d3c766fc9a3a5168d0c94ad73b46fdf",
        ),
        (
            Algorithm::Sha3_256,
            "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532",
        ),
        (
            Algorithm::Sha3_384,
            "ec01498288516fc926459f58e2c6ad8df9b473cb0fc08c2596da7cf0e49be4b298d88cea927ac7f539f1edf228376d25",
        ),
        (
            Algorithm::Sha3_512,
            "b751850b1a57168a5693cd924b6b096e08f621827444f70d884f5d0240d2712e10e116e9192af3c91a7ec57647e3934057340b4cf408d5a56592f8274eec53f0",
        ),
        (
            Algorithm::Blake2s,
            "508c5e8c327c14e2e1a72ba34eeb452f37458b209ed63a294d999b4c86675982",
        ),
        (
            Algorithm::Blake2b,
            "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d17d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923",
        ),
        (
            Algorithm::Blake3,
            "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85",
        ),
    ] {
        assert_eq!(algorithm.hash(b"abc"), expected, "{algorithm:?}");
    }
    assert_eq!(
        Algorithm::Xxh3_128.hash(b""),
        "99aa06d3014798d86001c324468d497f"
    );
    for algorithm in Algorithm::ALL {
        assert_eq!(algorithm.hash(b"").len(), algorithm.digest_len() * 2);
        assert_eq!(Algorithm::from_name(algorithm.name()), Some(algorithm));
    }
}

#[test]
fn checksum_files_by_name() {
    let of = |name: &str| Algorithm::of_checksum_file(Path::new(name));
    assert_eq!(of("a.SFV"), Some(Algorithm::Sfv));
    assert_eq!(of("a.sha"), Some(Algorithm::Sha1));
    assert_eq!(of("a.sha3"), Some(Algorithm::Sha3_224));
    assert_eq!(of("a.xxh128"), Some(Algorithm::Xxh3_128));
    assert_eq!(of("SHA256SUMS"), Some(Algorithm::Sha256));
    assert_eq!(of("md5sum.txt"), Some(Algorithm::Md5));
    assert_eq!(of("a.sha512sum"), Some(Algorithm::Sha512));
    assert_eq!(of("a.txt"), None);
    assert_eq!(of("checksum"), None);
    assert_eq!(of("sha256"), None);
}

#[test]
fn pasted_hashes() {
    let md5 = "900150983cd24fb0d6963f7d28e17f72";
    assert_eq!(trim_hash(&format!("  {md5}\n")), md5);
    assert_eq!(trim_hash(&format!("{md5}  decade.bin")), md5);
    assert_eq!(trim_hash("35:24:41:C2"), "352441C2");
    assert_eq!(trim_hash("352441c2"), "352441c2");
    // Groups of eight digits.
    assert_eq!(trim_hash("90015098 3cd24fb0 d6963f7d 28e17f72"), md5);
    assert_eq!(Algorithm::guess_from_hash(md5), Some(Algorithm::Md5));
    assert_eq!(Algorithm::guess_from_hash("12"), None);
}

// --- create -----------------------------------------------------------------------

#[test]
fn one_file_with_relative_names_and_subfolders() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write(&dir.join("a file.txt"), "a");
    write(&dir.join("sub/deep/b.txt"), "b");
    write(&dir.join("sub/c.txt"), "c");
    write(&dir.join("other.txt"), "x");
    let target = dir.join("all.sha256");
    let (result, events) = create(
        dir,
        &["a file.txt", "sub"],
        Algorithm::Sha256,
        Layout::OneFile(target.clone()),
        LineStyle::Unix,
        &none(),
    );
    assert!(result.unwrap().complete);
    assert_eq!(events.last(), Some(&ChecksumEvent::Written(target.clone())));
    assert_eq!(events.len(), 4);
    assert_eq!(
        read(&target),
        format!(
            "{} *a file.txt\n{} *sub/c.txt\n{} *sub/deep/b.txt\n",
            sha256("a"),
            sha256("c"),
            sha256("b")
        )
    );
    let (_, summary) = verify(&[target], &none());
    assert!(summary.all_ok());
    assert_eq!(summary.ok, 3);
}

#[test]
fn sfv_has_a_header_and_the_name_first() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write(&dir.join("sub/a b.txt"), "abc");
    write(&dir.join("sub/;c.txt"), "abc");
    let target = dir.join("sub/x.sfv");
    let (result, _) = create(
        &dir.join("sub"),
        &["a b.txt", ";c.txt"],
        Algorithm::Sfv,
        Layout::OneFile(target.clone()),
        LineStyle::Windows,
        &none(),
    );
    assert!(result.unwrap().complete);
    assert_eq!(
        read(&target),
        "; Generated by WIN-SFV32 v1.0\r\n; (Compatible: Double Commander)\r\n\
         a b.txt 352441c2\r\n.\\;c.txt 352441c2\r\n"
    );
    assert_eq!(verify(&[target], &none()).1.ok, 2);
}

#[test]
fn windows_style_writes_backslashes_and_reads_them_back() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write(&dir.join("sub/a"), "abc");
    let target = dir.join("x.md5");
    let (result, _) = create(
        dir,
        &["sub"],
        Algorithm::Md5,
        Layout::OneFile(target.clone()),
        LineStyle::Windows,
        &none(),
    );
    result.unwrap();
    assert_eq!(
        read(&target),
        "900150983cd24fb0d6963f7d28e17f72 *sub\\a\r\n"
    );
    assert_eq!(statuses(&target), [(native("sub/a"), FileStatus::Ok)]);
}

#[test]
fn a_file_each_verifies_where_it_lies() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write(&dir.join("a"), "a");
    write(&dir.join("sub/b"), "b");
    assert!(create_ok(
        dir,
        &["a", "sub"],
        Algorithm::Sha256,
        Layout::PerFile
    ));
    assert_eq!(
        read(dir.join("sub/b.sha256")),
        format!("{} *b\n", sha256("b"))
    );
    let lists = [dir.join("a.sha256"), dir.join("sub/b.sha256")];
    assert_eq!(verify(&lists, &none()).1.ok, 2);
    // Again: the checksum files get none of their own.
    let script = Script::new([Choice::OverwriteAll]);
    let (result, _) = create(
        dir,
        &["a", "a.sha256", "sub"],
        Algorithm::Sha256,
        Layout::PerFile,
        LineStyle::Unix,
        &script,
    );
    assert!(result.unwrap().complete);
    assert_eq!(script.asked().len(), 1);
    assert_eq!(listing(dir), ["a", "a.sha256", "sub"]);
    assert_eq!(listing(&dir.join("sub")), ["b", "b.sha256"]);
}

#[test]
fn a_file_per_folder_lists_only_that_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("base");
    write(&dir.join("a"), "a");
    write(&dir.join("sub/b"), "b");
    write(&dir.join("sub/deep/c"), "c");
    fs::create_dir(dir.join("empty")).unwrap();
    let names = ["a", "sub", "empty"];
    for script in [none(), Script::new([Choice::OverwriteAll])] {
        let (result, _) = create(
            &dir,
            &names,
            Algorithm::Sha256,
            Layout::PerFolder,
            LineStyle::Unix,
            &script,
        );
        assert!(result.unwrap().complete);
        script.asked();
        assert_eq!(
            read(dir.join("base.sha256")),
            format!("{} *a\n", sha256("a"))
        );
        assert_eq!(
            read(dir.join("sub/sub.sha256")),
            format!("{} *b\n", sha256("b"))
        );
        assert_eq!(listing(&dir.join("sub/deep")), ["c", "deep.sha256"]);
        // Nothing to list, no file.
        assert!(listing(&dir.join("empty")).is_empty());
    }
}

#[test]
fn an_existing_checksum_file_is_asked_about() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write(&dir.join("a"), "a");
    let target = dir.join("a.sha256");
    write(&target, "old");
    let run = |script: &Script| {
        create(
            dir,
            &["a"],
            Algorithm::Sha256,
            Layout::OneFile(target.clone()),
            LineStyle::Unix,
            script,
        )
        .0
    };
    let script = Script::new([Choice::Skip]);
    assert!(!run(&script).unwrap().complete);
    let asked = script.asked();
    assert!(matches!(
        &asked[0].kind,
        QuestionKind::FileExists { target: t, .. } if t.path == target && t.size == 3
    ));
    assert_eq!(asked[0].on_close, Choice::Skip);
    assert!(matches!(
        run(&Script::new([Choice::Cancel])),
        Err(OpError::Aborted)
    ));
    assert_eq!(read(&target), "old");

    // Another name; a path or the same name asks again.
    let rename = |name: &str| Answer {
        choice: Choice::RenameSource,
        new_name: Some(name.into()),
    };
    let script = Script::new([rename("../x"), rename("a.sha256"), rename("new.sha256")]);
    assert!(run(&script).unwrap().complete);
    assert_eq!(script.asked().len(), 3);
    assert_eq!(read(&target), "old");
    assert!(read(dir.join("new.sha256")).ends_with(" *a\n"));

    assert!(run(&Script::new([Choice::Overwrite])).unwrap().complete);
    assert!(read(&target).ends_with(" *a\n"));
}

#[test]
fn a_new_run_does_not_list_the_checksum_file_itself() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write(&dir.join("d/a"), "a");
    write(&dir.join("d/x.sha256"), "old");
    let target = dir.join("d/x.sha256");
    let (result, _) = create(
        &dir.join("d"),
        &["a", "x.sha256"],
        Algorithm::Sha256,
        Layout::OneFile(target.clone()),
        LineStyle::Unix,
        &Script::new([Choice::Overwrite]),
    );
    result.unwrap();
    assert_eq!(verify(&[target], &none()).1.total(), 1);
}

#[test]
fn cancel_leaves_no_file() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write(&dir.join("a"), vec![7; 3 * BUFFER]);
    let options = CreateOptions {
        algorithm: Algorithm::Crc32,
        layout: Layout::OneFile("a.crc32".into()),
        line_style: LineStyle::Unix,
    };
    let (events, sink) = collector();
    let mut operation =
        CreateChecksumsOperation::new(dir.into(), vec![dir.join("a")], options, sink);
    assert!(matches!(
        run_and_cancel(&mut operation),
        Err(OpError::Aborted)
    ));
    assert_eq!(listing(dir), ["a"]);
    assert!(events.lock().unwrap().is_empty());
}

#[test]
fn a_missing_source_is_asked_about_and_left_out() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write(&dir.join("a"), "a");
    let script = Script::new([Choice::Skip]);
    let (result, events) = create(
        dir,
        &["gone", "a"],
        Algorithm::Sha256,
        Layout::OneFile("x.sha256".into()),
        LineStyle::Unix,
        &script,
    );
    assert!(!result.unwrap().complete);
    script.asked();
    assert!(matches!(&events[0], ChecksumEvent::Skipped { path, .. } if *path == dir.join("gone")));
    assert_eq!(read(dir.join("x.sha256")), format!("{} *a\n", sha256("a")));
}

#[cfg(unix)]
#[test]
fn links_and_special_files() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write(&dir.join("real/file"), "abc");
    fs::create_dir(dir.join("d")).unwrap();
    symlink("../real/file", dir.join("d/to-file")).unwrap();
    symlink("../real", dir.join("d/to-dir")).unwrap();
    symlink(".", dir.join("d/loop")).unwrap();
    let fifo = std::process::Command::new("mkfifo")
        .arg(dir.join("d/fifo"))
        .status()
        .unwrap();
    assert!(fifo.success());
    let target = dir.join("x.md5");
    let (result, events) = create(
        dir,
        &["d"],
        Algorithm::Md5,
        Layout::OneFile(target.clone()),
        LineStyle::Unix,
        &none(),
    );
    assert!(!result.unwrap().complete);
    assert!(
        matches!(&events[0], ChecksumEvent::Skipped { path, .. } if *path == dir.join("d/fifo"))
    );
    assert_eq!(
        read(&target),
        "900150983cd24fb0d6963f7d28e17f72 *d/to-file\n"
    );
    // Listed ones are not opened either, and nothing is asked.
    let hash = "900150983cd24fb0d6963f7d28e17f72";
    write(&target, format!("{hash}  d/fifo\n{hash}  d\n"));
    let files = statuses(&target);
    assert_eq!(files.len(), 2);
    assert!(
        files
            .iter()
            .all(|(_, status)| matches!(status, FileStatus::Unreadable(_)))
    );
}

#[cfg(unix)]
#[test]
fn odd_names_come_back() {
    use std::os::unix::ffi::OsStrExt as _;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let odd: [&[u8]; 7] = [
        b" lead",
        b"*star",
        b"back\\slash",
        b"cr\rx\\n",
        b"line\nend",
        b"latin\xe9",
        "né".as_bytes(),
    ];
    let paths: Vec<_> = odd
        .iter()
        .map(|name| dir.join(std::ffi::OsStr::from_bytes(name)))
        .collect();
    for path in &paths {
        // Not every file system takes them all.
        if fs::write(path, "x").is_err() {
            return;
        }
    }
    let run = |algorithm: Algorithm, style: LineStyle| {
        let (events, sink) = collector();
        let list = dir.join(format!("list.{}", algorithm.extension()));
        let options = CreateOptions {
            algorithm,
            layout: Layout::OneFile(list.clone()),
            line_style: style,
        };
        let mut operation = CreateChecksumsOperation::new(dir.into(), paths.clone(), options, sink);
        none().run(&mut operation).unwrap();
        let summary = verify(std::slice::from_ref(&list), &none()).1;
        fs::remove_file(list).unwrap();
        let skipped = events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, ChecksumEvent::Skipped { .. }))
            .count();
        (summary.ok, summary.total(), skipped)
    };
    assert_eq!(run(Algorithm::Md5, LineStyle::Unix), (7, 7, 0));
    assert_eq!(run(Algorithm::Md5, LineStyle::Windows), (7, 7, 0));
    assert_eq!(run(Algorithm::Sfv, LineStyle::Unix), (5, 5, 2));
}

#[test]
fn proposed_names() {
    let dir = Path::new("/x/photos");
    let name = |dir: &Path, sources: &[&str]| {
        let sources: Vec<_> = sources.iter().map(|s| dir.join(s)).collect();
        default_checksum_file(dir, &sources, Algorithm::Blake3)
    };
    assert_eq!(name(dir, &["a.jpg"]), dir.join("a.jpg.blake3"));
    assert_eq!(name(dir, &["a", "b"]), dir.join("photos.blake3"));
    let root = Path::new("/");
    assert_eq!(name(root, &["a", "b"]), root.join("checksum.blake3"));
}

// --- parse and verify -------------------------------------------------------------

/// (algorithm, hash, name) of each line, and the numbers of the bad ones.
fn parsed(file: &str, text: &[u8]) -> (Vec<(Algorithm, String, String)>, Vec<usize>) {
    let (entries, bad) = parse(Path::new(file), text);
    (
        entries
            .into_iter()
            .map(|e| (e.algorithm, e.hash, e.name))
            .collect(),
        bad.iter().map(|b| b.line).collect(),
    )
}

#[test]
fn parses_gnu_and_bsd_lines() {
    let md5 = "900150983cd24fb0d6963f7d28e17f72";
    let sha = sha256("abc");
    let text = format!(
        "# comment\n; comment\n\n{md5}  two spaces\n{md5} *star (1) = x\n{} one\n\
         \\{md5}  a\\nb\\\\c\nMD5 (in (brackets)) = {md5}\nSHA256 (s) = {sha}\n\
         SHA2-256(o)= {sha}\n{sha}  wrong length\nnonsense\n",
        md5.to_uppercase()
    );
    let (entries, bad) = parsed("x.md5", text.as_bytes());
    let names: Vec<_> = entries.iter().map(|(a, _, n)| (*a, n.as_str())).collect();
    use Algorithm::{Md5, Sha256};
    assert_eq!(
        names,
        [
            (Md5, "two spaces"),
            (Md5, "star (1) = x"),
            (Md5, "one"),
            (Md5, "a\nb\\c"),
            (Md5, "in (brackets)"),
            (Sha256, "s"),
            (Sha256, "o"),
        ]
    );
    assert_eq!(entries[2].1, md5);
    assert_eq!(bad, [11, 12]);
}

#[test]
fn parses_sfv_lines() {
    let text = b"\xef\xbb\xbf; Generated by WIN-SFV32\r\n#1 hit.mp3 0000ABCD\r\n\
        dir\\a b.txt   352441C2\r\ndeadbeef *old style\r\nno crc here\r\n";
    let (entries, bad) = parsed("x.sfv", text);
    let entry = |hash: &str, name: &str| (Algorithm::Sfv, hash.to_owned(), name.to_owned());
    assert_eq!(
        entries,
        [
            entry("0000abcd", "#1 hit.mp3"),
            entry("352441c2", &native("dir/a b.txt")),
            entry("deadbeef", "old style"),
        ]
    );
    assert_eq!(bad, [5]);
}

#[test]
fn the_length_picks_the_sha() {
    for (file, algorithm) in [
        ("x.sha3", Algorithm::Sha3_224),
        ("x.sha3", Algorithm::Sha3_256),
        ("x.sha3", Algorithm::Sha3_384),
        ("x.sha3", Algorithm::Sha3_512),
        ("x.sha", Algorithm::Sha1),
        ("x.sha", Algorithm::Sha256),
        ("SHA512SUMS", Algorithm::Sha512),
        ("sums.txt", Algorithm::Sha256),
    ] {
        let line = format!("{} *a", algorithm.hash(b"abc"));
        assert_eq!(parsed(file, line.as_bytes()).0[0].0, algorithm, "{file}");
    }
}

#[test]
fn a_lone_hash_is_of_the_file_with_that_name() {
    let tmp = tempfile::tempdir().unwrap();
    write(&tmp.path().join("a.iso"), "abc");
    let list = tmp.path().join("a.iso.md5");
    write(&list, "900150983cd24fb0d6963f7d28e17f72\n");
    assert_eq!(statuses(&list), [("a.iso".into(), FileStatus::Ok)]);
}

#[test]
fn old_code_pages_and_utf16() {
    let md5 = "900150983cd24fb0d6963f7d28e17f72";
    let mut text = md5.as_bytes().to_vec();
    text.extend(b" *caf\xe9\r\n");
    assert_eq!(parsed("x.md5", &text).0[0].2, "café");
    let mut text = vec![0xff, 0xfe];
    text.extend(
        format!("{md5} *café\r\n")
            .encode_utf16()
            .flat_map(u16::to_le_bytes),
    );
    assert_eq!(parsed("x.md5", &text).0[0].2, "café");
}

#[test]
fn verify_tells_ok_wrong_and_missing_apart() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write(&dir.join("good"), "abc");
    write(&dir.join("bad"), "abd");
    write(&dir.join("sub/other"), "abc");
    let md5 = "900150983CD24FB0D6963F7D28E17F72";
    let list = dir.join("x.md5");
    write(
        &list,
        format!("{md5}  bad\n{md5}  gone\n{md5}  good\n{md5}  sub\\other\n{md5}  good/x\n"),
    );
    let (files, summary) = verify(&[list], &none());
    use FileStatus::*;
    assert_eq!(
        files,
        [
            ("gone".into(), Missing),
            ("good/x".into(), Missing),
            ("bad".into(), Wrong),
            ("good".into(), Ok),
            ("sub\\other".into(), Ok),
        ]
    );
    assert_eq!(
        summary,
        VerifySummary {
            ok: 2,
            wrong: 1,
            missing: 2,
            ..VerifySummary::default()
        }
    );
    assert!(!summary.all_ok());
    assert!(!VerifySummary::default().all_ok());
}

#[test]
fn an_unreadable_checksum_file_is_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let script = Script::new([Choice::Retry, Choice::Skip]);
    let (files, summary) = verify(&[tmp.path().join("gone.md5")], &script);
    assert_eq!(script.asked().len(), 2);
    assert!(files.is_empty());
    assert_eq!(summary.unread_lists, 1);
}

#[test]
fn verify_against_a_pasted_hash() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a");
    write(&file, "abc");
    for (hash, expected) in [
        ("900150983CD24FB0D6963F7D28E17F72", FileStatus::Ok),
        ("12", FileStatus::Wrong),
    ] {
        let (events, sink) = collector();
        let mut operation =
            VerifyChecksumsOperation::against_hash(file.clone(), Algorithm::Md5, hash.into(), sink);
        none().run(&mut operation).unwrap();
        let events = events.lock().unwrap();
        let VerifyEvent::File(result) = &events[0] else {
            panic!("{events:?}");
        };
        assert_eq!(result.status, expected);
        assert_eq!(
            result.actual.as_deref(),
            Some("900150983cd24fb0d6963f7d28e17f72")
        );
    }
}

#[test]
fn calculates_several_at_once() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a");
    // More than one block.
    let data: Vec<u8> = (0..BUFFER + 77).map(|i| i as u8).collect();
    write(&file, &data);
    let (events, sink) = collector();
    let algorithms = Algorithm::ALL.to_vec();
    let mut operation =
        CalculateChecksumsOperation::new(vec![file.clone()], algorithms.clone(), sink);
    assert!(none().run(&mut operation).unwrap().complete);
    let hashes = algorithms.iter().map(|&a| (a, a.hash(&data))).collect();
    assert_eq!(
        *events.lock().unwrap(),
        [ChecksumEvent::Hashed { path: file, hashes }]
    );
}
