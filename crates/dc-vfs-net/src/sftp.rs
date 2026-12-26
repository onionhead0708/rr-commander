// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! SFTP over SSH (upstream `sftp/sftpsend.pas`, `sftp/scpsend.pas`).

use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use dc_core::{Control, EntryKind, FileEntry};
use futures::{StreamExt as _, future::BoxFuture, stream::FuturesOrdered};
use russh::{
    client::{self, AuthResult, KeyboardInteractiveAuthResponse},
    keys::{self, HashAlg, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate, agent},
};
use russh_sftp::{
    client::{Config as SftpConfig, RawSftpSession, error::Error as SftpError},
    protocol::{FileAttributes, OpenFlags, SftpHandle, StatusCode},
};

use crate::{
    prompt::{Prompt, Prompter, Reply},
    proxy::Tunnel,
    runtime::{COMMAND, CONNECT, block, cancelled},
    server::{Profile, Server, is_plain_name, os_string, path_bytes},
};

/// Bytes per read or write request; what every server accepts.
const CHUNK: usize = 32 * 1024;
/// Requests on their way at once, so a slow line is still used fully.
const IN_FLIGHT: usize = 32;
/// Wrong passwords before giving up, as `ssh`.
const PASSWORD_TRIES: u32 = 3;
/// Agent keys offered; servers hang up after a few wrong ones.
const AGENT_KEYS: usize = 5;

fn other(err: impl std::fmt::Display) -> io::Error {
    io::Error::other(err.to_string())
}

pub(crate) fn lost(err: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        format!("connection lost: {err}"),
    )
}

pub(crate) fn ssh_error(err: russh::Error) -> io::Error {
    match err {
        russh::Error::IO(err) => err,
        russh::Error::Disconnect | russh::Error::HUP | russh::Error::SendError => lost(err),
        err => other(err),
    }
}

fn sftp_error(err: SftpError) -> io::Error {
    match err {
        SftpError::Status(status) => {
            let kind = match status.status_code {
                StatusCode::NoSuchFile => io::ErrorKind::NotFound,
                StatusCode::PermissionDenied => io::ErrorKind::PermissionDenied,
                StatusCode::OpUnsupported => io::ErrorKind::Unsupported,
                StatusCode::NoConnection | StatusCode::ConnectionLost => {
                    io::ErrorKind::ConnectionAborted
                }
                _ => io::ErrorKind::Other,
            };
            let text = if status.error_message.is_empty() {
                status.status_code.to_string()
            } else {
                status.error_message
            };
            io::Error::new(kind, text)
        }
        SftpError::Timeout => io::Error::new(io::ErrorKind::TimedOut, "the server did not answer"),
        SftpError::Limited(text) => other(text),
        err => lost(err),
    }
}

fn is_eof(err: &SftpError) -> bool {
    matches!(err, SftpError::Status(s) if s.status_code == StatusCode::Eof)
}

/// What [`Client`] found out about the server's key.
#[derive(Debug)]
enum HostKey {
    /// Never seen.
    Unknown(PublicKey),
    /// `known_hosts` has another one.
    Changed(PublicKey),
    /// `known_hosts` cannot be read.
    Unreadable(String),
}

/// Checks the host key; everything else has good defaults.
pub(crate) struct Client {
    server: Server,
    known_hosts: Option<PathBuf>,
    /// The key the user accepted for this attempt.
    accepted: Option<PublicKey>,
    verdict: Arc<Mutex<Option<HostKey>>>,
}

impl client::Handler for Client {
    type Error = russh::Error;

    /// Refuses keys that are not known yet; [`connect`] then asks the user
    /// (without keeping the server waiting) and connects again.
    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else {
            // Never offered by us.
            return Ok(false);
        };
        if self
            .accepted
            .as_ref()
            .is_some_and(|accepted| accepted.key_data() == key.key_data())
        {
            return Ok(true);
        }
        let known = match &self.known_hosts {
            Some(path) => {
                keys::known_hosts::known_host_keys_path(&self.server.host, self.server.port, path)
            }
            None => Ok(Vec::new()),
        };
        let verdict = match known {
            Ok(known) if known.iter().any(|(_, k)| k.key_data() == key.key_data()) => {
                return Ok(true);
            }
            Ok(known) if known.is_empty() => HostKey::Unknown(key.clone()),
            Ok(_) => HostKey::Changed(key.clone()),
            Err(err) => HostKey::Unreadable(err.to_string()),
        };
        *self.verdict.lock().unwrap_or_else(|e| e.into_inner()) = Some(verdict);
        Ok(false)
    }
}

/// What connecting needs besides the server.
pub(crate) struct Login<'a> {
    pub profile: &'a Profile,
    pub prompter: &'a dyn Prompter,
    pub control: &'a Control,
    /// `known_hosts`; `None` remembers nothing.
    pub known_hosts: Option<&'a Path>,
    /// Where `id_ed25519` and the like are.
    pub ssh_dir: Option<&'a Path>,
    /// The password that worked last time; the new one after a login.
    pub password: Option<String>,
    /// The proxy to go through.
    pub tunnel: Option<Tunnel>,
}

/// An open SFTP session. Requests are independent, so panels and operations
/// share it.
pub(crate) struct Sftp {
    handle: client::Handle<Client>,
    raw: Arc<RawSftpSession>,
    home: PathBuf,
}

/// Connects and logs in.
pub(crate) fn connect(server: &Server, login: &mut Login) -> io::Result<Sftp> {
    let handle = log_in(server, login)?;
    start_sftp(handle, login.control)
}

/// An SSH connection with the user logged in.
pub(crate) fn log_in(server: &Server, login: &mut Login) -> io::Result<client::Handle<Client>> {
    let mut accepted = None;
    // Once for an unknown host key, once when the server hung up while the
    // user typed the password.
    let mut asked_key = false;
    let mut typed_again = false;
    loop {
        let mut handle = match open(server, login, accepted.clone()) {
            Ok(handle) => handle,
            Err(OpenError::Io(err)) => return Err(err),
            Err(OpenError::Key(verdict)) => {
                if asked_key {
                    return Err(other("the server keeps changing its host key"));
                }
                asked_key = true;
                accepted = Some(ask_host_key(server, login, *verdict)?);
                continue;
            }
        };
        let had_password = login.password.clone();
        match authenticate(&mut handle, server, login) {
            Ok(()) => {}
            Err(err)
                if err.kind() == io::ErrorKind::ConnectionAborted
                    && login.password != had_password
                    && !typed_again =>
            {
                typed_again = true;
                continue;
            }
            Err(err) => return Err(err),
        }
        return Ok(handle);
    }
}

enum OpenError {
    Io(io::Error),
    Key(Box<HostKey>),
}

/// The TCP connection and the key exchange.
fn open(
    server: &Server,
    login: &Login,
    accepted: Option<PublicKey>,
) -> Result<client::Handle<Client>, OpenError> {
    let verdict = Arc::new(Mutex::new(None));
    let mut config = client::Config {
        // Finds out about a dead line even when nobody uses it.
        keepalive_interval: Some(Duration::from_secs(20)),
        keepalive_max: 3,
        nodelay: true,
        ..Default::default()
    };
    // Ask for a key of a type we know, or a known host looks changed.
    if let Some(path) = login.known_hosts
        && let Ok(known) = keys::known_hosts::known_host_keys_path(&server.host, server.port, path)
    {
        let mut order = config.preferred.key.to_vec();
        order.sort_by_key(|alg| {
            !known.iter().any(|(_, key)| {
                let known = key.algorithm();
                known == *alg || (known.is_rsa() && alg.clone().is_rsa())
            })
        });
        config.preferred.key = order.into();
    }
    let client = Client {
        server: server.clone(),
        known_hosts: login.known_hosts.map(Path::to_owned),
        accepted,
        verdict: verdict.clone(),
    };
    let result = block(login.control, CONNECT * 2, async {
        let stream = tcp_connect(&server.host, server.port, login.tunnel.as_ref()).await?;
        client::connect_stream(Arc::new(config), stream, client)
            .await
            .map_err(ssh_error)
    });
    match (
        result,
        verdict.lock().unwrap_or_else(|e| e.into_inner()).take(),
    ) {
        (Ok(handle), _) => Ok(handle),
        (Err(err), _) if crate::runtime::is_cancelled(&err) => Err(OpenError::Io(err)),
        (Err(_), Some(verdict)) => Err(OpenError::Key(Box::new(verdict))),
        (Err(err), None) => Err(OpenError::Io(err)),
    }
}

/// Connects to `host`, through `tunnel` if there is one.
pub(crate) async fn tcp_connect(
    host: &str,
    port: u16,
    tunnel: Option<&Tunnel>,
) -> io::Result<tokio::net::TcpStream> {
    let Some(tunnel) = tunnel else {
        return dial(host, port).await;
    };
    let mut stream = dial(&tunnel.proxy.host, tunnel.proxy.port)
        .await
        .map_err(|err| io::Error::new(err.kind(), format!("proxy: {err}")))?;
    tokio::time::timeout(CONNECT, tunnel.open(&mut stream, host, port))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the proxy does not answer"))??;
    Ok(stream)
}

/// Connects to the first address that answers.
async fn dial(name: &str, port: u16) -> io::Result<tokio::net::TcpStream> {
    let mut last = None;
    let host = (name, port);
    let addresses = tokio::time::timeout(CONNECT, tokio::net::lookup_host(host))
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                format!("looking up {name} took too long"),
            )
        })??;
    for address in addresses {
        let connect = tokio::net::TcpStream::connect(address);
        match tokio::time::timeout(CONNECT, connect).await {
            Ok(Ok(stream)) => {
                stream.set_nodelay(true)?;
                return Ok(stream);
            }
            Ok(Err(err)) => last = Some(err),
            Err(_) => {
                last = Some(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("{address} does not answer"),
                ));
            }
        }
    }
    Err(last.unwrap_or_else(|| other(format!("{name}: no address found"))))
}

/// Asks about an unknown host key; a changed one is always refused, as
/// `ssh` does.
fn ask_host_key(server: &Server, login: &Login, verdict: HostKey) -> io::Result<PublicKey> {
    let key = match verdict {
        HostKey::Unknown(key) => key,
        HostKey::Changed(key) => {
            let file = login
                .known_hosts
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "THE HOST KEY HAS CHANGED. Someone may be intercepting the connection, or \
                     the server was set up again. The new key is {} {}. If that is right, remove \
                     the old one from {file} (ssh-keygen -R \"{}\")",
                    key.algorithm(),
                    key.fingerprint(HashAlg::Sha256),
                    known_hosts_name(server),
                ),
            ));
        }
        HostKey::Unreadable(err) => return Err(other(format!("known_hosts: {err}"))),
    };
    let reply = login.prompter.ask(
        Prompt::UnknownHost {
            server: server.clone(),
            key_type: key.algorithm().to_string(),
            fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
        },
        login.control,
    );
    match reply {
        Reply::Once => {}
        Reply::Always => {
            if let Some(path) = login.known_hosts
                && let Err(err) =
                    keys::known_hosts::learn_known_hosts_path(&server.host, server.port, &key, path)
            {
                tracing::warn!(path = %path.display(), "host key not saved: {err}");
            }
        }
        _ => return Err(cancelled()),
    }
    Ok(key)
}

/// The host as `known_hosts` writes it.
fn known_hosts_name(server: &Server) -> String {
    if server.port == 22 {
        server.host.clone()
    } else {
        format!("[{}]:{}", server.host, server.port)
    }
}

/// Tries the agent, the key files, then passwords, as `ssh`.
fn authenticate(
    handle: &mut client::Handle<Client>,
    server: &Server,
    login: &mut Login,
) -> io::Result<()> {
    let user = &server.user;
    let control = login.control;
    let first = block(control, COMMAND, async {
        handle.authenticate_none(user).await.map_err(ssh_error)
    })?;
    let mut methods = match first {
        AuthResult::Success => return Ok(()),
        AuthResult::Failure {
            remaining_methods, ..
        } => remaining_methods,
    };
    let offers = |methods: &russh::MethodSet, kind| methods.contains(&kind);

    if offers(&methods, russh::MethodKind::PublicKey) {
        let hash = block(control, COMMAND, async {
            handle.best_supported_rsa_hash().await.map_err(ssh_error)
        })?
        .flatten();
        if login.profile.use_agent && with_agent(handle, user, hash, control)? {
            return Ok(());
        }
        for key in private_keys(server, login)? {
            let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
            let result = block(control, COMMAND, async {
                handle
                    .authenticate_publickey(user, key)
                    .await
                    .map_err(ssh_error)
            })?;
            match result {
                AuthResult::Success => return Ok(()),
                AuthResult::Failure {
                    remaining_methods, ..
                } => methods = remaining_methods,
            }
        }
    }

    let interactive = offers(&methods, russh::MethodKind::KeyboardInteractive);
    if offers(&methods, russh::MethodKind::Password) {
        let mut attempt = 0;
        let mut saved = login.password.take();
        while attempt < PASSWORD_TRIES {
            let password = match saved.take() {
                Some(password) => password,
                None => ask_secret(server, login, "Password", true, attempt)?,
            };
            login.password = Some(password.clone());
            let result = block(control, COMMAND, async {
                handle
                    .authenticate_password(user, password)
                    .await
                    .map_err(ssh_error)
            })?;
            match result {
                AuthResult::Success => return Ok(()),
                // Right password, but a second factor is wanted.
                AuthResult::Failure {
                    partial_success: true,
                    ..
                } if interactive => break,
                AuthResult::Failure { .. } => {}
            }
            login.password = None;
            attempt += 1;
        }
        if attempt == PASSWORD_TRIES {
            return Err(denied(server));
        }
    }
    if interactive {
        return keyboard_interactive(handle, server, login);
    }
    Err(denied(server))
}

fn denied(server: &Server) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{}: the server refused the login", server.user),
    )
}

fn ask_secret(
    server: &Server,
    login: &Login,
    what: &str,
    is_password: bool,
    attempt: u32,
) -> io::Result<String> {
    let prompt = Prompt::Secret {
        server: server.clone(),
        what: what.to_owned(),
        is_password,
        attempt,
    };
    match login.prompter.ask(prompt, login.control) {
        Reply::Secret(secret) => Ok(secret),
        _ => Err(cancelled()),
    }
}

/// Offers the agent's keys. No agent is not an error.
fn with_agent(
    handle: &mut client::Handle<Client>,
    user: &str,
    hash: Option<HashAlg>,
    control: &Control,
) -> io::Result<bool> {
    let result = block(control, COMMAND, async {
        #[cfg(unix)]
        let agent = agent::client::AgentClient::connect_env().await;
        // The agent that comes with Windows.
        #[cfg(windows)]
        let agent =
            agent::client::AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await;
        let Ok(mut agent) = agent else {
            return Ok(false);
        };
        let identities = agent.request_identities().await.map_err(other)?;
        for identity in identities.into_iter().take(AGENT_KEYS) {
            let agent::AgentIdentity::PublicKey { key, .. } = identity else {
                continue;
            };
            let hash = key.algorithm().is_rsa().then_some(hash).flatten();
            match handle
                .authenticate_publickey_with(user, key, hash, &mut agent)
                .await
            {
                Ok(result) if result.success() => return Ok(true),
                Ok(_) => {}
                Err(err) => tracing::debug!("ssh agent: {err}"),
            }
        }
        Ok(false)
    });
    match result {
        Err(err) if crate::runtime::is_cancelled(&err) => Err(err),
        Err(err) => {
            tracing::debug!("ssh agent: {err}");
            Ok(false)
        }
        ok => ok,
    }
}

/// The profile's key, asking for its passphrase; else the usual files that
/// need none (encrypted ones belong in the agent or the profile).
fn private_keys(server: &Server, login: &Login) -> io::Result<Vec<keys::PrivateKey>> {
    if let Some(path) = &login.profile.private_key {
        let failed = |err| other(format!("{}: {err}", path.display()));
        let mut attempt = 0;
        let mut secret = None;
        loop {
            match keys::load_secret_key(path, secret.as_deref()) {
                Ok(key) => return Ok(vec![key]),
                Err(keys::Error::KeyIsEncrypted) => {}
                Err(err) if secret.is_none() || attempt >= PASSWORD_TRIES => {
                    return Err(failed(err));
                }
                Err(_) => {}
            }
            let what = format!("Passphrase for {}", path.display());
            secret = Some(ask_secret(server, login, &what, false, attempt)?);
            attempt += 1;
        }
    }
    let Some(dir) = login.ssh_dir else {
        return Ok(Vec::new());
    };
    Ok(["id_ed25519", "id_ecdsa", "id_rsa"]
        .iter()
        .filter_map(|name| keys::load_secret_key(dir.join(name), None).ok())
        .collect())
}

/// Whatever the server asks, e.g. a one-time code after the password.
fn keyboard_interactive(
    handle: &mut client::Handle<Client>,
    server: &Server,
    login: &mut Login,
) -> io::Result<()> {
    let control = login.control;
    for attempt in 0..PASSWORD_TRIES {
        let mut response = block(control, COMMAND, async {
            handle
                .authenticate_keyboard_interactive_start(&server.user, None::<String>)
                .await
                .map_err(ssh_error)
        })?;
        loop {
            let prompts = match response {
                KeyboardInteractiveAuthResponse::Success => return Ok(()),
                KeyboardInteractiveAuthResponse::Failure { .. } => break,
                KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => prompts,
            };
            let mut answers = Vec::with_capacity(prompts.len());
            for prompt in prompts {
                let what = prompt.prompt.trim().trim_end_matches(':').to_owned();
                let is_password = what.to_ascii_lowercase().contains("password");
                let saved = is_password.then(|| login.password.take()).flatten();
                let answer = match saved {
                    Some(password) => password,
                    None => ask_secret(server, login, &what, is_password, attempt)?,
                };
                if is_password {
                    login.password = Some(answer.clone());
                }
                answers.push(answer);
            }
            response = block(control, COMMAND, async {
                handle
                    .authenticate_keyboard_interactive_respond(answers)
                    .await
                    .map_err(ssh_error)
            })?;
        }
        login.password = None;
    }
    Err(denied(server))
}

fn start_sftp(handle: client::Handle<Client>, control: &Control) -> io::Result<Sftp> {
    block(control, COMMAND, async {
        let channel = handle.channel_open_session().await.map_err(ssh_error)?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(ssh_error)?;
        let config = SftpConfig {
            request_timeout_secs: COMMAND.as_secs(),
            ..SftpConfig::default()
        };
        let raw = RawSftpSession::new_with_config(channel.into_stream(), config);
        raw.init()
            .await
            .map_err(|err| other(format!("the server has no SFTP: {err}")))?;
        let home = match raw.realpath(".").await {
            Ok(name) => name.files.into_iter().next().map(|f| f.filename),
            Err(_) => None,
        };
        let home = home
            .map(|name| PathBuf::from(os_string(name.into_bytes())))
            .filter(|path| path.has_root())
            .unwrap_or_else(|| PathBuf::from("/"));
        Ok(Sftp {
            handle,
            raw: Arc::new(raw),
            home,
        })
    })
}

fn kind_of(mode: u32) -> EntryKind {
    match mode & 0o170_000 {
        0o040_000 => EntryKind::Dir,
        0o120_000 => EntryKind::Symlink {
            target: PathBuf::new(),
            target_is_dir: None,
        },
        // Some servers send no type bits.
        0o100_000 | 0 => EntryKind::File,
        _ => EntryKind::Special,
    }
}

fn time(secs: Option<u32>) -> Option<SystemTime> {
    secs.map(|s| UNIX_EPOCH + Duration::from_secs(s.into()))
}

fn entry(name: std::ffi::OsString, attrs: &FileAttributes) -> FileEntry {
    let kind = kind_of(attrs.permissions.unwrap_or(0));
    FileEntry {
        name,
        size: if kind == EntryKind::Dir {
            0
        } else {
            attrs.size.unwrap_or(0)
        },
        kind,
        modified: time(attrs.mtime),
        accessed: time(attrs.atime),
        created: None,
        mode: attrs.permissions,
        uid: attrs.uid,
        gid: attrs.gid,
        attributes: None,
    }
}

/// A directory being read.
pub(crate) struct SftpDir {
    path: PathBuf,
    handle: SftpHandle,
}

/// Offset and length of a request, and what came back.
type ReadReply = (u64, usize, Result<Vec<u8>, SftpError>);

/// A file being downloaded.
pub(crate) struct SftpReader {
    handle: SftpHandle,
    reads: FuturesOrdered<BoxFuture<'static, ReadReply>>,
    /// Where the next request starts.
    next: u64,
    chunk: usize,
    done: bool,
}

impl SftpReader {
    /// From the byte `at` on; before the first read.
    pub fn starting_at(mut self, at: u64) -> Self {
        self.next = at;
        self
    }
}

/// A file being uploaded.
pub(crate) struct SftpWriter {
    handle: SftpHandle,
    writes: FuturesOrdered<BoxFuture<'static, Result<(), SftpError>>>,
    offset: u64,
}

impl Sftp {
    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn is_closed(&self) -> bool {
        self.handle.is_closed()
    }

    pub async fn open_dir(&self, path: &Path) -> io::Result<SftpDir> {
        let handle = self
            .raw
            .opendir(path_bytes(path))
            .await
            .map_err(sftp_error)?;
        Ok(SftpDir {
            path: path.to_owned(),
            handle: handle.handle,
        })
    }

    /// The next entries; `None` at the end. Links are looked up, all of a
    /// batch at once.
    pub async fn read_dir(&self, dir: &SftpDir) -> io::Result<Option<Vec<FileEntry>>> {
        let names = match self.raw.readdir(dir.handle.clone()).await {
            Ok(names) => names.files,
            Err(err) if is_eof(&err) => return Ok(None),
            Err(err) => return Err(sftp_error(err)),
        };
        let entries = names.into_iter().filter_map(|file| {
            let name = os_string(file.filename.into_bytes());
            if name == "." || name == ".." {
                return None;
            }
            if !is_plain_name(&name) {
                tracing::warn!(?name, "entry with an unsafe name left out");
                return None;
            }
            Some(entry(name, &file.attrs))
        });
        Ok(Some(
            futures::stream::iter(entries)
                .map(|entry| self.look_up_link(&dir.path, entry))
                .buffered(IN_FLIGHT)
                .collect()
                .await,
        ))
    }

    async fn look_up_link(&self, dir: &Path, mut entry: FileEntry) -> FileEntry {
        if let EntryKind::Symlink {
            target,
            target_is_dir,
        } = &mut entry.kind
        {
            let path = path_bytes(&dir.join(&entry.name));
            let (text, attrs) = tokio::join!(self.raw.readlink(path.clone()), self.raw.stat(path));
            if let Ok(name) = text
                && let Some(file) = name.files.into_iter().next()
            {
                *target = os_string(file.filename.into_bytes()).into();
            }
            *target_is_dir = attrs
                .ok()
                .map(|a| kind_of(a.attrs.permissions.unwrap_or(0)) == EntryKind::Dir);
        }
        entry
    }

    pub async fn close_dir(&self, dir: SftpDir) {
        let _ = self.raw.close(dir.handle).await;
    }

    /// The entry itself, not what a link points to.
    pub async fn stat(&self, path: &Path) -> io::Result<FileEntry> {
        let attrs = self.raw.lstat(path_bytes(path)).await.map_err(sftp_error)?;
        let entry = entry(
            path.file_name().unwrap_or_default().to_owned(),
            &attrs.attrs,
        );
        Ok(self
            .look_up_link(path.parent().unwrap_or(Path::new("/")), entry)
            .await)
    }

    pub async fn mkdir(&self, path: &Path) -> io::Result<()> {
        // The server's umask decides about the permissions.
        self.raw
            .mkdir(path_bytes(path), FileAttributes::empty())
            .await
            .map_err(sftp_error)?;
        Ok(())
    }

    pub async fn rmdir(&self, path: &Path) -> io::Result<()> {
        self.raw.rmdir(path_bytes(path)).await.map_err(sftp_error)?;
        Ok(())
    }

    pub async fn remove(&self, path: &Path) -> io::Result<()> {
        self.raw
            .remove(path_bytes(path))
            .await
            .map_err(sftp_error)?;
        Ok(())
    }

    pub async fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.raw
            .rename(path_bytes(from), path_bytes(to))
            .await
            .map_err(sftp_error)?;
        Ok(())
    }

    pub async fn symlink(&self, link: &Path, target: &Path) -> io::Result<()> {
        // OpenSSH takes the two the other way round than the draft says
        // (its PROTOCOL file, 4.1), and every other server follows it.
        self.raw
            .symlink(path_bytes(target), path_bytes(link))
            .await
            .map_err(sftp_error)?;
        Ok(())
    }

    pub async fn set_attributes(
        &self,
        path: &Path,
        modified: Option<SystemTime>,
        mode: Option<u32>,
    ) -> io::Result<()> {
        let secs = modified
            .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
            .and_then(|d| u32::try_from(d.as_secs()).ok());
        let attrs = FileAttributes {
            // The protocol only knows both times together.
            atime: secs,
            mtime: secs,
            permissions: mode.map(|m| m & 0o7777),
            ..FileAttributes::empty()
        };
        if attrs.is_empty() && secs.is_none() && mode.is_none() {
            return Ok(());
        }
        self.raw
            .setstat(path_bytes(path), attrs)
            .await
            .map_err(sftp_error)?;
        Ok(())
    }

    pub async fn open_read(&self, path: &Path) -> io::Result<SftpReader> {
        let handle = self
            .raw
            .open(path_bytes(path), OpenFlags::READ, FileAttributes::empty())
            .await
            .map_err(sftp_error)?;
        Ok(SftpReader {
            handle: handle.handle,
            reads: FuturesOrdered::new(),
            next: 0,
            chunk: CHUNK,
            done: false,
        })
    }

    /// The next block; empty at the end of the file.
    pub async fn read(&self, reader: &mut SftpReader) -> io::Result<Vec<u8>> {
        loop {
            while !reader.done && reader.reads.len() < IN_FLIGHT {
                let (raw, handle) = (self.raw.clone(), reader.handle.clone());
                let (offset, len) = (reader.next, reader.chunk);
                reader.reads.push_back(Box::pin(async move {
                    let data = raw.read(handle, offset, len as u32).await;
                    (offset, len, data.map(|d| d.data))
                }));
                reader.next += len as u64;
            }
            let Some((offset, len, data)) = reader.reads.next().await else {
                return Ok(Vec::new());
            };
            match data {
                Ok(data) if data.is_empty() => {}
                Ok(data) => {
                    if data.len() < len {
                        // A short answer: the end, or a server with a
                        // smaller limit. The later requests left a gap.
                        reader.reads = FuturesOrdered::new();
                        reader.next = offset + data.len() as u64;
                        reader.chunk = data.len().max(1024);
                    }
                    return Ok(data);
                }
                Err(err) if is_eof(&err) => {}
                Err(err) => return Err(sftp_error(err)),
            }
            reader.done = true;
            reader.reads = FuturesOrdered::new();
        }
    }

    pub async fn close_read(&self, reader: SftpReader) {
        let _ = self.raw.close(reader.handle).await;
    }

    /// Creates or empties `path`.
    pub async fn open_write(&self, path: &Path) -> io::Result<SftpWriter> {
        self.open_writer(path, OpenFlags::CREATE | OpenFlags::TRUNCATE, 0)
            .await
    }

    /// Writes from the byte `at` of the existing file on.
    pub async fn open_write_at(&self, path: &Path, at: u64) -> io::Result<SftpWriter> {
        self.open_writer(path, OpenFlags::empty(), at).await
    }

    async fn open_writer(
        &self,
        path: &Path,
        flags: OpenFlags,
        offset: u64,
    ) -> io::Result<SftpWriter> {
        let handle = self
            .raw
            .open(
                path_bytes(path),
                OpenFlags::WRITE | flags,
                FileAttributes::empty(),
            )
            .await
            .map_err(sftp_error)?;
        Ok(SftpWriter {
            handle: handle.handle,
            writes: FuturesOrdered::new(),
            offset,
        })
    }

    pub async fn write(&self, writer: &mut SftpWriter, data: &[u8]) -> io::Result<()> {
        for chunk in data.chunks(CHUNK) {
            while writer.writes.len() >= IN_FLIGHT {
                if let Some(result) = writer.writes.next().await {
                    result.map_err(sftp_error)?;
                }
            }
            let (raw, handle) = (self.raw.clone(), writer.handle.clone());
            let (offset, chunk) = (writer.offset, chunk.to_vec());
            writer.offset += chunk.len() as u64;
            writer.writes.push_back(Box::pin(async move {
                raw.write(handle, offset, chunk).await.map(|_| ())
            }));
        }
        Ok(())
    }

    /// Waits for the last blocks; only now the file is there.
    pub async fn finish_write(&self, mut writer: SftpWriter) -> io::Result<()> {
        let mut result = Ok(());
        while let Some(written) = writer.writes.next().await {
            if result.is_ok() {
                result = written.map_err(sftp_error);
            }
        }
        let closed = self.raw.close(writer.handle).await;
        result?;
        closed.map_err(sftp_error)?;
        Ok(())
    }
}
