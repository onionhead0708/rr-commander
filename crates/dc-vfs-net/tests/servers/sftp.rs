// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A small SFTP server on a local directory. Password `secret`.

use std::{
    collections::HashMap,
    fs, io,
    os::unix::{
        ffi::{OsStrExt as _, OsStringExt as _},
        fs::{FileExt as _, MetadataExt as _, PermissionsExt as _},
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, UNIX_EPOCH},
};

use russh::{
    Channel, ChannelId,
    keys::{PrivateKey, ssh_key::private::Ed25519Keypair},
    server::{self, Auth, Msg, Session},
};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, SftpHandle, SftpString, Status,
    StatusCode,
};
use tokio::io::AsyncReadExt as _;

/// What the tests can change while it runs.
#[derive(Default)]
pub struct Knobs {
    /// Listings never answer again after the first batch.
    pub stall_listing: AtomicBool,
    /// Reads return at most this many bytes (0: no limit).
    pub max_read: AtomicUsize,
    /// Connections made.
    pub connections: AtomicUsize,
    /// Reads left before the connection drops (0: never).
    pub reads_left: AtomicUsize,
    /// Commands find an `ls` that knows nothing of GNU's options.
    pub plain_ls: AtomicBool,
}

/// Starts the server in `runtime`; returns its port.
pub fn start(
    runtime: &tokio::runtime::Runtime,
    root: &Path,
    seed: u8,
    port: u16,
) -> (u16, Arc<Knobs>) {
    let knobs = Arc::new(Knobs::default());
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind(("127.0.0.1", port)))
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = Arc::new(server::Config {
        auth_rejection_time: Duration::from_millis(10),
        nodelay: true,
        auth_rejection_time_initial: Some(Duration::ZERO),
        keys: vec![PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]))],
        ..Default::default()
    });
    let (root, shared) = (root.to_owned(), knobs.clone());
    runtime.spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            shared.connections.fetch_add(1, Ordering::SeqCst);
            let ssh = Ssh {
                root: root.clone(),
                knobs: shared.clone(),
                channel: None,
            };
            let config = config.clone();
            tokio::spawn(async move {
                if let Ok(session) = server::run_stream(config, stream, ssh).await {
                    let _ = session.await;
                }
            });
        }
    });
    (port, knobs)
}

struct Ssh {
    root: PathBuf,
    knobs: Arc<Knobs>,
    channel: Option<Channel<Msg>>,
}

impl server::Handler for Ssh {
    type Error = russh::Error;

    async fn auth_password(&mut self, _: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if password == "secret" {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channel = Some(channel);
        reply.accept().await;
        Ok(())
    }

    /// Runs a command of the `scp` protocol in a shell. Its paths are quoted
    /// twice; the server's root is put in front of them.
    async fn exec_request(
        &mut self,
        id: ChannelId,
        command: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(id)?;
        let root = self.root.to_str().unwrap().to_owned();
        let command = String::from_utf8(command.to_vec()).unwrap();
        let command = command.replace("'\\''/", &format!("'\\''{root}/"));
        let mut path = std::env::var("PATH").unwrap();
        if self.knobs.plain_ls.load(Ordering::SeqCst) {
            let bin = self.root.join("bin");
            fs::create_dir_all(&bin).unwrap();
            let ls = "#!/bin/sh\ncase \"$*\" in *time-style*) exit 1;; esac\nexec /bin/ls \"$@\"\n";
            // Whole at once: another command may be about to run it.
            fs::write(bin.join("new"), ls).unwrap();
            fs::set_permissions(bin.join("new"), fs::Permissions::from_mode(0o755)).unwrap();
            fs::rename(bin.join("new"), bin.join("ls")).unwrap();
            path = format!("{}:{path}", bin.display());
        }
        let mut child = tokio::process::Command::new("sh")
            .args(["-c", &command])
            .env("PATH", path)
            .env("TZ", "UTC")
            .current_dir(self.root.join("home"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (mut read, write) = self.channel.take().unwrap().split();
        tokio::spawn(async move {
            let mut stdin = child.stdin.take().unwrap();
            let input = tokio::spawn(async move {
                let _ = tokio::io::copy(&mut read.make_reader(), &mut stdin).await;
            });
            let mut stdout = child.stdout.take().unwrap();
            if command.contains("home:") {
                let mut text = String::new();
                stdout.read_to_string(&mut text).await.unwrap();
                let real = fs::canonicalize(&root).unwrap();
                let text = text.replace(real.to_str().unwrap(), "").replace(&root, "");
                let _ = write.data(text.as_bytes()).await;
            } else {
                let mut block = vec![0; 32 * 1024];
                loop {
                    let len = stdout.read(&mut block).await.unwrap();
                    if len == 0 {
                        break;
                    }
                    if write.data(&block[..len]).await.is_err() {
                        return;
                    }
                }
            }
            let mut errors = Vec::new();
            let _ = child.stderr.take().unwrap().read_to_end(&mut errors).await;
            let _ = write.extended_data(1, &errors[..]).await;
            let status = child.wait().await.unwrap();
            let _ = write.exit_status(status.code().unwrap_or(255) as u32).await;
            let _ = write.eof().await;
            let _ = write.close().await;
            input.abort();
        });
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        id: ChannelId,
        _: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(id)?;
        let files = Files {
            root: self.root.clone(),
            knobs: self.knobs.clone(),
            next: 0,
            dirs: HashMap::new(),
            files: HashMap::new(),
        };
        let stream = self.channel.take().unwrap().into_stream();
        russh_sftp::server::run(stream, files).await;
        Ok(())
    }
}

struct Files {
    root: PathBuf,
    knobs: Arc<Knobs>,
    next: u32,
    dirs: HashMap<Vec<u8>, Vec<File>>,
    files: HashMap<Vec<u8>, fs::File>,
}

fn status(err: io::Error) -> StatusCode {
    match err.kind() {
        io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

fn attributes(m: &fs::Metadata) -> FileAttributes {
    FileAttributes {
        size: Some(m.len()),
        uid: Some(m.uid()),
        gid: Some(m.gid()),
        permissions: Some(m.mode()),
        atime: Some(m.atime() as u32),
        mtime: Some(m.mtime() as u32),
        ..FileAttributes::empty()
    }
}

impl Files {
    fn path(&self, path: &SftpString) -> PathBuf {
        let path = Path::new(std::ffi::OsStr::from_bytes(path.as_bytes()));
        self.root.join(path.strip_prefix("/").unwrap_or(path))
    }

    fn handle(&mut self) -> Vec<u8> {
        self.next += 1;
        self.next.to_string().into_bytes()
    }

    fn ok(id: u32) -> Status {
        Status {
            id,
            status_code: StatusCode::Ok,
            error_message: "Ok".into(),
            language_tag: "en".into(),
        }
    }
}

impl russh_sftp::server::Handler for Files {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn open(
        &mut self,
        id: u32,
        name: SftpString,
        flags: OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let file = fs::OpenOptions::new()
            .read(flags.contains(OpenFlags::READ))
            .write(flags.contains(OpenFlags::WRITE))
            .create(flags.contains(OpenFlags::CREATE))
            .truncate(flags.contains(OpenFlags::TRUNCATE))
            .open(self.path(&name))
            .map_err(status)?;
        let handle = self.handle();
        self.files.insert(handle.clone(), file);
        Ok(Handle {
            id,
            handle: handle.into(),
        })
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, Self::Error> {
        self.files.remove(handle.as_bytes());
        self.dirs.remove(handle.as_bytes());
        Ok(Self::ok(id))
    }

    async fn read(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        match self.knobs.reads_left.load(Ordering::SeqCst) {
            0 => {}
            // The line goes dead: nothing is ever answered again.
            1 => {
                self.knobs.reads_left.store(0, Ordering::SeqCst);
                panic!("test: the server dies");
            }
            n => self.knobs.reads_left.store(n - 1, Ordering::SeqCst),
        }
        let mut len = len as usize;
        let max = self.knobs.max_read.load(Ordering::SeqCst);
        if max > 0 {
            len = len.min(max);
        }
        let mut data = vec![0; len];
        let n = self.files[handle.as_bytes()]
            .read_at(&mut data, offset)
            .map_err(status)?;
        if n == 0 {
            return Err(StatusCode::Eof);
        }
        data.truncate(n);
        Ok(Data { id, data })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        self.files[handle.as_bytes()]
            .write_all_at(&data, offset)
            .map_err(status)?;
        Ok(Self::ok(id))
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        let m = fs::symlink_metadata(self.path(&path)).map_err(status)?;
        Ok(Attrs {
            id,
            attrs: attributes(&m),
        })
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        let m = fs::metadata(self.path(&path)).map_err(status)?;
        Ok(Attrs {
            id,
            attrs: attributes(&m),
        })
    }

    async fn setstat(
        &mut self,
        id: u32,
        path: SftpString,
        attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        let path = self.path(&path);
        if let Some(secs) = attrs.mtime {
            fs::File::open(&path)
                .and_then(|f| f.set_modified(UNIX_EPOCH + Duration::from_secs(secs.into())))
                .map_err(status)?;
        }
        if let Some(mode) = attrs.permissions {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).map_err(status)?;
        }
        Ok(Self::ok(id))
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Result<Handle, Self::Error> {
        let mut files = vec![File::dummy("."), File::dummy("..")];
        for entry in fs::read_dir(self.path(&path)).map_err(status)? {
            let entry = entry.map_err(status)?;
            files.push(File {
                filename: entry.file_name().into_vec().into(),
                longname: String::new(),
                attrs: attributes(&entry.metadata().map_err(status)?),
            });
        }
        let handle = self.handle();
        self.dirs.insert(handle.clone(), files);
        Ok(Handle {
            id,
            handle: handle.into(),
        })
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, Self::Error> {
        let files = self.dirs.get_mut(handle.as_bytes()).unwrap();
        if files.is_empty() {
            return Err(StatusCode::Eof);
        }
        if self.knobs.stall_listing.load(Ordering::SeqCst) && files[0].filename != *"." {
            std::future::pending::<()>().await;
        }
        let rest = files.split_off(files.len().min(3));
        let files = std::mem::replace(files, rest);
        Ok(Name { id, files })
    }

    async fn remove(&mut self, id: u32, path: SftpString) -> Result<Status, Self::Error> {
        fs::remove_file(self.path(&path)).map_err(status)?;
        Ok(Self::ok(id))
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: SftpString,
        _: FileAttributes,
    ) -> Result<Status, Self::Error> {
        fs::create_dir(self.path(&path)).map_err(status)?;
        Ok(Self::ok(id))
    }

    async fn rmdir(&mut self, id: u32, path: SftpString) -> Result<Status, Self::Error> {
        fs::remove_dir(self.path(&path)).map_err(status)?;
        Ok(Self::ok(id))
    }

    async fn realpath(&mut self, id: u32, _: SftpString) -> Result<Name, Self::Error> {
        Ok(Name {
            id,
            files: vec![File::dummy("/home")],
        })
    }

    async fn rename(
        &mut self,
        id: u32,
        from: SftpString,
        to: SftpString,
    ) -> Result<Status, Self::Error> {
        let to = self.path(&to);
        // As the protocol says; OpenSSH does the same.
        if fs::symlink_metadata(&to).is_ok() {
            return Err(StatusCode::Failure);
        }
        fs::rename(self.path(&from), to).map_err(status)?;
        Ok(Self::ok(id))
    }

    async fn readlink(&mut self, id: u32, path: SftpString) -> Result<Name, Self::Error> {
        let target = fs::read_link(self.path(&path)).map_err(status)?;
        Ok(Name {
            id,
            files: vec![File::dummy(target.into_os_string().into_vec())],
        })
    }

    /// With the arguments the way OpenSSH takes them.
    async fn symlink(
        &mut self,
        id: u32,
        target: SftpString,
        link: SftpString,
    ) -> Result<Status, Self::Error> {
        let target = std::ffi::OsStr::from_bytes(target.as_bytes());
        std::os::unix::fs::symlink(target, self.path(&link)).map_err(status)?;
        Ok(Self::ok(id))
    }
}
