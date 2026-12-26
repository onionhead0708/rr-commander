// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Everything against small servers in this process. Nothing here touches
//! `~/.ssh` or the network.
//!
//! The same suite runs against a real server (an empty folder there):
//! `DBLCMDR_TEST_URL=sftp://me@host/tmp/x DBLCMDR_TEST_PASSWORD=… cargo test
//! -p dc-vfs-net --test servers -- --ignored real_server`. A private key
//! instead of a password: `DBLCMDR_TEST_KEY=file`.
#![cfg(unix)]

mod ftp;
mod proxy;
mod sftp;

use std::{
    collections::HashMap,
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

use dc_core::{
    Control, EntryKind, FileEntry, FileSource, MaskList, OpContext, OpError, Operation,
    ask::{Choice, Question, QuestionKind},
    options::{FileExists, Symlinks},
    sync::{Flags, Selected, Sides, State, Tree},
};
use dc_vfs_local::{CopyOptions, LocalFileSource};
use dc_vfs_net::{
    ChangeRemoteModeOperation, DeleteRemoteOperation, MakeRemoteDirOperation, Network, Place,
    Profile, Prompt, Prompter, Protocol, RemoteFile, RemoteFileSource, RenameRemoteOperation,
    Reply, Server, TransferOperation,
};

/// Answers passwords and host keys, and counts the questions.
struct Answers {
    password: String,
    host: Reply,
    asked: Mutex<Vec<Prompt>>,
}

impl Prompter for Answers {
    fn ask(&self, prompt: Prompt, _: &Control) -> Reply {
        let reply = match &prompt {
            Prompt::Secret { .. } => Reply::Secret(self.password.clone()),
            _ => self.host.clone(),
        };
        self.asked.lock().unwrap().push(prompt);
        reply
    }
}

fn answers(password: &str) -> Arc<Answers> {
    Arc::new(Answers {
        password: password.into(),
        host: Reply::Always,
        asked: Mutex::default(),
    })
}

/// No keys of the user, only passwords.
fn profile() -> Profile {
    Profile {
        use_agent: false,
        ..Profile::default()
    }
}

struct World {
    network: Network,
    server: Server,
    answers: Arc<Answers>,
    /// The server's files.
    remote: tempfile::TempDir,
    local: tempfile::TempDir,
    _ssh: tempfile::TempDir,
    _runtime: tokio::runtime::Runtime,
    sftp: Option<Arc<sftp::Knobs>>,
    ftp: Option<Arc<ftp::Knobs>>,
}

fn world(protocol: Protocol, password: &str) -> World {
    let remote = tempfile::tempdir().unwrap();
    fs::create_dir(remote.path().join("home")).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (port, sftp, ftp) = match protocol {
        Protocol::Sftp | Protocol::Scp => {
            let (port, knobs) = sftp::start(&runtime, remote.path(), 1, 0);
            (port, Some(knobs), None)
        }
        _ => {
            let (port, knobs) = ftp::start(remote.path());
            (port, None, Some(knobs))
        }
    };
    let ssh = tempfile::tempdir().unwrap();
    let network = Network::new(Some(ssh.path().to_owned()));
    let server = Server::new(protocol, "127.0.0.1", port, "me");
    let answers = answers(password);
    network.set_prompter(answers.clone());
    network.set_profile(&server, profile());
    World {
        network,
        server,
        answers,
        remote,
        local: tempfile::tempdir().unwrap(),
        _ssh: ssh,
        _runtime: runtime,
        sftp,
        ftp,
    }
}

impl World {
    fn source(&self) -> RemoteFileSource {
        RemoteFileSource::new(self.network.clone(), self.server.clone())
    }

    fn home(&self) -> PathBuf {
        self.remote.path().join("home")
    }

    fn there(&self) -> Place {
        Place::Remote(self.server.clone(), "/home".into())
    }

    fn here_dir(&self) -> &Path {
        self.local.path()
    }

    fn here(&self) -> Place {
        Place::Local(self.local.path().to_owned())
    }

    fn transfer(
        &self,
        from: Place,
        names: &[&str],
        to: Place,
        move_: bool,
        options: CopyOptions,
    ) -> TransferOperation {
        transfer(&self.network, from, names, to, move_, options)
    }
}

fn transfer(
    network: &Network,
    from: Place,
    names: &[&str],
    to: Place,
    move_: bool,
    options: CopyOptions,
) -> TransferOperation {
    TransferOperation::new(
        network.clone(),
        from,
        names.iter().map(Into::into).collect(),
        to,
        None,
        move_,
        options,
    )
}

/// Runs without expecting a question.
fn run(mut op: impl Operation) -> Result<bool, OpError> {
    let asker = |q: &Question| panic!("unexpected question {q:?}");
    let mut ctx = OpContext::new(Control::new(), Box::new(asker), None);
    op.run(&mut ctx).map(|outcome| outcome.complete)
}

fn run_with(
    mut op: impl Operation,
    answer: impl FnMut(&Question) -> Choice + Send + 'static,
) -> Result<bool, OpError> {
    let mut answer = answer;
    let asker = move |q: &Question| answer(q).into();
    let mut ctx = OpContext::new(Control::new(), Box::new(asker), None);
    op.run(&mut ctx).map(|outcome| outcome.complete)
}

fn list(source: &RemoteFileSource, dir: &str) -> HashMap<String, FileEntry> {
    source
        .list(Path::new(dir), 100)
        .unwrap()
        .flat_map(Result::unwrap)
        .map(|e| (e.name.to_string_lossy().into_owned(), e))
        .collect()
}

/// A folder with about everything in it.
fn fill(dir: &Path) {
    fs::create_dir_all(dir.join("d/empty")).unwrap();
    fs::create_dir_all(dir.join("d/sub dir")).unwrap();
    fs::write(dir.join("d/sub dir/b ü.txt"), "bb").unwrap();
    fs::write(dir.join("d/zero"), "").unwrap();
    fs::write(dir.join("d/big"), big()).unwrap();
    let old = UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    let file = fs::File::open(dir.join("d/big")).unwrap();
    file.set_modified(old).unwrap();
}

fn big() -> Vec<u8> {
    (0..3_000_017u32).map(|i| (i * 7 / 5) as u8).collect()
}

fn check(dir: &Path) {
    assert!(dir.join("d/empty").is_dir());
    assert_eq!(fs::read(dir.join("d/sub dir/b ü.txt")).unwrap(), b"bb");
    assert_eq!(fs::read(dir.join("d/zero")).unwrap(), b"");
    assert!(fs::read(dir.join("d/big")).unwrap() == big(), "big differs");
    let modified = fs::metadata(dir.join("d/big")).unwrap().modified().unwrap();
    assert_eq!(
        modified.duration_since(UNIX_EPOCH).unwrap().as_secs(),
        1_500_000_000
    );
}

const ALL: [Protocol; 3] = [Protocol::Sftp, Protocol::Ftp, Protocol::Scp];

#[test]
fn listing() {
    for protocol in ALL {
        let w = world(protocol, "secret");
        let home = w.home();
        fs::create_dir(home.join("dir")).unwrap();
        fs::write(home.join("a file"), "12345").unwrap();
        for n in 0..20 {
            fs::write(home.join(format!("f{n}")), "").unwrap();
        }
        std::os::unix::fs::symlink("dir", home.join("to-dir")).unwrap();
        std::os::unix::fs::symlink("a file", home.join("to-file")).unwrap();
        let no_list = |on| {
            if let Some(ftp) = &w.ftp {
                ftp.no_mlsd.store(on, Ordering::SeqCst);
            }
        };
        for old_server in [false, true] {
            no_list(old_server);
            w.network.disconnect(&w.server);
            let source = w.source();
            let entries = list(&source, "/home");
            assert_eq!(entries.len(), 24, "{protocol:?}");
            assert_eq!(entries["a file"].size, 5);
            assert_eq!(entries["a file"].kind, EntryKind::File);
            assert_eq!(entries["dir"].kind, EntryKind::Dir);
            for (name, target, is_dir) in [("to-dir", "dir", true), ("to-file", "a file", false)] {
                let EntryKind::Symlink {
                    target: text,
                    target_is_dir,
                } = &entries[name].kind
                else {
                    panic!("{name}: {:?}", entries[name]);
                };
                assert_eq!(text, Path::new(target));
                assert_eq!(*target_is_dir, Some(is_dir), "{protocol:?} {name}");
            }
            assert!(source.list(Path::new("/nope"), 100).is_err());
            let control = Control::new();
            assert!(source.is_dir(Path::new("/home/dir"), &control).unwrap());
            assert!(!source.is_dir(Path::new("/home/nope"), &control).unwrap());
            assert_eq!(
                w.network.home(&w.server, &control).unwrap(),
                Path::new("/home")
            );
        }
    }
}

#[test]
fn files_are_read_as_they_come() {
    use std::io::Read as _;
    for protocol in ALL {
        let w = world(protocol, "secret");
        fs::write(w.home().join("big"), big()).unwrap();
        fs::write(w.home().join("empty"), "").unwrap();
        let control = Control::new();
        let open = |path: &str| RemoteFile::open(&w.network, &w.server, Path::new(path), &control);
        for (name, expected) in [("big", big()), ("empty", Vec::new())] {
            let mut data = Vec::new();
            let mut file = open(&format!("/home/{name}")).unwrap();
            file.read_to_end(&mut data).unwrap();
            assert_eq!(file.read(&mut [0; 9]).unwrap(), 0);
            assert!(data == expected, "{protocol:?} {name}");
        }
        assert!(open("/home/nope").is_err());
        // Left in the middle; the next one is not disturbed.
        let mut start = [0; 100];
        open("/home/big").unwrap().read_exact(&mut start).unwrap();
        assert_eq!(start, big()[..100]);
        assert_eq!(list(&w.source(), "/home").len(), 2);
    }
}

#[test]
fn upload_download_and_between_servers() {
    for protocol in ALL {
        let w = world(protocol, "secret");
        fill(w.local.path());
        assert!(
            run(w.transfer(w.here(), &["d"], w.there(), false, CopyOptions::default())).unwrap()
        );
        check(&w.home());
        let back = tempfile::tempdir().unwrap();
        let to = Place::Local(back.path().to_owned());
        assert!(run(w.transfer(w.there(), &["d"], to, false, CopyOptions::default())).unwrap());
        check(back.path());
        // Nothing left of the temporary names.
        assert_eq!(fs::read_dir(back.path().join("d")).unwrap().count(), 4);

        // To a server of the other kind, over the same network.
        for other in ALL {
            let x = world(other, "secret");
            let network = &w.network;
            network.set_profile(&x.server, profile());
            assert!(
                run(transfer(
                    network,
                    w.there(),
                    &["d"],
                    x.there(),
                    false,
                    CopyOptions::default()
                ))
                .unwrap()
            );
            check(&x.home());
        }
    }
}

#[test]
fn moves() {
    for protocol in ALL {
        let w = world(protocol, "secret");
        fill(w.local.path());
        assert!(
            run(w.transfer(w.here(), &["d"], w.there(), true, CopyOptions::default())).unwrap()
        );
        check(&w.home());
        assert!(!w.local.path().join("d").exists());
        // Within the server: a rename.
        fs::create_dir(w.home().join("in")).unwrap();
        let inside = Place::Remote(w.server.clone(), "/home/in".into());
        let op = w.transfer(
            w.there(),
            &["d"],
            inside.clone(),
            true,
            CopyOptions::default(),
        );
        assert!(run(op).unwrap());
        check(&w.home().join("in"));
        assert!(!w.home().join("d").exists());
        // Back, with a file that stays.
        fs::create_dir(w.local.path().join("d")).unwrap();
        fs::write(w.local.path().join("d/zero"), "mine").unwrap();
        let op = w.transfer(inside, &["d"], w.here(), true, CopyOptions::default());
        let complete = run_with(op, |q| match q.kind {
            QuestionKind::DirExists { .. } => Choice::CopyInto,
            QuestionKind::FileExists { .. } => Choice::Skip,
            _ => panic!("{q:?}"),
        });
        assert!(!complete.unwrap());
        assert_eq!(fs::read(w.local.path().join("d/zero")).unwrap(), b"mine");
        assert!(w.local.path().join("d/big").exists());
        assert!(w.home().join("in/d/zero").exists());
        assert!(!w.home().join("in/d/big").exists());
        assert!(!w.home().join("in/d/sub dir").exists());
    }
}

#[test]
fn existing_files() {
    for protocol in ALL {
        let w = world(protocol, "secret");
        fs::write(w.local.path().join("f.txt"), "new").unwrap();
        fs::write(w.home().join("f.txt"), "old!").unwrap();
        let options = |file_exists| CopyOptions {
            file_exists,
            ..CopyOptions::default()
        };
        let up =
            |file_exists| w.transfer(w.here(), &["f.txt"], w.there(), false, options(file_exists));
        assert!(!run(up(FileExists::Skip)).unwrap());
        assert_eq!(fs::read(w.home().join("f.txt")).unwrap(), b"old!");
        assert!(run(up(FileExists::AutoRenameSource)).unwrap());
        assert_eq!(fs::read(w.home().join("f.txt")).unwrap(), b"old!");
        assert!(run(up(FileExists::AutoRenameTarget)).unwrap());
        assert_eq!(fs::read(w.home().join("f.txt")).unwrap(), b"new");
        assert_eq!(fs::read_dir(w.home()).unwrap().count(), 3);
        fs::write(w.home().join("f.txt"), "x").unwrap();
        assert!(run(up(FileExists::Overwrite)).unwrap());
        assert_eq!(fs::read(w.home().join("f.txt")).unwrap(), b"new");
        // A copy onto itself must never empty the file.
        let op = w.transfer(
            w.there(),
            &["f.txt"],
            w.there(),
            false,
            options(FileExists::Overwrite),
        );
        let asked = run_with(op, |q| {
            assert!(matches!(q.kind, QuestionKind::SameFile { .. }));
            Choice::Skip
        });
        assert!(!asked.unwrap());
        assert_eq!(fs::read(w.home().join("f.txt")).unwrap(), b"new");
    }
}

#[test]
fn appending_and_resuming() {
    for protocol in ALL {
        let w = world(protocol, "secret");
        let (here, there) = (w.local.path().to_owned(), w.home());
        let big = big();
        for (name, up) in [("up", true), ("down", false)] {
            let (from, to) = if up { (&here, &there) } else { (&there, &here) };
            let run = |choice, move_| {
                let (from, to) = if up {
                    (w.here(), w.there())
                } else {
                    (w.there(), w.here())
                };
                let op = w.transfer(from, &[name], to, move_, CopyOptions::default());
                run_with(op, move |q| {
                    assert!(q.choices.contains(&choice), "{q:?}");
                    choice
                })
                .unwrap()
            };
            fs::write(from.join(name), &big).unwrap();
            // Only the rest is sent: the beginning is not looked at.
            let mut part = big[..100_001].to_vec();
            part[0] ^= 1;
            fs::write(to.join(name), &part).unwrap();
            assert!(run(Choice::Resume, false));
            let mut whole = big.clone();
            whole[0] ^= 1;
            assert!(
                fs::read(to.join(name)).unwrap() == whole,
                "{protocol:?} {name}"
            );
            fs::write(to.join(name), "head").unwrap();
            assert!(run(Choice::Append, true));
            let both = [b"head", &big[..]].concat();
            assert!(
                fs::read(to.join(name)).unwrap() == both,
                "{protocol:?} {name}"
            );
            assert!(!from.join(name).exists());
        }
        // Moving within a server renames: nothing to append to.
        fs::create_dir(there.join("d")).unwrap();
        fs::write(there.join("f"), "longer").unwrap();
        fs::write(there.join("d/f"), "old").unwrap();
        let to = Place::Remote(w.server.clone(), "/home/d".into());
        let op = w.transfer(w.there(), &["f"], to, true, CopyOptions::default());
        let done = run_with(op, |q| {
            assert!(!q.choices.contains(&Choice::Append));
            Choice::Skip
        });
        assert!(!done.unwrap());
    }
}

/// `LIST` says "Jan 2 2020" for every file; comparing must not go by that.
#[test]
fn rough_listing_times_are_not_compared() {
    let w = world(Protocol::Ftp, "secret");
    let knobs = w.ftp.as_ref().unwrap();
    knobs.no_mlsd.store(true, Ordering::SeqCst);
    knobs.mdtm.store(true, Ordering::SeqCst);
    let write = |dir: &Path, name: &str, text: &str, secs: u64| {
        fs::write(dir.join(name), text).unwrap();
        let time = UNIX_EPOCH + Duration::from_secs(secs);
        let file = fs::File::options().write(true).open(dir.join(name));
        file.unwrap().set_modified(time).unwrap();
    };
    let (here, there) = (w.local.path(), w.home());
    // All later than 2020, so by the listing the local file is newer.
    for (name, local, remote) in [
        ("same", 1_700_000_000, 1_700_000_000),
        ("older", 1_700_000_000, 1_700_000_100),
        ("newer", 1_700_000_100, 1_700_000_000),
    ] {
        write(here, name, "local", local);
        write(&there, name, "there", remote);
    }
    let source = w.source();
    let tree = Tree::scan(
        &Sides {
            left: (&LocalFileSource, here),
            right: (&source, Path::new("/home")),
        },
        Flags::default(),
        &MaskList::new("*"),
        &Selected::default(),
        &Control::new(),
        &mut |_| (),
    )
    .unwrap();
    let states: Vec<_> = tree.dirs[0]
        .files
        .iter()
        .map(|f| (f.name.as_str(), f.state))
        .collect();
    assert_eq!(
        states,
        [
            ("newer", State::CopyToRight),
            ("older", State::CopyToLeft),
            ("same", State::Equal),
        ]
    );

    let options = || CopyOptions {
        file_exists: FileExists::OverwriteOlder,
        ..CopyOptions::default()
    };
    let names = ["older", "newer"];
    run(w.transfer(w.here(), &names, w.there(), false, options())).unwrap();
    assert_eq!(fs::read(there.join("older")).unwrap(), b"there");
    assert_eq!(fs::read(there.join("newer")).unwrap(), b"local");
    write(&there, "newer", "there", 1_700_000_000);
    run(w.transfer(w.there(), &names, w.here(), false, options())).unwrap();
    assert_eq!(fs::read(here.join("older")).unwrap(), b"there");
    assert_eq!(fs::read(here.join("newer")).unwrap(), b"local");
}

#[test]
fn a_folder_never_goes_into_itself() {
    for protocol in ALL {
        let w = world(protocol, "secret");
        fs::create_dir_all(w.home().join("d/e")).unwrap();
        let inside = Place::Remote(w.server.clone(), "/home/d/e".into());
        for move_ in [false, true] {
            let op = w.transfer(
                w.there(),
                &["d"],
                inside.clone(),
                move_,
                CopyOptions::default(),
            );
            assert!(matches!(run(op), Err(OpError::Invalid(_))));
        }
    }
}

#[test]
fn links() {
    let w = world(Protocol::Sftp, "secret");
    fs::write(w.home().join("f"), "text").unwrap();
    std::os::unix::fs::symlink("f", w.home().join("l")).unwrap();
    std::os::unix::fs::symlink(".", w.home().join("loop")).unwrap();
    let options = |symlinks| CopyOptions {
        symlinks,
        ..CopyOptions::default()
    };
    let kept = w.transfer(
        w.there(),
        &["l"],
        w.here(),
        false,
        options(Symlinks::DontFollow),
    );
    assert!(run(kept).unwrap());
    let here = w.local.path().join("l");
    assert_eq!(fs::read_link(&here).unwrap(), Path::new("f"));
    // Up again: the text and the link are not swapped.
    let up = Place::Remote(w.server.clone(), "/".into());
    let op = w.transfer(w.here(), &["l"], up, false, options(Symlinks::DontFollow));
    assert!(run(op).unwrap());
    assert_eq!(
        fs::read_link(w.remote.path().join("l")).unwrap(),
        Path::new("f")
    );
    fs::remove_file(&here).unwrap();
    let followed = w.transfer(
        w.there(),
        &["l"],
        w.here(),
        false,
        options(Symlinks::Follow),
    );
    assert!(run(followed).unwrap());
    assert!(fs::symlink_metadata(&here).unwrap().is_file());
    assert_eq!(fs::read(&here).unwrap(), b"text");
    // Deleting a link leaves what it points to.
    let op = DeleteRemoteOperation::new(
        w.network.clone(),
        w.server.clone(),
        "/home".into(),
        vec!["loop".into()],
    );
    assert!(run(op).unwrap());
    assert!(w.home().join("f").exists() && !w.home().join("loop").exists());
}

#[test]
fn make_and_delete_folders() {
    for protocol in ALL {
        let w = world(protocol, "secret");
        let make = |path: &str| {
            MakeRemoteDirOperation::new(w.network.clone(), w.server.clone(), Path::new(path))
        };
        assert!(run(make("/home/x/y z")).unwrap());
        assert!(w.home().join("x/y z").is_dir());
        assert!(matches!(run(make("/home/x")), Err(OpError::Io { .. })));
        fill(&w.home().join("x"));
        let delete = DeleteRemoteOperation::new(
            w.network.clone(),
            w.server.clone(),
            "/home".into(),
            vec!["x".into()],
        );
        assert!(run(delete).unwrap());
        assert_eq!(fs::read_dir(w.home()).unwrap().count(), 0);
    }
}

#[test]
fn many_files_get_new_names() {
    for protocol in ALL {
        let w = world(protocol, "secret");
        for name in ["a", "b", "c", "taken"] {
            fs::write(w.home().join(name), name).unwrap();
        }
        // Two swap, one takes the name of another file.
        let items = [("a", "b"), ("b", "a"), ("c", "taken")];
        let items = items.map(|(old, new)| (Path::new("/home").join(old), new.to_owned()));
        let renames = dc_vfs_local::rename::BatchRenameOperation::new(
            items.to_vec(),
            FileExists::Ask,
            Default::default(),
        );
        let op = RenameRemoteOperation::new(w.network.clone(), w.server.clone(), renames);
        let done = run_with(op, |q| {
            assert!(matches!(q.kind, QuestionKind::FileExists { .. }));
            Choice::Overwrite
        });
        assert!(done.unwrap());
        for (name, content) in [("a", "b"), ("b", "a"), ("taken", "c")] {
            let found = fs::read_to_string(w.home().join(name)).unwrap();
            assert_eq!(found, content, "{protocol:?}");
        }
        assert_eq!(fs::read_dir(w.home()).unwrap().count(), 3);
    }
}

#[test]
fn permissions_and_times() {
    use std::os::unix::fs::PermissionsExt as _;
    for protocol in ALL {
        let w = world(protocol, "secret");
        let top = w.home().join("top");
        fs::create_dir(&top).unwrap();
        fs::write(top.join("f"), "x").unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
        let set =
            |path: &Path, m| fs::set_permissions(path, fs::Permissions::from_mode(m)).unwrap();
        set(&top, 0o755);
        set(&top.join("f"), 0o604);
        let change = |set, clear, recursive| {
            ChangeRemoteModeOperation::new(
                w.network.clone(),
                w.server.clone(),
                "/home".into(),
                vec!["top".into()],
                (set, clear),
                recursive,
            )
        };
        assert!(run(change(0o020, 0o004, false)).unwrap());
        assert_eq!((mode(&top), mode(&top.join("f"))), (0o771, 0o604));
        let time = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        assert!(run(change(0o020, 0o004, true).with_modified(Some(time))).unwrap());
        assert_eq!(
            (mode(&top), mode(&top.join("f"))),
            (0o771, 0o620),
            "{protocol:?}"
        );
        assert_eq!(
            fs::metadata(top.join("f")).unwrap().modified().unwrap(),
            time
        );
        // Only SFTP knows the others.
        let sticky = run_with(change(0o1000, 0, false), |_| Choice::Skip).unwrap();
        assert_eq!(sticky, !protocol.is_ftp());
    }
}

#[test]
fn through_a_proxy() {
    for protocol in ALL {
        for kind in ["socks4", "socks5", "http"] {
            let w = world(protocol, "secret");
            fill(&w.home());
            let (port, made) = proxy::start();
            // A name only the proxy can look up.
            let server = Server::new(protocol, "inner.test", w.server.port, "me");
            let set = |user: &str| {
                let proxy = format!("{kind}://{user}127.0.0.1:{port}");
                w.network
                    .set_profile(&server, Profile { proxy, ..profile() });
            };
            let asked = Arc::new(Mutex::new(Vec::new()));
            let (log, answer) = (asked.clone(), Arc::new(Mutex::new("wrong")));
            let say = answer.clone();
            w.network.set_prompter(Arc::new(dc_vfs_net::ChannelPrompter(
                move |pending: dc_vfs_net::PendingPrompt| {
                    let reply = match &pending.prompt {
                        Prompt::Secret { what, .. } if what.contains("proxy") => {
                            log.lock().unwrap().push(what.clone());
                            Reply::Secret(say.lock().unwrap().to_string())
                        }
                        Prompt::Secret { .. } => Reply::Secret("secret".into()),
                        _ => Reply::Once,
                    };
                    pending.reply(reply);
                },
            )));
            let home = || w.network.home(&server, &Control::new());
            set("");
            assert!(home().unwrap_err().to_string().starts_with("proxy: "));
            set("out@");
            if kind != "socks4" {
                let err = home().unwrap_err();
                assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied, "{err}");
            }
            *answer.lock().unwrap() = "pass";
            home().unwrap();
            let get = transfer(
                &w.network,
                Place::Remote(server.clone(), "/home".into()),
                &["d"],
                w.here(),
                false,
                CopyOptions::default(),
            );
            assert!(run(get).unwrap());
            check(w.local.path());
            // FTP's data connections too.
            let least = if protocol.is_ssh() { 1 } else { 3 };
            assert!(made.load(Ordering::SeqCst) >= least, "{protocol:?} {kind}");
            // Once wrong, once right, then remembered.
            let times = if kind == "socks4" { 0 } else { 2 };
            assert_eq!(asked.lock().unwrap().len(), times);
        }
    }
}

#[test]
fn a_shell_takes_every_name() {
    let w = world(Protocol::Scp, "secret");
    let source = w.source();
    let control = Control::new();
    let names = [
        "a b",
        "it's",
        "new\nline",
        "$HOME `x`",
        "-rf",
        "\\back\\n",
        "ü",
        "*",
        " -> ",
        "tab\t",
        "{}",
        "\"q\"",
        "end ",
    ];
    fs::create_dir(w.here_dir().join("odd")).unwrap();
    for name in names {
        fs::write(w.here_dir().join("odd").join(name), name).unwrap();
    }
    std::os::unix::fs::symlink("no -> where", w.home().join("dead")).unwrap();
    std::os::unix::fs::symlink(".", w.home().join("dir link")).unwrap();
    let up = w.transfer(w.here(), &["odd"], w.there(), false, CopyOptions::default());
    assert!(run(up).unwrap());
    for name in names {
        let path = Path::new("/home/odd").join(name);
        assert_eq!(
            fs::read_to_string(w.home().join("odd").join(name)).unwrap(),
            name
        );
        let entry = source.stat(&path, &control).unwrap().unwrap();
        assert_eq!(
            (entry.name.to_str(), entry.size),
            (Some(name), name.len() as u64)
        );
    }
    let list = |dir: &str| {
        let entries = source.list_with(Path::new(dir), 100, &control).unwrap();
        let mut all: Vec<FileEntry> = entries.flat_map(|batch| batch.unwrap()).collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        all
    };
    let mut sorted = names;
    sorted.sort();
    let listed: Vec<_> = list("/home/odd").into_iter().map(|e| e.name).collect();
    assert_eq!(listed, sorted);
    let link = |target: &str, dir| EntryKind::Symlink {
        target: target.into(),
        target_is_dir: Some(dir),
    };
    let kinds: Vec<_> = list("/home").into_iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        [link("no -> where", false), link(".", true), EntryKind::Dir]
    );
    // Back again, and gone.
    let back = tempfile::tempdir().unwrap();
    let there = Place::Local(back.path().to_owned());
    let down = w.transfer(w.there(), &["odd"], there, true, CopyOptions::default());
    assert!(run(down).unwrap());
    for name in names {
        assert_eq!(
            fs::read_to_string(back.path().join("odd").join(name)).unwrap(),
            name
        );
    }
    assert!(!w.home().join("odd").exists());
    assert!(
        source
            .stat(Path::new("/home/odd"), &control)
            .unwrap()
            .is_none()
    );
    assert!(
        source
            .list_with(Path::new("/home/odd"), 100, &control)
            .is_err()
    );
}

/// BusyBox and the BSDs.
#[test]
fn a_shell_without_gnu_tools() {
    let w = world(Protocol::Scp, "secret");
    let knobs = w.sftp.as_ref().unwrap();
    knobs.plain_ls.store(true, Ordering::SeqCst);
    fill(&w.home());
    let get = w.transfer(w.there(), &["d"], w.here(), false, CopyOptions::default());
    assert!(run(get).unwrap());
    check(w.local.path());
}

#[test]
fn one_connection_and_one_question() {
    let w = world(Protocol::Sftp, "secret");
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| list(&w.source(), "/"));
        }
    });
    let asked = w.answers.asked.lock().unwrap().len();
    // The host key and the password, once each.
    assert_eq!(asked, 2);
    // The key check ended the first connection.
    assert_eq!(
        w.sftp.as_ref().unwrap().connections.load(Ordering::SeqCst),
        2
    );
    assert!(w.network.is_connected(&w.server));
    w.network.disconnect(&w.server);
    assert!(!w.network.is_connected(&w.server));
    // The key is known now; the password was forgotten.
    list(&w.source(), "/");
    let asked = w.answers.asked.lock().unwrap();
    assert_eq!(asked.len(), 3);
    assert!(matches!(asked[2], Prompt::Secret { .. }));
}

#[test]
fn wrong_passwords_end() {
    for protocol in ALL {
        let w = world(protocol, "wrong");
        assert!(w.source().list(Path::new("/"), 100).is_err());
        let asked = w.answers.asked.lock().unwrap();
        let attempts: Vec<u32> = asked
            .iter()
            .filter_map(|p| match p {
                Prompt::Secret { attempt, .. } => Some(*attempt),
                _ => None,
            })
            .collect();
        assert_eq!(attempts, [0, 1, 2], "{protocol:?}");
    }
}

#[test]
fn a_changed_host_key_is_refused() {
    let w = world(Protocol::Sftp, "secret");
    list(&w.source(), "/");
    w.network.disconnect(&w.server);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    // Another key under the same name: what `known_hosts` has is wrong now.
    let (port, _) = sftp::start(&runtime, w.remote.path(), 2, 0);
    let known = w._ssh.path().join("known_hosts");
    let text = fs::read_to_string(&known).unwrap();
    let text = text.replace(&format!(":{} ", w.server.port), &format!(":{port} "));
    fs::write(&known, text).unwrap();
    let other = Server::new(Protocol::Sftp, "127.0.0.1", port, "me");
    w.network.set_profile(&other, profile());
    let before = w.answers.asked.lock().unwrap().len();
    let source = RemoteFileSource::new(w.network.clone(), other);
    let err = source.list(Path::new("/"), 100).err().unwrap();
    assert!(err.to_string().contains("HOST KEY HAS CHANGED"), "{err}");
    assert_eq!(w.answers.asked.lock().unwrap().len(), before);
}

#[test]
fn short_reads() {
    let w = world(Protocol::Sftp, "secret");
    fs::write(w.home().join("big"), big()).unwrap();
    w.sftp
        .as_ref()
        .unwrap()
        .max_read
        .store(5000, Ordering::SeqCst);
    assert!(run(w.transfer(w.there(), &["big"], w.here(), false, CopyOptions::default())).unwrap());
    assert!(fs::read(w.local.path().join("big")).unwrap() == big());
}

#[test]
fn a_lost_connection_can_be_retried() {
    let w = world(Protocol::Sftp, "secret");
    fs::write(w.home().join("big"), big()).unwrap();
    fs::write(w.local.path().join("big"), "old").unwrap();
    w.sftp
        .as_ref()
        .unwrap()
        .reads_left
        .store(20, Ordering::SeqCst);
    let here = w.local.path().to_owned();
    let options = CopyOptions {
        file_exists: FileExists::Overwrite,
        ..CopyOptions::default()
    };
    let retries = Arc::new(AtomicUsize::new(0));
    let seen = retries.clone();
    let op = w.transfer(w.there(), &["big"], w.here(), false, options);
    let complete = run_with(op, move |q| {
        assert!(matches!(q.kind, QuestionKind::Error { .. }), "{q:?}");
        // The file it replaces is still whole.
        assert_eq!(fs::read(here.join("big")).unwrap(), b"old");
        seen.fetch_add(1, Ordering::SeqCst);
        Choice::Retry
    });
    assert!(complete.unwrap());
    assert_eq!(retries.load(Ordering::SeqCst), 1);
    assert!(fs::read(w.local.path().join("big")).unwrap() == big());
    assert_eq!(fs::read_dir(w.local.path()).unwrap().count(), 1);
}

/// `step` must return soon after being cancelled, whatever the server does.
fn ends_when_cancelled(what: &str, step: impl FnOnce(&Control)) {
    let control = Control::new();
    let canceller = {
        let control = control.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            control.cancel();
            Instant::now()
        })
    };
    step(&control);
    let waited = canceller.join().unwrap().elapsed();
    assert!(waited < Duration::from_secs(2), "{what}: {waited:?}");
}

#[test]
fn silent_servers_can_be_cancelled() {
    // Accepts (in the backlog) and never says a word.
    let mute = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = mute.local_addr().unwrap().port();
    for protocol in Protocol::ALL {
        let server = Server::new(protocol, "127.0.0.1", port, "me");
        let source = RemoteFileSource::new(Network::new(None), server);
        ends_when_cancelled(&format!("connect {protocol:?}"), |control| {
            assert!(source.list_with(Path::new("/"), 100, control).is_err());
        });
    }
    // Stops in the middle of a listing.
    let w = world(Protocol::Sftp, "secret");
    for n in 0..20 {
        fs::write(w.home().join(format!("f{n}")), "").unwrap();
    }
    list(&w.source(), "/");
    let stall = &w.sftp.as_ref().unwrap().stall_listing;
    stall.store(true, Ordering::SeqCst);
    ends_when_cancelled("SFTP listing", |control| {
        let listing = w.source().list_with(Path::new("/home"), 100, control);
        let batches: Vec<_> = listing.unwrap().collect();
        assert!(batches[0].is_ok() && batches.last().unwrap().is_err());
    });

    let w = world(Protocol::Ftp, "secret");
    fs::write(w.home().join("f"), "x").unwrap();
    list(&w.source(), "/");
    let stall = &w.ftp.as_ref().unwrap().stall_data;
    stall.store(true, Ordering::SeqCst);
    ends_when_cancelled("FTP listing", |control| {
        let listing = w.source().list_with(Path::new("/home"), 100, control);
        assert!(listing.unwrap().all(|batch| batch.is_err()));
    });
    ends_when_cancelled("FTP download", |control| {
        let dest = w.local.path().join("f");
        let path = Path::new("/home/f");
        let result = dc_vfs_net::download(&w.network, &w.server, path, &dest, control);
        assert!(result.is_err());
    });
    assert_eq!(fs::read_dir(w.local.path()).unwrap().count(), 0);
    // And the next listing gets a connection that works.
    stall.store(false, Ordering::SeqCst);
    assert_eq!(list(&w.source(), "/home").len(), 1);
}

#[test]
fn downloads_for_promises() {
    for protocol in ALL {
        let w = world(protocol, "secret");
        fill(&w.home());
        let control = Control::new();
        let get = |from: &str, to: &str| {
            let dest = w.local.path().join(to);
            dc_vfs_net::download(&w.network, &w.server, Path::new(from), &dest, &control)
        };
        get("/home/d", "d").unwrap();
        check(w.local.path());
        get("/home/d/zero", "other name").unwrap();
        assert!(w.local.path().join("other name").is_file());
        assert!(get("/home/nope", "nope").is_err());
        assert!(!w.local.path().join("nope").exists());
    }
}

/// See the top of this file.
#[test]
#[ignore = "needs a server"]
fn real_server() {
    let url = std::env::var("DBLCMDR_TEST_URL").expect("DBLCMDR_TEST_URL");
    let password = std::env::var("DBLCMDR_TEST_PASSWORD").unwrap_or_default();
    let (server, path) = Server::parse_url(&url).expect("a server URL");
    let base = path.expect("a path in the URL");
    let ssh = tempfile::tempdir().unwrap();
    let network = Network::new(Some(ssh.path().to_owned()));
    let answers = answers(&password);
    network.set_prompter(answers.clone());
    network.set_profile(
        &server,
        Profile {
            private_key: std::env::var_os("DBLCMDR_TEST_KEY").map(PathBuf::from),
            ..profile()
        },
    );
    let local = tempfile::tempdir().unwrap();
    fill(local.path());
    std::os::unix::fs::symlink("big", local.path().join("d/link")).unwrap();
    let there = Place::Remote(server.clone(), base.clone());
    let options = CopyOptions {
        symlinks: if server.protocol.is_ssh() {
            Symlinks::DontFollow
        } else {
            Symlinks::Follow
        },
        ..CopyOptions::default()
    };
    let start = Instant::now();
    let here = Place::Local(local.path().to_owned());
    let up = transfer(
        &network,
        here,
        &["d"],
        there.clone(),
        false,
        options.clone(),
    );
    assert!(run(up).unwrap());
    println!(
        "up {:?}, asked {:?}",
        start.elapsed(),
        answers.asked.lock().unwrap()
    );
    let source = RemoteFileSource::new(network.clone(), server.clone());
    let entries = list(&source, base.join("d").to_str().unwrap());
    println!("{entries:#?}");
    assert_eq!(entries.len(), 5);
    let back = tempfile::tempdir().unwrap();
    let to = Place::Local(back.path().to_owned());
    let start = Instant::now();
    assert!(
        run(transfer(
            &network,
            there.clone(),
            &["d"],
            to,
            false,
            options
        ))
        .unwrap()
    );
    println!("down {:?}", start.elapsed());
    check(back.path());
    if server.protocol.is_ssh() {
        let link = fs::read_link(back.path().join("d/link")).unwrap();
        assert_eq!(link, Path::new("big"));
    }
    let make = MakeRemoteDirOperation::new(network.clone(), server.clone(), &base.join("m/n"));
    assert!(run(make).unwrap());
    let inside = Place::Remote(server.clone(), base.join("m/n"));
    let op = transfer(
        &network,
        there,
        &["d"],
        inside,
        true,
        CopyOptions::default(),
    );
    assert!(run(op).unwrap());
    assert!(source.list(&base.join("d"), 100).is_err());
    let delete = DeleteRemoteOperation::new(network, server, base.clone(), vec!["m".into()]);
    assert!(run(delete).unwrap());
    assert!(list(&source, base.to_str().unwrap()).is_empty());
}

/// Against Samba: `DBLCMDR_TEST_URL=smb://me@host/share/empty` as above, and
/// a second share called `other`.
#[test]
#[ignore = "needs a Samba server"]
fn real_shares() {
    let url = std::env::var("DBLCMDR_TEST_URL").expect("DBLCMDR_TEST_URL");
    let password = std::env::var("DBLCMDR_TEST_PASSWORD").unwrap_or_default();
    let (server, path) = Server::parse_url(&url).expect("a server URL");
    let base = path.expect("a path in the URL");
    let network = Network::new(None);
    let control = Control::new();
    network.set_prompter(answers("wrong"));
    let err = network.home(&server, &control).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied, "{err}");
    network.set_prompter(answers(&password));
    assert_eq!(network.home(&server, &control).unwrap(), Path::new("/"));

    let source = RemoteFileSource::new(network.clone(), server.clone());
    let shares: Vec<_> = list(&source, "/").into_keys().collect();
    assert!(shares.iter().any(|name| name == "other"), "{shares:?}");
    assert!(source.is_dir(Path::new("/other"), &control).unwrap());
    assert!(source.list(Path::new("/nothing here"), 100).is_err());
    let make = MakeRemoteDirOperation::new(network.clone(), server.clone(), Path::new("/new"));
    assert!(run(make).is_err());

    let local = tempfile::tempdir().unwrap();
    let here = Place::Local(local.path().to_owned());
    let there = Place::Remote(server.clone(), base.clone());
    let other = Place::Remote(server.clone(), "/other".into());
    // What Windows forbids in names, and no ASCII.
    let names = [
        "a:b*c?.txt",
        "\"q\" <x>|y",
        "back\\slash",
        "ü €.txt",
        "end.",
    ];
    for name in names {
        fs::write(local.path().join(name), name).unwrap();
    }
    fill(local.path());
    let mut all = names.to_vec();
    all.push("d");
    let copy = |from: &Place, to: &Place, move_, options| {
        run(transfer(
            &network,
            from.clone(),
            &all,
            to.clone(),
            move_,
            options,
        ))
        .unwrap()
    };
    assert!(copy(&here, &there, false, CopyOptions::default()));
    let listed = list(&source, base.to_str().unwrap());
    for name in names {
        assert_eq!(listed[name].size, name.len() as u64);
    }
    // To another share, which no rename can do.
    assert!(copy(&there, &other, true, CopyOptions::default()));
    assert!(list(&source, base.to_str().unwrap()).is_empty());
    // At the end of what is there.
    let append = transfer(
        &network,
        here,
        &all,
        other.clone(),
        false,
        CopyOptions::default(),
    );
    assert!(
        run_with(append, |q| match q.kind {
            QuestionKind::FileExists { .. } => Choice::Append,
            _ => q.choices[0],
        })
        .unwrap()
    );
    let back = tempfile::tempdir().unwrap();
    let to = Place::Local(back.path().to_owned());
    assert!(copy(&other, &to, true, CopyOptions::default()));
    for name in names {
        let text = fs::read_to_string(back.path().join(name)).unwrap();
        assert_eq!(text, format!("{name}{name}"));
    }
    assert!(fs::read(back.path().join("d/big")).unwrap() == [big(), big()].concat());
    assert!(list(&source, "/other").is_empty());
}
