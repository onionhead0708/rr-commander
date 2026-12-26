// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The shipped 7-Zip addon end to end with the real program. Skipped (with a
//! message) where no 7-Zip is installed.

use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use dc_core::{
    ask::{Answer, Choice, Question, QuestionKind},
    control::Control,
    entry::EntryKind,
    operation::{OpContext, OpError, OpOutcome, Operation},
    options::FileExists,
    source::{Capabilities, FileSource},
};

use super::{
    MultiArcAddon, MultiArcBackend, MultiArcExtractOperation, MultiArcFileSource, MultiArcList,
    MultiArcTestOperation, extract_entry,
};
use crate::{
    DeleteInArchiveOperation, ExtractOptions, PackOperation, PackOptions, backend::ArchiveBackend,
};

/// The shipped 7Z addon, if a 7-Zip is installed.
fn seven() -> Option<MultiArcAddon> {
    let mut addon = MultiArcList::defaults().addons.remove(0);
    addon.enabled = true;
    match addon.resolve_archiver() {
        Ok(_) => Some(addon),
        Err(err) => {
            eprintln!("skipped: {err}");
            None
        }
    }
}

type Log = Arc<Mutex<Vec<QuestionKind>>>;

fn run_with(
    op: &mut dyn Operation,
    control: Control,
    answers: Vec<Choice>,
) -> (Result<OpOutcome, OpError>, Vec<QuestionKind>) {
    let log = Log::default();
    let seen = log.clone();
    let answers = Mutex::new(answers.into_iter());
    let asker = Box::new(move |q: &Question| {
        seen.lock().unwrap().push(q.kind.clone());
        Answer::from(answers.lock().unwrap().next().expect("unexpected question"))
    });
    let mut ctx = OpContext::new(control, asker, None);
    let result = op.run(&mut ctx);
    let asked = log.lock().unwrap().clone();
    (result, asked)
}

fn run(
    op: &mut dyn Operation,
    answers: Vec<Choice>,
) -> (Result<OpOutcome, OpError>, Vec<QuestionKind>) {
    run_with(op, Control::new(), answers)
}

fn ok(op: &mut dyn Operation) -> OpOutcome {
    let (result, asked) = run(op, vec![]);
    assert!(asked.is_empty(), "{asked:?}");
    result.unwrap()
}

fn time() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
}

/// Not every Windows can make links: there it is a copy, which archives have
/// anyway.
#[cfg(windows)]
fn link(target: &str, link: &Path) {
    let _ = std::os::windows::fs::symlink_file(target, link);
    if !link.exists() {
        fs::copy(link.with_file_name(target), link).unwrap();
    }
}

#[cfg(unix)]
fn link(target: &str, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

/// `dir/a.txt`, `dir/sub/b bin`, `dir/empty/`, `dir/link -> a.txt`.
fn tree(root: &Path) -> PathBuf {
    let dir = root.join("dir");
    fs::create_dir_all(dir.join("sub")).unwrap();
    fs::create_dir_all(dir.join("empty")).unwrap();
    fs::write(dir.join("a.txt"), b"alpha").unwrap();
    let big: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
    fs::write(dir.join("sub/b bin"), &big).unwrap();
    dc_vfs_local::set_modified(&dir.join("a.txt"), time()).unwrap();
    link("a.txt", &dir.join("link"));
    dir
}

/// Packs `names` (relative to `cwd`) with the program itself.
fn seven_zip(addon: &MultiArcAddon, archive: &Path, cwd: &Path, names: &[&OsStr]) {
    let status = Command::new(addon.resolve_archiver().unwrap())
        .args(["a", "-y", "-bd"])
        .arg(archive)
        .args(names)
        .current_dir(cwd)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
}

fn sample(addon: &MultiArcAddon, root: &Path) -> PathBuf {
    tree(root);
    let archive = root.join("my arc.7z");
    seven_zip(addon, &archive, root, &[OsStr::new("dir")]);
    archive
}

fn names(source: &MultiArcFileSource, dir: &str) -> Vec<String> {
    let mut names: Vec<String> = source
        .list(Path::new(dir), 100)
        .unwrap()
        .flat_map(|batch| batch.unwrap())
        .map(|e| e.name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn listing() {
    let Some(addon) = seven() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let archive = sample(&addon, tmp.path());
    let source = MultiArcFileSource::open(addon.clone(), &archive).unwrap();
    assert!(source.capabilities().contains(
        Capabilities::LIST | Capabilities::COPY_OUT | Capabilities::COPY_IN | Capabilities::DELETE
    ));
    assert_eq!(names(&source, "/"), ["dir"]);
    assert_eq!(names(&source, "/dir"), ["a.txt", "empty", "link", "sub"]);
    assert_eq!(names(&source, "dir/sub"), ["b bin"]);
    let index = source.index().unwrap();
    let a = index.get("dir/a.txt").unwrap();
    assert_eq!(a.entry.size, 5);
    assert_eq!(a.entry.kind, EntryKind::File);
    assert_eq!(a.entry.modified, Some(time()));
    assert!(index.is_dir("dir/empty"));
    assert_eq!(index.get("dir/sub/b bin").unwrap().entry.size, 300_000);
    assert!(source.list(Path::new("/nope"), 10).is_err());
    // Found by its signature, also under another name.
    let list = MultiArcList {
        addons: vec![addon.clone()],
        first_time: false,
    };
    let renamed = tmp.path().join("renamed.bin");
    fs::copy(&archive, &renamed).unwrap();
    assert!(list.find_by_signature(&renamed).unwrap().is_some());
    assert!(
        list.find_by_name(renamed.file_name().unwrap(), false)
            .is_none()
    );
    // Not an archive: the program fails and says so.
    let junk = tmp.path().join("junk.7z");
    fs::write(&junk, b"no archive").unwrap();
    let source = MultiArcFileSource::open(addon, &junk).unwrap();
    let err = source.index().unwrap_err().to_string();
    assert!(err.contains("7Z"), "{err}");
}

#[test]
fn extracting() {
    let Some(addon) = seven() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let archive = sample(&addon, tmp.path());
    let out = tmp.path().join("out");
    // Selected entries, relative to the directory they were selected in.
    let mut op = MultiArcExtractOperation::new(
        addon.clone(),
        archive.clone(),
        "dir",
        vec!["dir/a.txt".into(), "dir/sub".into()],
        out.clone(),
        ExtractOptions::default(),
    );
    assert!(ok(&mut op).complete);
    assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"alpha");
    assert_eq!(
        fs::metadata(out.join("a.txt")).unwrap().modified().unwrap(),
        time()
    );
    assert_eq!(fs::metadata(out.join("sub/b bin")).unwrap().len(), 300_000);
    assert!(!out.join("link").exists());
    assert_eq!(op.selected_files().len(), 2);
    assert_eq!(op.extracted()["dir/a.txt"], out.join("a.txt"));
    // Nothing of ours is left behind.
    let mut left: Vec<_> = fs::read_dir(&out)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    left.sort();
    assert_eq!(left, ["a.txt", "sub"]);

    // Everything, with questions: skip a.txt, overwrite b bin.
    fs::write(out.join("a.txt"), b"mine").unwrap();
    fs::write(out.join("sub/b bin"), b"mine too").unwrap();
    let mut op = MultiArcExtractOperation::new(
        addon.clone(),
        archive.clone(),
        "dir",
        vec![],
        out.clone(),
        ExtractOptions::default(),
    );
    let (result, asked) = run(&mut op, vec![Choice::Skip, Choice::Overwrite]);
    assert!(!result.unwrap().complete);
    assert_eq!(asked.len(), 2);
    assert!(
        asked
            .iter()
            .all(|q| matches!(q, QuestionKind::FileExists { .. }))
    );
    assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"mine");
    assert_eq!(fs::metadata(out.join("sub/b bin")).unwrap().len(), 300_000);
    assert!(out.join("empty").is_dir());
    // 7-Zip follows links when packing: the link is a file here.
    assert_eq!(fs::read(out.join("link")).unwrap(), b"alpha");

    // Overwrite all, from the root.
    let mut op = MultiArcExtractOperation::new(
        addon.clone(),
        archive.clone(),
        "",
        vec![],
        out.clone(),
        ExtractOptions {
            file_exists: FileExists::Overwrite,
            ..ExtractOptions::default()
        },
    );
    assert!(ok(&mut op).complete);
    assert_eq!(fs::read(out.join("dir/a.txt")).unwrap(), b"alpha");

    // Through the backend.
    let backend = MultiArcBackend::new(addon);
    let mut ctx = OpContext::new(
        Control::new(),
        Box::new(|_: &Question| Answer::from(Choice::Skip)),
        None,
    );
    let extracted = backend
        .extract(
            &mut ctx,
            crate::backend::Extraction {
                archive: &archive,
                base: "dir/sub",
                items: &["dir/sub/b bin".into()],
                dest: &tmp.path().join("via"),
                options: ExtractOptions::default(),
            },
        )
        .unwrap();
    assert!(extracted.complete);
    assert!(tmp.path().join("via/b bin").is_file());
}

#[test]
fn single_entries_for_promises() {
    let Some(addon) = seven() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let archive = sample(&addon, tmp.path());
    let file = tmp.path().join("promised.txt");
    extract_entry(&addon, &archive, "dir/a.txt", &file, None, &|| false).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"alpha");
    let dir = tmp.path().join("promised dir");
    extract_entry(&addon, &archive, "dir", &dir, None, &|| false).unwrap();
    assert_eq!(fs::read(dir.join("sub/b bin")).unwrap().len(), 300_000);
    assert!(dir.join("empty").is_dir());
    let err = extract_entry(&addon, &archive, "dir/a.txt", &file, None, &|| false).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    let err = extract_entry(
        &addon,
        &archive,
        "nope",
        &tmp.path().join("x"),
        None,
        &|| false,
    )
    .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    let err = extract_entry(
        &addon,
        &archive,
        "dir/a.txt",
        &tmp.path().join("y"),
        None,
        &|| true,
    )
    .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
    // Only our own files are next to them.
    let mut left: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["dir", "my arc.7z", "promised dir", "promised.txt"]);
}

fn listing_of(addon: &MultiArcAddon, archive: &Path) -> BTreeMap<String, (bool, u64)> {
    let source = MultiArcFileSource::open(addon.clone(), archive).unwrap();
    source
        .index()
        .unwrap()
        .items()
        .iter()
        .map(|i| {
            (
                i.path.clone(),
                (i.entry.kind == EntryKind::Dir, i.entry.size),
            )
        })
        .collect()
}

#[test]
fn packing_and_deleting() {
    let Some(addon) = seven() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tree(tmp.path());
    let archive = tmp.path().join("new.7z");
    let backend: Arc<dyn ArchiveBackend> = Arc::new(MultiArcBackend::new(addon.clone()));
    // A new archive.
    let mut op = PackOperation::with_backend(
        archive.clone(),
        backend.clone(),
        "",
        vec![dir.clone()],
        PackOptions::default(),
    );
    assert!(ok(&mut op).complete);
    let packed: HashSet<_> = op.packed().iter().cloned().collect();
    assert!(packed.contains(&dir.join("a.txt")));
    assert!(packed.contains(&dir.join("sub/b bin")));
    assert!(packed.contains(&dir.join("link")));
    assert_eq!(op.dirs()[0], dir);
    let listed = listing_of(&addon, &archive);
    assert_eq!(listed["dir/a.txt"], (false, 5));
    assert_eq!(listed["dir/sub/b bin"], (false, 300_000));
    assert_eq!(listed["dir/link"], (false, 5));
    assert!(listed["dir/empty"].0);

    // Into a directory of the existing archive, with a file from elsewhere
    // whose name is taken there: skip it the first time.
    let other = tmp.path().join("other");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("a.txt"), b"replacement").unwrap();
    fs::write(other.join("new file"), b"new").unwrap();
    let before = fs::read(&archive).unwrap();
    let mut op = PackOperation::with_backend(
        archive.clone(),
        backend.clone(),
        "dir",
        vec![other.join("a.txt")],
        PackOptions::default(),
    );
    let (result, asked) = run(&mut op, vec![Choice::Skip]);
    assert!(!result.unwrap().complete);
    assert_eq!(asked.len(), 1);
    assert_eq!(
        fs::read(&archive).unwrap(),
        before,
        "nothing to do: untouched"
    );
    let mut op = PackOperation::with_backend(
        archive.clone(),
        backend.clone(),
        "dir/sub",
        vec![other.join("a.txt"), other.join("new file")],
        PackOptions {
            file_exists: FileExists::Overwrite,
            rename: None,
        },
    );
    assert!(ok(&mut op).complete);
    let mut op = PackOperation::with_backend(
        archive.clone(),
        backend.clone(),
        "dir",
        vec![other.join("a.txt")],
        PackOptions::default(),
    );
    let (result, _) = run(&mut op, vec![Choice::Overwrite]);
    assert!(result.unwrap().complete);
    let listed = listing_of(&addon, &archive);
    assert_eq!(listed["dir/a.txt"], (false, 11));
    assert_eq!(listed["dir/sub/a.txt"], (false, 11));
    assert_eq!(listed["dir/sub/new file"], (false, 3));
    assert_eq!(listed["dir/sub/b bin"], (false, 300_000));

    // Delete a file and a directory.
    let mut op = DeleteInArchiveOperation::with_backend(
        archive.clone(),
        backend.clone(),
        vec!["dir/sub".into(), "dir/a.txt".into()],
    );
    assert!(ok(&mut op).complete);
    let listed = listing_of(&addon, &archive);
    let paths: Vec<&str> = listed.keys().map(String::as_str).collect();
    assert_eq!(paths, ["dir", "dir/empty", "dir/link"]);
    // Nothing left next to the archive or the sources.
    let mut left: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["dir", "new.7z", "other"]);
    assert_eq!(fs::read_dir(&other).unwrap().count(), 2);

    // Not there: an error, the archive as it was.
    let before = fs::read(&archive).unwrap();
    let mut op = DeleteInArchiveOperation::with_backend(
        archive.clone(),
        backend.clone(),
        vec!["nope".into()],
    );
    assert!(!ok(&mut op).complete);
    assert_eq!(fs::read(&archive).unwrap(), before);
}

#[cfg(unix)]
#[test]
fn names_with_quotes_and_bytes_that_are_not_utf8() {
    use std::os::unix::ffi::OsStrExt as _;
    let Some(addon) = seven() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();
    let odd = OsStr::new("café \"q\" 'x'  @y.txt");
    fs::write(src.join(odd), b"odd").unwrap();
    let archive = tmp.path().join("odd.7z");
    let backend: Arc<dyn ArchiveBackend> = Arc::new(MultiArcBackend::new(addon.clone()));
    let mut op = PackOperation::with_backend(
        archive.clone(),
        backend.clone(),
        "",
        vec![src.join(odd)],
        PackOptions::default(),
    );
    assert!(ok(&mut op).complete);
    let source = MultiArcFileSource::open(addon.clone(), &archive).unwrap();
    let index = source.index().unwrap();
    let item = &index.items()[0];
    assert_eq!(item.entry.name, odd);
    let out = tmp.path().join("out");
    let mut op = MultiArcExtractOperation::new(
        addon.clone(),
        archive.clone(),
        "",
        vec![item.path.clone()],
        out.clone(),
        ExtractOptions::default(),
    );
    assert!(ok(&mut op).complete);
    assert_eq!(fs::read(out.join(odd)).unwrap(), b"odd");
    let mut op = DeleteInArchiveOperation::with_backend(
        archive.clone(),
        backend.clone(),
        vec![item.path.clone()],
    );
    assert!(ok(&mut op).complete);
    assert!(listing_of(&addon, &archive).is_empty());

    // A name that is not UTF-8 is listed as it is; 7-Zip takes only UTF-8
    // in list files, so it cannot be named to it.
    let raw = OsStr::from_bytes(b"caf\xe9.txt");
    let bytes = tmp.path().join("bytes");
    fs::create_dir_all(&bytes).unwrap();
    fs::write(bytes.join(raw), b"raw").unwrap();
    let archive = tmp.path().join("raw.7z");
    seven_zip(&addon, &archive, &bytes, &[OsStr::new(".")]);
    let source = MultiArcFileSource::open(addon.clone(), &archive).unwrap();
    let index = source.index().unwrap();
    assert_eq!(index.items()[0].entry.name.as_bytes(), raw.as_bytes());
    let mut op = PackOperation::with_backend(
        tmp.path().join("raw2.7z"),
        backend,
        "",
        vec![bytes.join(raw)],
        PackOptions::default(),
    );
    let err = run(&mut op, vec![]).0.unwrap_err().to_string();
    assert!(err.contains("listfile"), "{err}");
    assert!(!tmp.path().join("raw2.7z").exists());
}

#[test]
fn testing_archives() {
    let Some(addon) = seven() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let archive = sample(&addon, tmp.path());
    let mut op = MultiArcTestOperation::new(addon.clone(), vec![archive.clone()]);
    assert!(ok(&mut op).complete);
    // Damaged in the middle of the packed data.
    let mut bytes = fs::read(&archive).unwrap();
    let middle = bytes.len() / 2;
    for b in &mut bytes[middle - 50..middle + 50] {
        *b ^= 0x5a;
    }
    let bad = tmp.path().join("bad.7z");
    fs::write(&bad, bytes).unwrap();
    let mut op = MultiArcTestOperation::new(addon, vec![archive, bad.clone()]);
    let err = run(&mut op, vec![]).0.unwrap_err();
    assert!(
        matches!(&err, OpError::Io { path, .. } if *path == bad),
        "{err}"
    );
}

/// Bytes that do not compress, quickly.
fn noise(len: usize, mut seed: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        out.extend_from_slice(&seed.to_le_bytes());
    }
    out.truncate(len);
    out
}

#[test]
fn cancelling_kills_the_archiver() {
    let Some(addon) = seven() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("big");
    fs::create_dir_all(&src).unwrap();
    for i in 0..4 {
        fs::write(src.join(format!("part{i}")), noise(24 << 20, i + 1)).unwrap();
    }
    let archive = tmp.path().join("big.7z");
    let backend: Arc<dyn ArchiveBackend> = Arc::new(MultiArcBackend::new(addon.clone()));
    // Into an existing archive, which must stay as it was.
    fs::create_dir_all(tmp.path().join("small")).unwrap();
    fs::write(tmp.path().join("small/x"), b"x").unwrap();
    let mut op = PackOperation::with_backend(
        archive.clone(),
        backend.clone(),
        "",
        vec![tmp.path().join("small")],
        PackOptions::default(),
    );
    assert!(ok(&mut op).complete);
    let before = fs::read(&archive).unwrap();
    let control = Control::new();
    let stopper = {
        let control = control.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            control.cancel();
        })
    };
    let started = Instant::now();
    let mut op = PackOperation::with_backend(
        archive.clone(),
        backend,
        "",
        vec![src.clone()],
        PackOptions::default(),
    );
    let (result, _) = run_with(&mut op, control, vec![]);
    stopper.join().unwrap();
    let took = started.elapsed();
    assert!(
        matches!(result, Err(OpError::Aborted)),
        "{result:?} after {took:?}"
    );
    assert!(took < Duration::from_secs(10), "{took:?}");
    assert_eq!(fs::read(&archive).unwrap(), before);
    let mut left: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["big", "big.7z", "small"]);
    assert_eq!(fs::read_dir(&src).unwrap().count(), 4);
}

/// The parser on a listing of a few thousand real files, against what was
/// packed.
#[test]
fn thousands_of_files() {
    let Some(addon) = seven() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let mut expected = BTreeMap::new();
    let words = [
        "alpha", "b c", "dé", "日本", "x-y_z", "  lead", "trail  ", "a.b.c",
    ];
    for i in 0..3000usize {
        let dir = format!("d{}/{} {}", i % 7, words[i % words.len()], i % 13);
        let name = format!(
            "{} {i}{}",
            words[(i / 3) % words.len()],
            // Windows drops a dot at the end.
            [".txt", ".bin", if cfg!(windows) { "" } else { "." }][i % 3]
        );
        let rel = format!("{dir}/{name}");
        let path = root.join(&rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let len = (i * 37) % 5000;
        fs::write(&path, vec![b'z'; len]).unwrap();
        expected.insert(crate::index::normalize(&rel).unwrap(), len as u64);
    }
    let archive = tmp.path().join("many.7z");
    seven_zip(&addon, &archive, &root, &[OsStr::new(".")]);
    let listed = listing_of(&addon, &archive);
    let files: BTreeMap<String, u64> = listed
        .iter()
        .filter(|(_, (dir, _))| !dir)
        .map(|(p, (_, size))| (p.clone(), *size))
        .collect();
    assert_eq!(files.len(), 3000);
    assert_eq!(files, expected);
    // Every directory, also those 7-Zip lists itself.
    let dirs = listed.values().filter(|(dir, _)| *dir).count();
    let expected_dirs: HashSet<String> = expected
        .keys()
        .flat_map(|p| {
            let parts: Vec<&str> = p.split('/').collect();
            (1..parts.len()).map(move |n| parts[..n].join("/"))
        })
        .collect();
    assert_eq!(dirs, expected_dirs.len());
}

/// Answers with `answers` in turn and keeps what worked, like the UI.
#[derive(Debug, Default)]
struct Passwords {
    answers: Mutex<Vec<&'static str>>,
    asked: Mutex<usize>,
    known: Mutex<Option<String>>,
}

impl super::PasswordPrompt for Passwords {
    fn known(&self, _: &Path) -> Option<String> {
        self.known.lock().unwrap().clone()
    }

    fn ask(&self, _: &MultiArcAddon, _: &Path, _: &Control) -> Option<String> {
        *self.asked.lock().unwrap() += 1;
        let mut answers = self.answers.lock().unwrap();
        (!answers.is_empty()).then(|| answers.remove(0).to_owned())
    }

    fn remember(&self, _: &Path, password: Option<&str>) {
        *self.known.lock().unwrap() = password.map(str::to_owned);
    }
}

#[test]
fn encrypted_archives() {
    let Some(addon) = seven() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("s.txt"), b"secret data").unwrap();
    // Names encrypted too (-mhe): even listing asks.
    let archive = root.join("enc.7z");
    let status = Command::new(addon.resolve_archiver().unwrap())
        .args(["a", "-bd", "-y", "-psecret", "-mhe=on"])
        .arg(&archive)
        .arg("s.txt")
        .current_dir(root)
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
    // Our own reader leaves encrypted 7z archives to others, names or data.
    assert!(crate::Format::SevenZ.is_encrypted(&archive));
    let data_only = root.join("data.7z");
    let plain = root.join("plain.7z");
    for (path, password) in [(&data_only, Some("-psecret")), (&plain, None)] {
        let mut command = Command::new(addon.resolve_archiver().unwrap());
        command.args(["a", "-bd", "-y"]);
        command.args(password);
        let status = command.arg(path).arg("s.txt").current_dir(root).status();
        assert!(status.unwrap().success());
    }
    assert!(crate::Format::SevenZ.is_encrypted(&data_only));
    assert!(!crate::Format::SevenZ.is_encrypted(&plain));

    // Without a prompt: a clear error.
    let source = MultiArcFileSource::open(addon.clone(), &archive).unwrap();
    let err = source.index().unwrap_err().to_string();
    assert!(err.contains("password"), "{err}");

    // A wrong answer first: an error, and nothing is kept.
    let prompt = Arc::new(Passwords {
        answers: Mutex::new(vec!["wrong"]),
        ..Passwords::default()
    });
    let source = MultiArcFileSource::open(addon.clone(), &archive)
        .unwrap()
        .with_password_prompt(prompt.clone());
    assert!(source.index().is_err());
    assert_eq!(super::PasswordPrompt::known(&*prompt, &archive), None);

    // The right one: listed, and kept.
    *prompt.answers.lock().unwrap() = vec!["secret"];
    let index = source.index().unwrap();
    assert!(index.get("s.txt").is_some());
    assert_eq!(
        super::PasswordPrompt::known(&*prompt, &archive).as_deref(),
        Some("secret")
    );
    let asked = *prompt.asked.lock().unwrap();

    // Extracting goes with the known one, without asking.
    let dest = root.join("out");
    fs::create_dir(&dest).unwrap();
    let mut op = MultiArcExtractOperation::new(
        addon.clone(),
        archive.clone(),
        "",
        vec!["s.txt".into()],
        dest.clone(),
        ExtractOptions::default(),
    )
    .with_password_prompt(Some(prompt.clone()));
    assert!(ok(&mut op).complete);
    assert_eq!(fs::read(dest.join("s.txt")).unwrap(), b"secret data");
    assert_eq!(*prompt.asked.lock().unwrap(), asked);

    // Cancelling the question cancels the operation.
    let fresh = Arc::new(Passwords::default());
    let mut op = MultiArcTestOperation::new(addon.clone(), vec![archive.clone()])
        .with_password_prompt(Some(fresh.clone()));
    let (result, _) = run(&mut op, vec![]);
    assert!(result.is_err());
    assert_eq!(*fresh.asked.lock().unwrap(), 1);
}

#[cfg(unix)]
#[test]
fn packing_with_a_password() {
    let Some(addon) = seven() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("p.txt"), b"plain").unwrap();
    let archive = root.join("new.7z");
    let backend: Arc<dyn ArchiveBackend> =
        Arc::new(MultiArcBackend::new(addon.clone()).with_password(Some("pw 1".into())));
    let mut op = PackOperation::with_backend(
        archive.clone(),
        backend,
        "",
        vec![root.join("p.txt")],
        PackOptions::default(),
    );
    assert!(ok(&mut op).complete);
    // 7-Zip itself wants the password to extract it.
    let program = addon.resolve_archiver().unwrap();
    let test = |password: &str| {
        Command::new(&program)
            .args(["t", "-bd"])
            .arg(format!("-p{password}"))
            .arg(&archive)
            .output()
            .unwrap()
            .status
            .success()
    };
    assert!(test("pw 1"));
    assert!(!test("other"));
}

/// The shipped addon with a program that extracts and then says that it
/// failed, as 7-Zip does for a damaged file (which it leaves there).
fn failing_seven(dir: &Path) -> Option<MultiArcAddon> {
    let mut addon = seven()?;
    let real = addon.resolve_archiver().unwrap();
    #[cfg(windows)]
    let program = {
        let program = dir.join("fails.cmd");
        let text =
            format!("@{real:?} %*\r\n@if \"%~1\"==\"x\" exit 2\r\n@if \"%~1\"==\"e\" exit 2\r\n",)
                .replace("\\\\", "\\");
        fs::write(&program, text).unwrap();
        program
    };
    #[cfg(unix)]
    let program = {
        let program = dir.join("fails");
        let text = format!("#!/bin/sh\n{real:?} \"$@\"\ncase \"$1\" in x|e) exit 2;; esac\n",);
        // Written by another process: a file this one has just written cannot
        // always be started ("text file busy").
        let status = Command::new("/bin/sh")
            .args(["-c", "printf %s \"$1\" > \"$2\" && chmod +x \"$2\"", "sh"])
            .arg(text)
            .arg(&program)
            .status()
            .unwrap();
        assert!(status.success());
        program
    };
    addon.archiver = program.to_string_lossy().into_owned();
    Some(addon)
}

/// A failed run gives nothing up: files there stay as they are, and moving
/// out deletes nothing from the archive.
#[test]
fn a_failed_extraction_loses_nothing() {
    let Some(good) = seven() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let archive = sample(&good, tmp.path());
    let bad = failing_seven(tmp.path()).unwrap();
    let out = tmp.path().join("out");
    fs::create_dir_all(&out).unwrap();
    fs::write(out.join("a.txt"), "mine").unwrap();
    let items = vec!["dir/a.txt".to_owned(), "dir/sub".to_owned()];

    let mut op = MultiArcExtractOperation::new(
        bad,
        archive.clone(),
        "dir",
        items,
        out.clone(),
        ExtractOptions::default(),
    );
    let (result, asked) = run(&mut op, vec![Choice::Overwrite, Choice::Skip]);
    assert!(!result.unwrap().complete);
    assert_eq!(asked.len(), 2, "{asked:?}");
    // What a move would delete from the archive.
    assert!(op.extracted().is_empty(), "{:?}", op.extracted());
    assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"mine");
    // Where nothing was, what there is.
    assert_eq!(fs::metadata(out.join("sub/b bin")).unwrap().len(), 300_000);
}

/// 7-Zip would follow a link to a folder, round and round if it leads up.
#[cfg(unix)]
#[test]
fn links_to_folders_are_not_packed() {
    let Some(addon) = seven() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tree(tmp.path());
    std::os::unix::fs::symlink("..", dir.join("up")).unwrap();
    let archive = tmp.path().join("new.7z");
    let backend: Arc<dyn ArchiveBackend> = Arc::new(MultiArcBackend::new(addon.clone()));
    let pack = |archive: &Path, what: PathBuf| {
        let mut op = PackOperation::with_backend(
            archive.to_owned(),
            backend.clone(),
            "",
            vec![what],
            PackOptions::default(),
        );
        ok(&mut op).complete
    };
    assert!(!pack(&archive, dir.clone()));
    let listed = listing_of(&addon, &archive);
    assert!(listed.contains_key("dir/a.txt") && listed.contains_key("dir/link"));
    assert!(!listed.keys().any(|path| path.starts_with("dir/up")));
    // Nothing else to pack: no archive.
    let only = tmp.path().join("only.7z");
    assert!(!pack(&only, dir.join("up")));
    assert!(!only.exists());
}

#[test]
fn new_folders_and_names() {
    let Some(addon) = seven() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let archive = sample(&addon, tmp.path());
    let backend: Arc<dyn ArchiveBackend> = Arc::new(MultiArcBackend::new(addon.clone()));
    let access = crate::ArchiveAccess::new(archive.clone(), backend.clone(), backend);
    let mut make = crate::MakeArchiveDirOperation::new(access.clone(), "dir", "new/deep".into());
    assert!(ok(&mut make).complete);
    let file = tmp.path().join("local");
    fs::write(&file, "local").unwrap();
    let options = PackOptions {
        rename: Some("stored".into()),
        ..PackOptions::default()
    };
    let mut op = crate::MoveInOperation::with_access(access, "dir", vec![file.clone()], options);
    assert!(ok(&mut op).complete);
    assert!(!file.exists());
    let listed = listing_of(&addon, &archive);
    assert_eq!(listed["dir/new/deep"], (true, 0));
    assert_eq!(listed["dir/stored"], (false, 5));
    assert!(!listed.contains_key("dir/local"));
}
