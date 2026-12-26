// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The plugin host against Double Commander's own plugins, where they are
//! installed. Archives are made here; what is missing on this system is
//! skipped with a message. They are only loaded in the helper process, with
//! a temporary directory for their settings.
#![cfg(target_os = "linux")]

mod common;

use std::{
    fs::{self, File},
    io::Write as _,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
};

use common::*;
use dc_core::{
    Control,
    ask::Choice,
    entry::EntryKind,
    operation::{OpError, Operation},
    options::FileExists,
};
use dc_plugins::{
    PackerCaps, PluginPrompts, WcxBackend, WcxExtractOperation, WcxFileSource, WcxPlugin,
    WcxTestOperation,
    prompts::{Button, InputPrompt, MessagePrompt, VolumePrompt},
    wdx::{DetectString, FieldKind, FileFacts, Value, WdxPlugin, WdxSession},
};
use dc_vfs_archive::{
    ArchiveAccess, ArchiveFileSource, DeleteInArchiveOperation, ExtractOperation, ExtractOptions,
    Format, MoveInOperation, MoveOutOperation, PackOperation, PackOptions,
};
use tempfile::TempDir;

const TIME: u64 = 1_700_000_000;

struct Real {
    dir: TempDir,
    plugin: WcxPlugin,
}

/// The installed plugin `name`, or `None` with a message.
fn real(name: &str) -> Option<Real> {
    let path = PathBuf::from(format!("/usr/lib/doublecmd/plugins/wcx/{name}/{name}.wcx"));
    if !path.exists() {
        eprintln!("skipped: {} is not installed", path.display());
        return None;
    }
    let dir = tempfile::tempdir().unwrap();
    for sub in ["config", "out", "files"] {
        fs::create_dir(dir.path().join(sub)).unwrap();
    }
    let plugin = plugin(path, &dir.path().join("config"));
    Some(Real { dir, plugin })
}

/// Runs a tool that makes an archive; `false` with a message if there is no
/// such tool.
fn tool(command: &mut Command, input: &[u8], output: Option<&Path>) -> bool {
    command.stdin(Stdio::piped()).stderr(Stdio::null());
    command.stdout(match output {
        Some(path) => File::create(path).unwrap().into(),
        None => Stdio::null(),
    });
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skipped: {:?} is not installed", command.get_program());
            return false;
        }
        Err(err) => panic!("{err}"),
    };
    child.stdin.take().unwrap().write_all(input).unwrap();
    assert!(child.wait().unwrap().success(), "{command:?}");
    true
}

/// More than one buffer of the plugins.
fn big() -> Vec<u8> {
    (0..300_000u32)
        .map(|i| (i.wrapping_mul(i) >> 7) as u8)
        .collect()
}

impl Real {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// `files/` with a tree to pack.
    fn tree(&self) -> PathBuf {
        let files = self.path("files");
        fs::create_dir_all(files.join("dir/empty")).unwrap();
        for (name, data, mode) in [
            ("dir/größe.bin", big(), 0o644),
            ("run.sh", b"#!/bin/sh\n".to_vec(), 0o755),
            ("none", Vec::new(), 0o600),
        ] {
            let path = files.join(name);
            fs::write(&path, data).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        }
        for name in ["dir/größe.bin", "run.sh", "none", "dir/empty", "dir"] {
            File::open(files.join(name))
                .unwrap()
                .set_modified(at(TIME))
                .unwrap();
        }
        files
    }

    /// Path, whether it is a directory, size and time of all entries.
    fn list(&self, archive: &Path) -> Vec<(String, bool, u64, Option<std::time::SystemTime>)> {
        let source = WcxFileSource::open(self.plugin.clone(), archive).unwrap();
        let index = source.index().unwrap();
        let mut entries: Vec<_> = index
            .items()
            .iter()
            .map(|i| {
                (
                    i.path.clone(),
                    i.entry.kind == EntryKind::Dir,
                    i.entry.size,
                    i.entry.modified,
                )
            })
            .collect();
        entries.sort();
        entries
    }

    fn extract(&self, archive: &Path) -> PathBuf {
        let out = self.path("out");
        let mut op = WcxExtractOperation::new(
            self.plugin.clone(),
            archive.to_owned(),
            "",
            vec![],
            out.clone(),
            ExtractOptions::default(),
        );
        assert!(run(&mut op).unwrap().complete);
        assert_eq!(op.extracted().len(), op.selected_files().len());
        out
    }

    fn test(&self, archive: &Path) {
        let mut op = WcxTestOperation::new(self.plugin.clone(), vec![archive.to_owned()]);
        assert!(run(&mut op).unwrap().complete);
    }

    /// Lists, tests and extracts an archive of [`Self::tree`]. Without
    /// `empty`, empty files and directories need not be there.
    fn check_tree(&self, archive: &Path, empty: bool) {
        let files = self.path("files");
        let is_empty = |name: &str| ["none", "dir/empty"].contains(&name);
        let mut entries = self.list(archive);
        entries.retain(|e| empty || !is_empty(&e.0));
        let names: Vec<_> = entries.iter().map(|e| (&*e.0, e.1, e.2)).collect();
        let mut expected = vec![
            ("dir", true, 0),
            ("dir/empty", true, 0),
            ("dir/größe.bin", false, 300_000),
            ("none", false, 0),
            ("run.sh", false, 10),
        ];
        expected.retain(|e| empty || !is_empty(e.0));
        assert_eq!(names, expected);
        for (name, is_dir, _, time) in &entries {
            if !is_dir || empty {
                assert_eq!(*time, Some(at(TIME)), "{name}");
            }
        }
        self.test(archive);
        let out = self.extract(archive);
        for name in ["dir/größe.bin", "none", "run.sh"] {
            if !empty && is_empty(name) {
                continue;
            }
            assert!(
                fs::read(files.join(name)).unwrap() == fs::read(out.join(name)).unwrap(),
                "{name}"
            );
            let (a, b) = (
                fs::metadata(files.join(name)).unwrap(),
                fs::metadata(out.join(name)).unwrap(),
            );
            assert_eq!(a.modified().unwrap(), b.modified().unwrap(), "{name}");
            assert_eq!(a.permissions(), b.permissions(), "{name}");
        }
        assert!(!empty || out.join("dir/empty").is_dir());
        // Cut off in the middle: no hang, no crash, and an error.
        let data = fs::read(archive).unwrap();
        let cut = self.path("cut");
        fs::write(&cut, &data[..data.len() / 2]).unwrap();
        let mut op = WcxTestOperation::new(self.plugin.clone(), vec![cut]);
        assert!(run(&mut op).is_err());
    }
}

#[test]
fn cpio() {
    let Some(real) = real("cpio") else { return };
    let archive = real.path("a.cpio");
    let names = "dir\ndir/empty\ndir/größe.bin\nnone\nrun.sh\n";
    let mut command = Command::new("cpio");
    command.args(["-o", "-H", "newc"]).current_dir(real.tree());
    if !tool(&mut command, names.as_bytes(), Some(&archive)) {
        return;
    }
    // Version 1.1.32 of the plugin leaves out entries without contents.
    real.check_tree(&archive, false);
    let control = Control::new();
    assert!(real.plugin.can_handle(&archive, &control).unwrap());
    let other = real.path("files/run.sh");
    assert!(!real.plugin.can_handle(&other, &control).unwrap());
    let info = real.plugin.info(&control).unwrap();
    assert!(info.caps.contains(PackerCaps::MULTIPLE));
    assert!(!info.can_pack);

    // A name that is not UTF-8, and links.
    use std::os::unix::ffi::OsStrExt as _;
    let files = real.path("files");
    fs::write(files.join(std::ffi::OsStr::from_bytes(b"\xe4")), "ae").unwrap();
    fs::hard_link(files.join("run.sh"), files.join("same.sh")).unwrap();
    let archive = real.path("b.cpio");
    let mut command = Command::new("cpio");
    command.args(["-o", "-H", "newc"]).current_dir(&files);
    assert!(tool(
        &mut command,
        b"\xe4\nrun.sh\nsame.sh\n",
        Some(&archive)
    ));
    fs::remove_dir_all(real.path("out")).unwrap();
    let out = real.extract(&archive);
    assert_eq!(fs::read_to_string(out.join("\u{fffd}")).unwrap(), "ae");
    // The first link has no contents in the archive, so see above.
    assert_eq!(
        fs::read_to_string(out.join("same.sh")).unwrap(),
        "#!/bin/sh\n"
    );
}

#[test]
fn zip() {
    let Some(real) = real("zip") else { return };
    let files = real.tree();
    let control = Control::new();
    let info = real.plugin.info(&control).unwrap();
    assert!(info.can_pack && info.can_delete && info.can_configure);
    assert!(info.caps.contains(PackerCaps::NEW | PackerCaps::BY_CONTENT));

    let archive = real.path("a.zip");
    let mut command = Command::new("zip");
    command
        .arg("-qr")
        .arg(&archive)
        .arg(".")
        .current_dir(&files);
    if tool(&mut command, b"", None) {
        assert!(real.plugin.can_handle(&archive, &control).unwrap());
        real.check_tree(&archive, true);
        fs::remove_dir_all(real.path("out")).unwrap();
    }
    let archive = real.path("a.tar.gz");
    let mut command = Command::new("tar");
    command
        .arg("czf")
        .arg(&archive)
        .args(["dir", "none", "run.sh"])
        .current_dir(&files);
    if tool(&mut command, b"", None) {
        real.check_tree(&archive, true);
    }
}

/// The members of an `ar` archive: name, time and contents.
fn members(deb: &[u8]) -> Vec<(String, u64, &[u8])> {
    let mut out = Vec::new();
    let mut at = 8;
    while at + 60 <= deb.len() {
        let field = |from: usize, to: usize| {
            std::str::from_utf8(&deb[at + from..at + to])
                .unwrap()
                .trim()
                .trim_end_matches('/')
                .to_owned()
        };
        let size: usize = field(48, 58).parse().unwrap();
        out.push((
            field(0, 16),
            field(16, 28).parse().unwrap(),
            &deb[at + 60..at + 60 + size],
        ));
        at += 60 + size + size % 2;
    }
    out
}

#[test]
fn deb() {
    let Some(real) = real("deb") else { return };
    let files = real.tree();
    fs::create_dir(files.join("DEBIAN")).unwrap();
    fs::write(
        files.join("DEBIAN/control"),
        "Package: x\nVersion: 1\nArchitecture: all\nMaintainer: x <x@example.org>\nDescription: x\n",
    )
    .unwrap();
    let archive = real.path("a.deb");
    let mut command = Command::new("dpkg-deb");
    command
        .args(["--root-owner-group", "-b"])
        .arg(&files)
        .arg(&archive);
    if !tool(&mut command, b"", None) {
        return;
    }
    let data = fs::read(&archive).unwrap();
    let mut members = members(&data);
    // The plugin takes it for part of the signature.
    members.retain(|(name, ..)| name != "debian-binary");
    members.sort();
    assert_eq!(members.len(), 2);
    let expected: Vec<_> = members
        .iter()
        .map(|(name, time, data)| (name.clone(), false, data.len() as u64, Some(at(*time))))
        .collect();
    assert_eq!(real.list(&archive), expected);
    real.test(&archive);
    let out = real.extract(&archive);
    for (name, time, data) in members {
        assert!(fs::read(out.join(&name)).unwrap() == data, "{name}");
        let metadata = fs::metadata(out.join(&name)).unwrap();
        assert_eq!(metadata.modified().unwrap(), at(time));
    }
    // No archive at all.
    let other = real.path("files/dir/größe.bin");
    let source = WcxFileSource::open(real.plugin.clone(), &other).unwrap();
    assert!(source.index().is_err());
}

/// An RPM header structure with string and number entries.
fn rpm_header(entries: &[(u32, Result<&str, u32>)]) -> Vec<u8> {
    let (mut index, mut store) = (Vec::new(), Vec::new());
    // Numbers first: they have to be aligned.
    for (tag, value) in entries {
        let offset = store.len() as u32;
        let kind = match value {
            Ok(text) => {
                store.extend_from_slice(text.as_bytes());
                store.push(0);
                6
            }
            Err(number) => {
                store.extend_from_slice(&number.to_be_bytes());
                4u32
            }
        };
        for word in [*tag, kind, offset, 1] {
            index.extend_from_slice(&word.to_be_bytes());
        }
    }
    let mut out = vec![0x8e, 0xad, 0xe8, 1, 0, 0, 0, 0];
    out.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    out.extend_from_slice(&(store.len() as u32).to_be_bytes());
    out.extend(index);
    out.extend(store);
    out
}

/// A package, written by hand: `rpmbuild` is rarely there.
fn rpm_file(payload: &[u8]) -> Vec<u8> {
    let mut data = vec![0xed, 0xab, 0xee, 0xdb, 3, 0, 0, 0, 0, 1];
    data.resize(76, 0);
    data.extend([0, 1, 0, 5]);
    data.resize(96, 0);
    data.extend(rpm_header(&[(1000, Err(0))]));
    data.resize(data.len().next_multiple_of(8), 0);
    data.extend(rpm_header(&[
        (1006, Err(TIME as u32)),
        (1000, Ok("sample")),
        (1001, Ok("1.0")),
    ]));
    data.extend(payload);
    data
}

#[test]
fn rpm() {
    let Some(real) = real("rpm") else { return };
    let payload: Vec<u8> = [0x1f, 0x8b].into_iter().chain(big()).collect();
    let data = rpm_file(&payload);
    let archive = real.path("sample.rpm");
    fs::write(&archive, data).unwrap();
    assert_eq!(
        real.list(&archive),
        [
            // Its size is unknown until it is written.
            ("INFO.TXT".into(), false, 0, Some(at(TIME))),
            (
                "sample.cpio.gz".into(),
                false,
                payload.len() as u64,
                Some(at(TIME))
            ),
        ]
    );
    real.test(&archive);
    let out = real.extract(&archive);
    assert!(fs::read(out.join("sample.cpio.gz")).unwrap() == payload);
    let info = fs::read_to_string(out.join("INFO.TXT")).unwrap();
    assert!(info.contains("sample") && info.contains("1.0"), "{info}");
}

#[test]
fn base64() {
    let Some(real) = real("base64") else { return };
    let archive = real.path("a.b64");
    let header = "MIME-Version: 1.0\n\
                  Content-Type: application/octet-stream; name=\"data.bin\"\n\
                  Content-Transfer-Encoding: base64\n\
                  Content-Disposition: attachment; filename=\"data.bin\"\n\n";
    let encoded = real.path("encoded");
    if !tool(&mut Command::new("base64"), &big(), Some(&encoded)) {
        return;
    }
    let mut data = header.as_bytes().to_vec();
    data.extend(fs::read(&encoded).unwrap());
    fs::write(&archive, data).unwrap();
    // It knows neither the size nor a time.
    assert_eq!(real.list(&archive), [("data.bin".into(), false, 0, None)]);
    let out = real.extract(&archive);
    assert!(fs::read(out.join("data.bin")).unwrap() == big());
    // Testing fails in version 1.1.32 of the plugin when the contents do not
    // fit its buffer of 32 KB, so something small.
    let archive = real.path("small.b64");
    fs::write(&archive, format!("{header}Zm9v\n")).unwrap();
    real.test(&archive);
}

/// Keeps what the plugin says and closes the message.
#[derive(Default)]
struct Messages(Mutex<Vec<String>>);

impl PluginPrompts for Messages {
    fn input(&self, _: InputPrompt, _: &Control) -> Option<String> {
        Some("secret".into())
    }

    fn message(&self, prompt: MessagePrompt, _: &Control) -> Button {
        self.0.lock().unwrap().push(prompt.text);
        prompt.on_close
    }

    fn next_volume(&self, _: VolumePrompt, _: &Control) -> Option<PathBuf> {
        None
    }
}

impl Real {
    fn pack(&self, archive: &Path, dest: &str, sources: &[PathBuf]) -> PackOperation {
        let backend = WcxBackend::new(self.plugin.clone());
        PackOperation::with_backend(
            archive.to_owned(),
            Arc::new(backend),
            dest,
            sources.to_vec(),
            PackOptions {
                file_exists: FileExists::Overwrite,
                rename: None,
            },
        )
    }

    fn access(&self, archive: &Path) -> ArchiveAccess {
        let backend = Arc::new(WcxBackend::new(self.plugin.clone()));
        ArchiveAccess::new(archive.to_owned(), backend.clone(), backend)
    }

    /// Nothing temporary is left next to the archives.
    fn assert_clean(&self) {
        for entry in fs::read_dir(self.dir.path()).unwrap() {
            let name = entry.unwrap().file_name();
            assert!(!name.to_string_lossy().starts_with(".dblcmdr"), "{name:?}");
        }
    }
}

fn finish(op: &mut dyn Operation) -> bool {
    let (asker, asked) = recorder(Choice::Abort);
    let (result, _) = run_phases(op, &Control::new(), asker);
    assert!(asked.lock().unwrap().is_empty());
    result.unwrap().complete
}

/// The files of a zip and their contents, by our own reader.
fn zip_files(archive: &Path) -> Vec<(String, Vec<u8>)> {
    let source = ArchiveFileSource::open(archive).unwrap();
    let out = tempfile::tempdir().unwrap();
    let mut op = ExtractOperation::new(
        archive.to_owned(),
        Format::Zip,
        "",
        vec![],
        out.path().to_owned(),
        ExtractOptions::default(),
    );
    assert!(finish(&mut op));
    let index = source.index().unwrap();
    let mut files: Vec<_> = index
        .items()
        .iter()
        .filter(|item| item.entry.kind != EntryKind::Dir)
        .map(|item| {
            let data = fs::read(out.path().join(&item.path)).unwrap();
            (item.path.clone(), data)
        })
        .collect();
    files.sort();
    files
}

fn names(files: &[(String, Vec<u8>)]) -> Vec<&str> {
    files.iter().map(|(name, _)| &**name).collect()
}

#[test]
fn zip_changes() {
    let Some(real) = real("zip") else { return };
    let files = real.tree();
    let archive = real.path("new.zip");
    let sources = [files.join("dir"), files.join("run.sh"), files.join("none")];
    assert!(finish(&mut real.pack(&archive, "", &sources)));
    assert_eq!(
        names(&zip_files(&archive)),
        ["dir/größe.bin", "none", "run.sh"]
    );
    assert!(zip_files(&archive)[0].1 == big());
    real.check_tree(&archive, true);

    // Into a directory, and over an entry.
    assert!(finish(&mut real.pack(&archive, "sub/dir", &sources[1..])));
    fs::write(files.join("run.sh"), "new contents").unwrap();
    assert!(finish(&mut real.pack(&archive, "", &sources[1..2])));
    let found = zip_files(&archive);
    assert_eq!(
        names(&found),
        [
            "dir/größe.bin",
            "none",
            "run.sh",
            "sub/dir/none",
            "sub/dir/run.sh"
        ]
    );
    assert_eq!(found[2].1, b"new contents");
    assert_eq!(found[4].1, b"#!/bin/sh\n");

    // Names that need care, from two directories.
    let more = real.path("more");
    fs::create_dir(&more).unwrap();
    let odd = more.join("a [b] c.txt");
    fs::write(&odd, "odd").unwrap();
    let both = [odd.clone(), files.join("run.sh")];
    assert!(finish(&mut real.pack(&archive, "x y", &both)));
    let delete = |paths: &[&str]| {
        let paths = paths.iter().map(|&p| p.to_owned()).collect();
        let backend = Arc::new(WcxBackend::new(real.plugin.clone()));
        finish(&mut DeleteInArchiveOperation::with_backend(
            archive.clone(),
            backend,
            paths,
        ))
    };
    assert!(delete(&["x y/a [b] c.txt", "none"]));
    assert!(delete(&["dir"]));
    let found = zip_files(&archive);
    assert_eq!(
        names(&found),
        ["run.sh", "sub/dir/none", "sub/dir/run.sh", "x y/run.sh"]
    );
    assert!(!real.list(&archive).iter().any(|entry| entry.0 == "dir"));

    // Moves.
    let access = real.access(&archive);
    let dir = files.join("dir");
    let mut op =
        MoveInOperation::with_access(access, "", vec![dir.clone()], PackOptions::default());
    assert!(finish(&mut op));
    assert!(!dir.exists());
    // Read by us, changed by the plugin.
    let mut access = real.access(&archive);
    access.reader = Arc::new(Format::Zip);
    let mut op = MoveOutOperation::with_access(
        access,
        "sub",
        vec!["sub/dir".into()],
        real.path("out"),
        ExtractOptions::default(),
    );
    assert!(finish(&mut op));
    assert_eq!(
        fs::read(real.path("out/dir/run.sh")).unwrap(),
        b"#!/bin/sh\n"
    );
    assert_eq!(
        names(&zip_files(&archive)),
        ["dir/größe.bin", "run.sh", "x y/run.sh"]
    );
    real.assert_clean();

    // Everything goes.
    assert!(delete(&["dir", "run.sh", "x y"]));
    assert!(real.list(&archive).is_empty());
    real.assert_clean();
}

#[test]
fn zip_made_by_another_program() {
    let Some(real) = real("zip") else { return };
    let files = real.tree();
    let archive = real.path("a.zip");
    let mut zip = Command::new("zip");
    zip.current_dir(&files).args(["-qr"]).arg(&archive).arg(".");
    if !tool(&mut zip, b"", None) {
        return;
    }
    let new = real.path("new");
    fs::write(&new, "new").unwrap();
    assert!(finish(&mut real.pack(&archive, "dir", &[new])));
    let found = zip_files(&archive);
    assert_eq!(
        names(&found),
        ["dir/größe.bin", "dir/new", "none", "run.sh"]
    );
    assert!(found[0].1 == big() && found[1].1 == b"new");

    // Another program's checks.
    let mut unzip = Command::new("unzip");
    unzip.arg("-tq").arg(&archive);
    tool(&mut unzip, b"", None);

    // Damaged: the plugin says so, or the result is seen to be wrong.
    let mut data = fs::read(&archive).unwrap();
    data.truncate(data.len() / 2);
    fs::write(&archive, &data).unwrap();
    let (asker, _) = recorder(Choice::Abort);
    let new = real.path("new");
    let mut op = real.pack(&archive, "", &[new]);
    let (result, _) = run_phases(&mut op, &Control::new(), asker);
    assert!(
        !matches!(&result, Ok(outcome) if outcome.complete),
        "{result:?}"
    );
    assert!(fs::read(&archive).unwrap() == data);
    real.assert_clean();
}

#[test]
fn zip_with_a_password() {
    let Some(real) = real("zip") else { return };
    let secret = real.path("secret.txt");
    fs::write(&secret, "for nobody else".repeat(50)).unwrap();
    let archive = real.path("a.zip");
    let backend = WcxBackend::new(real.plugin.clone())
        .with_prompts(Arc::new(Messages::default()))
        .with_encrypt(true);
    let mut op = PackOperation::with_backend(
        archive.clone(),
        Arc::new(backend),
        "",
        vec![secret.clone()],
        PackOptions::default(),
    );
    assert!(finish(&mut op));
    assert_eq!(real.list(&archive)[0].0, "secret.txt");
    // General purpose flag, bit 0: encrypted.
    let data = fs::read(&archive).unwrap();
    assert_eq!((&data[..4], data[6] & 1), (&b"PK\x03\x04"[..], 1));
}

#[test]
fn base64_changes() {
    let Some(real) = real("base64") else { return };
    let files = real.tree();
    let archive = real.path("new.b64");
    let big_file = files.join("dir/größe.bin");
    assert!(finish(&mut real.pack(
        &archive,
        "",
        std::slice::from_ref(&big_file)
    )));
    let out = real.extract(&archive);
    let found: Vec<_> = fs::read_dir(&out).unwrap().flatten().collect();
    assert_eq!(found.len(), 1);
    assert!(fs::read(found[0].path()).unwrap() == big());
    // It holds one file and is never changed.
    let before = fs::read(&archive).unwrap();
    let refused = |op: &mut dyn Operation| {
        let error = run(op).unwrap_err();
        assert!(matches!(error, OpError::Invalid(_)), "{error}");
    };
    refused(&mut real.pack(&archive, "", &[files.join("run.sh")]));
    let backend = Arc::new(WcxBackend::new(real.plugin.clone()));
    refused(&mut DeleteInArchiveOperation::with_backend(
        archive.clone(),
        backend,
        vec!["x".into()],
    ));
    refused(&mut real.pack(&real.path("b.b64"), "", &[files.join("dir")]));
    assert!(!real.path("b.b64").exists());
    assert!(fs::read(&archive).unwrap() == before);
    // It gives no size, so a move keeps the local file.
    let mut op = MoveInOperation::with_access(
        real.access(&real.path("c.b64")),
        "",
        vec![big_file.clone()],
        PackOptions::default(),
    );
    assert!(!finish(&mut op));
    assert!(big_file.exists() && real.path("c.b64").exists());
    real.assert_clean();
}

/// Packing needs the program `rar`.
#[test]
fn unrar_without_rar() {
    let Some(real) = real("unrar") else { return };
    let path = std::env::var_os("PATH").unwrap_or_default();
    if std::env::split_paths(&path).any(|dir| dir.join("rar").exists()) {
        eprintln!("skipped: rar is installed");
        return;
    }
    let files = real.tree();
    let archive = real.path("a.rar");
    let messages = Arc::new(Messages::default());
    let backend = WcxBackend::new(real.plugin.clone()).with_prompts(messages.clone());
    let run_sh = files.join("run.sh");
    let mut op = MoveInOperation::with_access(
        ArchiveAccess::new(
            archive.clone(),
            Arc::new(backend.clone()),
            Arc::new(backend),
        ),
        "",
        vec![run_sh.clone()],
        PackOptions::default(),
    );
    assert!(!finish(&mut op));
    let messages = messages.0.lock().unwrap();
    // Before that it may miss `libunrar.so`.
    let last = messages.last().unwrap();
    assert!(last.contains("RAR executable"), "{messages:?}");
    assert!(run_sh.exists() && !archive.exists());
    real.assert_clean();
}

/// The root of the FTP plugin: its entries to add and find connections. With
/// settings in a temporary directory there are no connections, so nothing
/// goes to a network.
#[test]
fn ftp_root() {
    use dc_core::FileSource as _;
    use dc_plugins::wfx::{WfxFileSource, WfxPlugin, WfxSession};

    let path = PathBuf::from("/usr/lib/doublecmd/plugins/wfx/ftp/ftp.wfx");
    if !path.exists() {
        eprintln!("skipped: {} is not installed", path.display());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let plugin = WfxPlugin::new(path, dir.path().to_owned(), "FTP").with_helper(helper());
    let info = plugin.info(&Control::new()).unwrap();
    eprintln!("{info:?}");
    assert!(info.get && info.put && info.rename_move && info.delete && info.disconnect);
    assert_eq!(info.root_name.as_deref(), Some("FTP"));
    let session = WfxSession::new(plugin);
    let source = WfxFileSource::new(session.clone());
    for _ in 0..2 {
        let listing = source.list(Path::new("/"), 100).unwrap();
        let entries: Vec<_> = listing.flat_map(|batch| batch.unwrap()).collect();
        eprintln!("{entries:?}");
        assert!(!entries.is_empty());
        assert!(
            entries
                .iter()
                .all(|e| e.name.to_str().is_some_and(|n| n.contains(' ')))
        );
    }
    session.shutdown();
    assert!(!session.is_running());
}

/// An installed content plugin and what it says about files made here.
struct Content {
    dir: TempDir,
    session: WdxSession,
}

impl Content {
    fn new(name: &str) -> Option<Self> {
        let path = PathBuf::from(format!("/usr/lib/doublecmd/plugins/wdx/{name}/{name}.wdx"));
        if !path.exists() {
            eprintln!("skipped: {} is not installed", path.display());
            return None;
        }
        let dir = tempfile::tempdir().unwrap();
        let plugin = WdxPlugin::new(path, dir.path().to_owned()).with_helper(helper());
        Some(Self {
            dir,
            session: WdxSession::new(plugin),
        })
    }

    /// The value as text, by names.
    fn get(&self, file: &Path, field: &str, unit: &str) -> String {
        self.value(file, field, unit).to_text()
    }

    fn value(&self, file: &Path, field: &str, unit: &str) -> Value {
        let control = Control::new();
        let info = self.session.info(&control).unwrap();
        let index = info.field_index(field).unwrap_or_else(|| {
            let names: Vec<_> = info.fields.iter().map(|f| &f.name).collect();
            panic!("{field}: {names:?}")
        });
        let unit = info.fields[index].unit_index(unit);
        self.session.value(file, index, unit, &control).unwrap()
    }

    /// Whether the plugin's own detect string fits a file of that name.
    fn fits(&self, name: &str) -> bool {
        let info = self.session.info(&Control::new()).unwrap();
        let detect = DetectString::parse(&info.detect).unwrap();
        detect.matches(&FileFacts::new(Path::new(name), 1, false))
    }

    /// Files that are not what they seem.
    fn check_bad_files(&self, name: &str, field: &str) {
        for (number, data) in [vec![], big(), vec![0xff; 5000]].into_iter().enumerate() {
            let path = self.dir.path().join(format!("{number}-{name}"));
            fs::write(&path, data).unwrap();
            self.get(&path, field, "");
        }
        let missing = self.value(&self.dir.path().join("missing"), field, "");
        assert_eq!(missing, Value::Empty);
        assert!(self.session.is_running());
    }
}

#[test]
fn wdx_deb() {
    let Some(content) = Content::new("deb_wdx") else {
        return;
    };
    let tree = content.dir.path().join("tree");
    fs::create_dir_all(tree.join("DEBIAN")).unwrap();
    fs::write(
        tree.join("DEBIAN/control"),
        "Package: sample\nVersion: 1.2-3\nArchitecture: all\nInstalled-Size: 2048\n\
         Maintainer: Jörg <j@example.org>\nDescription: short\n long text\n",
    )
    .unwrap();
    let deb = content.dir.path().join("größe.deb");
    let mut command = Command::new("dpkg-deb");
    command.args(["-Zgzip", "--root-owner-group", "-b"]);
    if !tool(command.arg(&tree).arg(&deb), b"", None) {
        return;
    }
    assert!(content.fits("x.deb") && !content.fits("x.rpm"));
    for (field, unit, text) in [
        ("package", "", "sample"),
        ("VERSION", "", "1.2-3"),
        ("Maintainer", "", "Jörg <j@example.org>"),
        ("Installed-Size", "bytes", "2097152"),
        ("Installed-Size", "KBYTES", "2048"),
        ("Installed-Size", "Mbytes", "2"),
        ("Depends", "", ""),
    ] {
        assert_eq!(content.get(&deb, field, unit), text, "{field} {unit}");
    }
    assert_eq!(content.value(&deb, "Depends", ""), Value::Empty);
    content.check_bad_files("bad.deb", "Version");
    assert_eq!(content.get(&deb, "Version", ""), "1.2-3");
}

#[test]
fn wdx_rpm() {
    let Some(content) = Content::new("rpm_wdx") else {
        return;
    };
    let path = content.dir.path().join("sample.rpm");
    fs::write(&path, rpm_file(b"")).unwrap();
    assert!(content.fits("x.RPM") && !content.fits("rpm"));
    assert_eq!(content.get(&path, "Package", ""), "sample");
    assert_eq!(content.get(&path, "Version", ""), "1.0");
    content.check_bad_files("bad.rpm", "Version");
}

#[test]
fn wdx_audioinfo() {
    let Some(content) = Content::new("audioinfo") else {
        return;
    };
    // Three seconds of silence: 8 kHz, one channel, 16 bits.
    let data = vec![0u8; 3 * 16_000];
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + data.len() as u32).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    for number in [1u16, 1] {
        wav.extend(number.to_le_bytes());
    }
    for number in [8_000u32, 16_000] {
        wav.extend(number.to_le_bytes());
    }
    for number in [2u16, 16] {
        wav.extend(number.to_le_bytes());
    }
    wav.extend(b"data");
    wav.extend((data.len() as u32).to_le_bytes());
    wav.extend(data);
    let path = content.dir.path().join("stille.wav");
    fs::write(&path, wav).unwrap();
    assert!(content.fits("x.wav") && content.fits("x.wvc") && !content.fits("x.txt"));
    let control = Control::new();
    let info = content.session.info(&control).unwrap();
    assert_eq!(info.fields.len(), 21);
    assert_eq!(info.fields[20].kind, FieldKind::FullText);
    assert_eq!(info.fields[0].kind, FieldKind::Choice);
    // By index: upstream's names are the plugin's business.
    let value = |field, unit| {
        let result = content.session.value(&path, field, unit, &control);
        result.unwrap()
    };
    assert_eq!(value(0, -1), Value::Text("Mono".into()));
    assert_eq!(value(1, 0), Value::Int(3));
    assert_eq!(
        (value(3, 0), value(3, 1)),
        (Value::Int(8000), Value::Int(8))
    );
    assert!(value(6, 0).is_empty());

    // Tags: an ID3v1 tag behind some MPEG frames (128 kbit/s, 44.1 kHz).
    let mut mp3 = Vec::new();
    for _ in 0..50 {
        mp3.extend([0xff, 0xfb, 0x90, 0x00]);
        mp3.resize(mp3.len() + 413, 0);
    }
    let mut tag = b"TAG".to_vec();
    for (text, size) in [
        ("A title", 30),
        ("An artist", 30),
        ("An album", 30),
        ("1999", 4),
    ] {
        let end = tag.len() + size;
        tag.extend(text.bytes());
        tag.resize(end, 0);
    }
    tag.resize(128, 0);
    mp3.extend(tag);
    let path = content.dir.path().join("song.mp3");
    fs::write(&path, mp3).unwrap();
    let fields = [(6, 0), (7, 0), (8, 0), (11, 0)];
    let values = content.session.values(&path, &fields, &control).unwrap();
    let texts: Vec<_> = values.iter().map(Value::to_text).collect();
    assert_eq!(texts, ["A title", "An artist", "An album", "1999"]);
    let mut text = String::new();
    let part = &mut |part: &str| {
        text.push_str(part);
        true
    };
    content
        .session
        .full_text(&path, 20, &control, part)
        .unwrap();
    assert!(
        text.contains("A title") && text.contains("An artist"),
        "{text}"
    );

    let name = info.fields[2].name.clone();
    for ending in ["mp3", "flac", "ogg", "wav", "m4a"] {
        content.check_bad_files(&format!("bad.{ending}"), &name);
    }
}
