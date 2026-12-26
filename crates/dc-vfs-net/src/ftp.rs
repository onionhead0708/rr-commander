// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! FTP, plain and over TLS (upstream `ftpadv.pas`). One connection does one
//! thing at a time; [`crate::network`] opens more when needed.

use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use dc_core::{EntryKind, FileEntry};
use suppaftp::{
    Encoding, FtpError, Mode, Status,
    list::ListParser,
    tokio::{AsyncRustlsConnector, AsyncRustlsFtpStream, AsyncRustlsStream, TransferStream},
    tokio_rustls::TlsConnector,
    types::FileType as TransferType,
};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};

use crate::{
    prompt::{Prompt, Reply},
    runtime::{COMMAND, CONNECT, block, cancelled, is_cancelled},
    server::{Protocol, Server, is_plain_name, os_string, path_bytes},
    sftp::{Login, tcp_connect},
    tls,
};

const PASSWORD_TRIES: u32 = 3;
/// A listing hands out this many entries at once.
const BATCH: usize = 200;
/// `LIST` does not say what a link points to; each look costs a round trip.
const MAX_LINK_LOOKS: usize = 50;
/// A longer line is not a listing.
const MAX_LINE: usize = 64 * 1024;

/// File names in an old server's character set.
#[derive(Debug)]
struct Charset(&'static encoding_rs::Encoding);

impl Encoding for Charset {
    fn decode(&self, bytes: &[u8]) -> String {
        self.0.decode_without_bom_handling(bytes).0.into_owned()
    }

    fn encode(&self, text: &str) -> io::Result<Vec<u8>> {
        match self.0.encode(text) {
            (bytes, _, false) => Ok(bytes.into_owned()),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{text}: the name cannot be written in {}", self.0.name()),
            )),
        }
    }
}

fn ftp_error(err: FtpError) -> io::Error {
    match err {
        FtpError::ConnectionError(err) => match err.kind() {
            io::ErrorKind::InvalidInput => err,
            io::ErrorKind::UnexpectedEof => {
                io::Error::new(io::ErrorKind::ConnectionAborted, "connection lost")
            }
            _ => err,
        },
        FtpError::UnexpectedResponse(response) => {
            let text = String::from_utf8_lossy(&response.body).trim().to_owned();
            let kind = match response.status {
                Status::NotAvailable => io::ErrorKind::ConnectionAborted,
                Status::NotLoggedIn | Status::InvalidCredentials => io::ErrorKind::PermissionDenied,
                Status::NotImplemented | Status::BadCommand => io::ErrorKind::Unsupported,
                Status::ExceededStorage | Status::RequestedActionNotTaken => {
                    io::ErrorKind::StorageFull
                }
                _ => io::ErrorKind::Other,
            };
            io::Error::new(kind, text)
        }
        err => io::Error::other(err.to_string()),
    }
}

/// An FTP connection.
pub(crate) struct Ftp {
    stream: AsyncRustlsFtpStream,
    home: PathBuf,
    mlst: bool,
    mfmt: bool,
    mdtm: bool,
    show_hidden: bool,
    /// Set while a data connection is open: if that goes wrong, the replies
    /// are out of step.
    busy: bool,
    used: Instant,
}

/// Connects and logs in. `accepted` are the certificates the user trusts;
/// new ones are added.
pub(crate) fn connect(
    server: &Server,
    login: &mut Login,
    accepted: &mut HashSet<String>,
) -> io::Result<Ftp> {
    if login.password.is_none() && server.user == "anonymous" {
        login.password = Some("anonymous@".into());
    }
    let mut attempt = 0;
    let mut asked_certificate = false;
    loop {
        let (mut stream, verdict) = match open(server, login, accepted) {
            Ok(opened) => opened,
            Err((err, Some(untrusted))) if !is_cancelled(&err) && !asked_certificate => {
                // Only asked once the failed handshake is over, so the
                // server is not kept waiting.
                asked_certificate = true;
                let reply = login.prompter.ask(
                    Prompt::BadCertificate {
                        server: server.clone(),
                        reason: untrusted.reason,
                        fingerprint: untrusted.fingerprint.clone(),
                    },
                    login.control,
                );
                match reply {
                    Reply::Once | Reply::Always => accepted.insert(untrusted.fingerprint),
                    _ => return Err(cancelled()),
                };
                continue;
            }
            Err((err, _)) => return Err(err),
        };
        drop(verdict);
        let password = match login.password.take() {
            Some(password) => password,
            None => match login.prompter.ask(
                Prompt::Secret {
                    server: server.clone(),
                    what: "Password".into(),
                    is_password: true,
                    attempt,
                },
                login.control,
            ) {
                Reply::Secret(secret) => secret,
                _ => return Err(cancelled()),
            },
        };
        let result = block(login.control, COMMAND, async {
            stream
                .login(server.user.as_str(), password.as_str())
                .await
                .map_err(ftp_error)
        });
        match result {
            Ok(()) => {
                login.password = Some(password);
                return set_up(stream, server, login);
            }
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                attempt += 1;
                if attempt >= PASSWORD_TRIES {
                    return Err(err);
                }
                tracing::debug!(%server, "login refused: {err}");
            }
            // The server may have hung up while the user typed: once more
            // with the same password.
            Err(err) if err.kind() == io::ErrorKind::ConnectionAborted && attempt == 0 => {
                attempt += 1;
                login.password = Some(password);
            }
            Err(err) => return Err(err),
        }
    }
}

type Opened = (AsyncRustlsFtpStream, tls::Verdict);

/// Everything before the login.
fn open(
    server: &Server,
    login: &Login,
    accepted: &HashSet<String>,
) -> Result<Opened, (io::Error, Option<tls::Untrusted>)> {
    let (config, verdict) = tls::client_config(accepted.clone()).map_err(|err| (err, None))?;
    let connector = || AsyncRustlsConnector::from(TlsConnector::from(config.clone()));
    let result = block(login.control, CONNECT * 2, async {
        let tcp = tcp_connect(&server.host, server.port, login.tunnel.as_ref()).await?;
        let stream = match server.protocol {
            Protocol::FtpsImplicit => {
                AsyncRustlsFtpStream::connect_secure_implicit_with_stream(
                    tcp,
                    connector(),
                    &server.host,
                )
                .await
            }
            Protocol::FtpTls => match AsyncRustlsFtpStream::connect_with_stream(tcp).await {
                Ok(stream) => stream.into_secure(connector(), &server.host).await,
                Err(err) => Err(err),
            },
            _ => AsyncRustlsFtpStream::connect_with_stream(tcp).await,
        };
        stream.map_err(ftp_error)
    });
    match result {
        Ok(stream) => Ok((through_proxy(stream, server, login), verdict)),
        Err(err) => {
            let untrusted = verdict.lock().unwrap_or_else(|e| e.into_inner()).take();
            Err((err, untrusted))
        }
    }
}

/// Sends the data connections through the proxy as well.
fn through_proxy(
    stream: AsyncRustlsFtpStream,
    server: &Server,
    login: &Login,
) -> AsyncRustlsFtpStream {
    let Some(tunnel) = login.tunnel.clone() else {
        return stream;
    };
    let host = server.host.clone();
    stream.passive_stream_builder(move |address| {
        let (tunnel, host) = (tunnel.clone(), host.clone());
        Box::pin(async move {
            // The address is that of the other end of the control
            // connection, which is the proxy; only the port is right.
            tcp_connect(&host, address.port(), Some(&tunnel))
                .await
                .map_err(FtpError::ConnectionError)
        })
    })
}

fn set_up(mut stream: AsyncRustlsFtpStream, server: &Server, login: &Login) -> io::Result<Ftp> {
    let profile = login.profile;
    let charset = match profile.encoding.as_str() {
        "" => None,
        label => Some(
            encoding_rs::Encoding::for_label(label.as_bytes())
                .ok_or_else(|| io::Error::other(format!("{label}: unknown encoding")))?,
        ),
    };
    if login.tunnel.is_some() && !profile.passive {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "through a proxy only passive mode works: switch it on",
        ));
    }
    let ipv6 = server.host.contains(':');
    block(login.control, COMMAND * 2, async {
        let features = stream.feat().await.unwrap_or_default();
        let has = |name: &str| features.keys().any(|key| key.eq_ignore_ascii_case(name));
        match charset {
            Some(charset) => stream.set_encoding(Charset(charset)).await,
            None if has("UTF8") => {
                // Servers that always use UTF-8 may refuse this.
                let _ = stream.opts("UTF8", Some("ON")).await;
            }
            None => {}
        }
        stream
            .transfer_type(TransferType::Binary)
            .await
            .map_err(ftp_error)?;
        for command in &profile.init_commands {
            stream
                .custom_command(command, &[Status::CommandOk, Status::RequestedFileActionOk])
                .await
                .map_err(ftp_error)?;
        }
        stream.set_mode(match (profile.passive, ipv6) {
            (false, _) => Mode::Active,
            (true, true) => Mode::ExtendedPassive,
            (true, false) => Mode::Passive,
        });
        // Servers behind a router announce their inner address; and data
        // connections should go nowhere else anyway.
        stream.set_passive_nat_workaround(true);
        let home = stream.pwd().await.unwrap_or_default();
        Ok(Ftp {
            home: Some(PathBuf::from(home))
                .filter(|path| path.has_root())
                .unwrap_or_else(|| "/".into()),
            mlst: has("MLST"),
            mfmt: has("MFMT"),
            mdtm: has("MDTM"),
            show_hidden: profile.show_hidden,
            busy: false,
            used: Instant::now(),
            stream,
        })
    })
}

/// A directory being read.
pub(crate) struct FtpDir {
    lines: BufReader<TransferStream<AsyncRustlsStream>>,
    machine: bool,
    charset: Option<&'static encoding_rs::Encoding>,
    /// All lines are read and the reply is in.
    done: bool,
}

pub(crate) type FtpReader = TransferStream<AsyncRustlsStream>;
pub(crate) type FtpWriter = TransferStream<AsyncRustlsStream>;

impl Ftp {
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Whether a transfer was left in the middle.
    pub fn is_busy(&self) -> bool {
        self.busy
    }

    /// How long nobody used it.
    pub fn idle(&self) -> Duration {
        self.used.elapsed()
    }

    pub fn touch(&mut self) {
        self.used = Instant::now();
    }

    pub async fn noop(&mut self) -> io::Result<()> {
        self.stream.noop().await.map_err(ftp_error)
    }

    /// A path as a command argument.
    fn arg(path: &Path) -> io::Result<String> {
        let text = String::from_utf8(path_bytes(path)).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "the name is not valid text; FTP cannot send it",
            )
        })?;
        if text.contains(['\r', '\n', '\0']) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "FTP cannot send names with line breaks",
            ));
        }
        Ok(text)
    }

    /// Goes there first: `LIST` with a path fails on many servers when the
    /// path has spaces, and an error for a missing folder is sure this way.
    pub async fn open_dir(
        &mut self,
        path: &Path,
        charset: Option<&'static encoding_rs::Encoding>,
    ) -> io::Result<FtpDir> {
        self.stream.cwd(Self::arg(path)?).await.map_err(ftp_error)?;
        let command = match (self.mlst, self.show_hidden) {
            (true, _) => "MLSD",
            (false, true) => "LIST -a",
            (false, false) => "LIST",
        };
        self.busy = true;
        let opened = self
            .stream
            .custom_data_command(command, &[Status::AboutToSend, Status::AlreadyOpen])
            .await;
        match opened {
            Ok((_, stream)) => Ok(FtpDir {
                lines: BufReader::new(stream),
                machine: self.mlst,
                charset,
                done: false,
            }),
            // Announced but not there.
            Err(FtpError::UnexpectedResponse(r))
                if self.mlst && matches!(r.status, Status::BadCommand | Status::NotImplemented) =>
            {
                self.mlst = false;
                Box::pin(self.open_dir(path, charset)).await
            }
            Err(err) => {
                // A refusal leaves the connection in order.
                self.busy = !matches!(err, FtpError::UnexpectedResponse(_));
                Err(ftp_error(err))
            }
        }
    }

    /// The next entries; `None` at the end.
    pub async fn read_dir(&mut self, dir: &mut FtpDir) -> io::Result<Option<Vec<FileEntry>>> {
        if dir.done {
            return Ok(None);
        }
        let mut entries = Vec::new();
        while entries.len() < BATCH {
            let mut line = Vec::new();
            let read = (&mut dir.lines)
                .take(MAX_LINE as u64)
                .read_until(b'\n', &mut line)
                .await?;
            if read == 0 {
                dir.done = true;
                break;
            }
            if read == MAX_LINE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the listing is not readable",
                ));
            }
            while line.ends_with(b"\r") || line.ends_with(b"\n") {
                line.pop();
            }
            // Names that are no UTF-8 cannot be sent back, but show.
            let text = match dir.charset {
                Some(charset) => charset.decode_without_bom_handling(&line).0.into_owned(),
                None => String::from_utf8_lossy(&line).into_owned(),
            };
            let entry = if dir.machine {
                parse_machine(&text)
            } else {
                parse_list(&text)
            };
            match entry {
                Some(entry) if entry.name == "." || entry.name == ".." => {}
                Some(entry) if !is_plain_name(&entry.name) => {
                    tracing::warn!(name = ?entry.name, "entry with an unsafe name left out");
                }
                Some(entry) => entries.push(entry),
                None if text.is_empty() || text.starts_with("total ") => {}
                None => tracing::debug!(text, "listing line not understood"),
            }
        }
        Ok(Some(entries))
    }

    /// Reads the server's reply after the last entry.
    pub async fn close_dir(&mut self, dir: FtpDir) -> io::Result<()> {
        if !dir.done {
            // The rest would have to be read first: `busy` stays, the
            // connection is closed.
            return Ok(());
        }
        dir.lines.into_inner().finish().await.map_err(ftp_error)?;
        self.busy = false;
        Ok(())
    }

    /// Which links among `entries` lead to folders. Only after
    /// [`Self::close_dir`].
    pub async fn look_up_links(&mut self, path: &Path, entries: &mut [FileEntry]) {
        let mut looks = 0;
        for entry in entries {
            if let EntryKind::Symlink { target_is_dir, .. } = &mut entry.kind
                && target_is_dir.is_none()
                && looks < MAX_LINK_LOOKS
            {
                looks += 1;
                if let Ok(arg) = Self::arg(&path.join(&entry.name)) {
                    *target_is_dir = Some(self.stream.cwd(arg).await.is_ok());
                }
            }
        }
    }

    /// Whether `path` is a folder we may enter.
    pub async fn enter(&mut self, path: &Path) -> io::Result<()> {
        self.stream.cwd(Self::arg(path)?).await.map_err(ftp_error)
    }

    /// One entry: `MLST`, or found in its folder's listing.
    pub async fn stat(
        &mut self,
        path: &Path,
        charset: Option<&'static encoding_rs::Encoding>,
    ) -> io::Result<FileEntry> {
        let name = path.file_name().unwrap_or_default().to_owned();
        if name.is_empty() {
            return Ok(directory(name));
        }
        if self.mlst
            && let Ok(line) = self.stream.mlst(Some(&Self::arg(path)?)).await
            && let Some(mut entry) = parse_machine(line.trim_start())
        {
            entry.name = name;
            return Ok(entry);
        }
        let parent = path.parent().unwrap_or(Path::new("/"));
        let mut dir = self.open_dir(parent, charset).await?;
        let mut found = None;
        while let Some(entries) = self.read_dir(&mut dir).await? {
            found = found.or(entries.into_iter().find(|entry| entry.name == name));
        }
        self.close_dir(dir).await?;
        found.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such file"))
    }

    pub async fn mkdir(&mut self, path: &Path) -> io::Result<()> {
        self.stream.mkdir(Self::arg(path)?).await.map_err(ftp_error)
    }

    pub async fn rmdir(&mut self, path: &Path) -> io::Result<()> {
        // Some servers refuse while we are in it.
        let _ = self.stream.cwd("/").await;
        self.stream.rmdir(Self::arg(path)?).await.map_err(ftp_error)
    }

    pub async fn remove(&mut self, path: &Path) -> io::Result<()> {
        self.stream.rm(Self::arg(path)?).await.map_err(ftp_error)
    }

    pub async fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        self.stream
            .rename(Self::arg(from)?, Self::arg(to)?)
            .await
            .map_err(ftp_error)
    }

    /// Time (`MFMT`) and permissions (`SITE CHMOD`), as far as the server
    /// knows them.
    pub async fn set_attributes(
        &mut self,
        path: &Path,
        modified: Option<SystemTime>,
        mode: Option<u32>,
    ) -> io::Result<()> {
        let arg = Self::arg(path)?;
        // Servers without MFMT often let MDTM set it.
        let setter = match (self.mfmt, self.mdtm) {
            (true, _) => Some("MFMT"),
            (false, true) => Some("MDTM"),
            _ => None,
        };
        if let Some(setter) = setter
            && let Some(modified) = modified.and_then(format_time)
        {
            let command = format!("{setter} {modified} {arg}");
            self.stream
                .custom_command(command, &[Status::File, Status::RequestedFileActionOk])
                .await
                .map_err(ftp_error)?;
        }
        if let Some(mode) = mode {
            self.stream
                .site(format!("CHMOD {:03o} {arg}", mode & 0o777))
                .await
                .map_err(ftp_error)?;
        }
        Ok(())
    }

    /// The modification time, where the listing only had it to the minute
    /// and in the server's time zone.
    pub async fn exact_time(&mut self, path: &Path) -> io::Result<Option<SystemTime>> {
        if self.mlst || !self.mdtm {
            return Ok(None);
        }
        let command = format!("MDTM {}", Self::arg(path)?);
        let response = self.stream.custom_command(command, &[Status::File]).await;
        match response.and_then(|r| r.as_string().map_err(|_| FtpError::BadResponse)) {
            // "213 20170714024000"
            Ok(text) => Ok(text.split_whitespace().last().and_then(parse_time)),
            Err(FtpError::ConnectionError(err)) => Err(err),
            Err(_) => Ok(None),
        }
    }

    pub async fn open_read(&mut self, path: &Path) -> io::Result<FtpReader> {
        self.busy = true;
        let result = self.stream.retr_as_stream(Self::arg(path)?).await;
        self.opened(result)
    }

    pub async fn open_read_at(&mut self, path: &Path, at: u64) -> io::Result<FtpReader> {
        let at = usize::try_from(at).map_err(io::Error::other)?;
        self.stream.resume_transfer(at).await.map_err(ftp_error)?;
        self.open_read(path).await
    }

    /// Writes at the end of `path`.
    pub async fn open_append(&mut self, path: &Path) -> io::Result<FtpWriter> {
        self.busy = true;
        let result = self.stream.append_with_stream(Self::arg(path)?).await;
        self.opened(result)
    }

    /// Creates or empties `path`.
    pub async fn open_write(&mut self, path: &Path) -> io::Result<FtpWriter> {
        self.busy = true;
        let result = self.stream.put_with_stream(Self::arg(path)?).await;
        self.opened(result)
    }

    fn opened<T>(&mut self, result: Result<T, FtpError>) -> io::Result<T> {
        if matches!(result, Err(FtpError::UnexpectedResponse(_))) {
            self.busy = false;
        }
        result.map_err(ftp_error)
    }

    /// The next block; empty at the end of the file.
    pub async fn read(&mut self, reader: &mut FtpReader) -> io::Result<Vec<u8>> {
        let mut data = vec![0; 64 * 1024];
        let n = reader.read(&mut data).await?;
        data.truncate(n);
        Ok(data)
    }

    pub async fn write(&mut self, writer: &mut FtpWriter, data: &[u8]) -> io::Result<()> {
        writer.write_all(data).await
    }

    /// Ends a transfer that ran to its end and reads the server's verdict.
    pub async fn finish(&mut self, transfer: TransferStream<AsyncRustlsStream>) -> io::Result<()> {
        let result = transfer.finish().await;
        if matches!(result, Ok(()) | Err(FtpError::UnexpectedResponse(_))) {
            self.busy = false;
        }
        result.map_err(ftp_error)
    }
}

fn directory(name: std::ffi::OsString) -> FileEntry {
    FileEntry {
        name,
        kind: EntryKind::Dir,
        size: 0,
        modified: None,
        accessed: None,
        created: None,
        mode: None,
        uid: None,
        gid: None,
        attributes: None,
    }
}

/// A line of `MLSD` or `MLST`: `fact=value;…; name`. The crate's parser
/// refuses links (`type=OS.unix=slink:/target`), so this one is ours.
fn parse_machine(line: &str) -> Option<FileEntry> {
    // "; " rather than " ": servers put link targets, spaces and all, into
    // the type.
    let (facts, name) = line.split_once("; ").or_else(|| line.split_once(' '))?;
    let mut entry = directory(os_string(name.into()));
    entry.kind = EntryKind::File;
    let mut mode = None;
    for fact in facts.split(';') {
        let Some((key, value)) = fact.split_once('=') else {
            continue;
        };
        match key.to_ascii_lowercase().as_str() {
            "type" => {
                let lower = value.to_ascii_lowercase();
                entry.kind = match lower.as_str() {
                    "dir" => EntryKind::Dir,
                    // The folder itself and its parent.
                    "cdir" | "pdir" => {
                        entry.name = ".".into();
                        EntryKind::Dir
                    }
                    "file" => EntryKind::File,
                    _ if lower.starts_with("os.unix=slink") || lower == "os.unix=symlink" => {
                        EntryKind::Symlink {
                            target: value
                                .split_once(':')
                                .map(|(_, target)| target.into())
                                .unwrap_or_default(),
                            target_is_dir: None,
                        }
                    }
                    _ => EntryKind::Special,
                };
            }
            "size" => entry.size = value.parse().unwrap_or(0),
            "modify" => entry.modified = parse_time(value),
            "unix.mode" => mode = u32::from_str_radix(value, 8).ok(),
            "unix.uid" | "unix.owner" => entry.uid = value.parse().ok().or(entry.uid),
            "unix.gid" | "unix.group" => entry.gid = value.parse().ok().or(entry.gid),
            _ => {}
        }
    }
    if entry.kind == EntryKind::Dir {
        entry.size = 0;
    }
    entry.mode = mode.map(|m| m & 0o7777 | type_bits(&entry.kind));
    Some(entry)
}

fn type_bits(kind: &EntryKind) -> u32 {
    match kind {
        EntryKind::File => 0o100_000,
        EntryKind::Dir => 0o040_000,
        EntryKind::Symlink { .. } => 0o120_000,
        EntryKind::Special => 0,
    }
}

/// A line of `LIST`, as `ls -l` or DOS `dir` writes it.
pub(crate) fn parse_list(line: &str) -> Option<FileEntry> {
    let posix = ListParser::parse_posix(line);
    let is_posix = posix.is_ok();
    let file = posix.or_else(|_| ListParser::parse_dos(line)).ok()?;
    let kind = if file.is_directory() {
        EntryKind::Dir
    } else if let Some(target) = file.symlink() {
        EntryKind::Symlink {
            target: target.to_owned(),
            target_is_dir: None,
        }
    } else if is_posix && !line.starts_with('-') {
        EntryKind::Special
    } else {
        EntryKind::File
    };
    let mode = is_posix.then(|| posix_mode(line)).flatten();
    Some(FileEntry {
        name: os_string(file.name().into()),
        size: if kind == EntryKind::Dir {
            0
        } else {
            file.size() as u64
        },
        modified: Some(file.modified()).filter(|m| *m != UNIX_EPOCH),
        accessed: None,
        created: None,
        mode: mode.map(|m| m | type_bits(&kind)),
        uid: file.uid(),
        gid: file.gid(),
        attributes: None,
        kind,
    })
}

/// `drwxr-xr-x` as bits, without the special ones.
fn posix_mode(line: &str) -> Option<u32> {
    let text = line.get(1..10)?;
    Some(text.bytes().fold(0, |mode, b| {
        (mode << 1) | u32::from(!matches!(b, b'-' | b'S' | b'T'))
    }))
}

const TIME_FORMAT: &str = "%Y%m%d%H%M%S";

/// `YYYYMMDDHHMMSS[.sss]`, in UTC.
fn parse_time(text: &str) -> Option<SystemTime> {
    let time = jiff::civil::DateTime::strptime(TIME_FORMAT, text.get(..14)?).ok()?;
    let zoned = time.to_zoned(jiff::tz::TimeZone::UTC).ok()?;
    Some(zoned.timestamp().into())
}

fn format_time(time: SystemTime) -> Option<String> {
    let time = jiff::Timestamp::try_from(time).ok()?;
    Some(time.strftime(TIME_FORMAT).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_listing() {
        let e = parse_machine("type=file;size=12;modify=20201019151930.5;UNIX.mode=0644; a; b c")
            .unwrap();
        assert_eq!(e.name, "a; b c");
        assert_eq!(
            (e.kind, e.size, e.mode),
            (EntryKind::File, 12, Some(0o100_644))
        );
        assert_eq!(
            e.modified,
            Some(UNIX_EPOCH + Duration::from_secs(1_603_120_770))
        );
        let e = parse_machine("Type=dir;Size=4096; sub").unwrap();
        assert_eq!((e.kind, e.size), (EntryKind::Dir, 0));
        let e = parse_machine("type=OS.unix=slink:/etc/x; l").unwrap();
        assert_eq!(
            e.kind,
            EntryKind::Symlink {
                target: "/etc/x".into(),
                target_is_dir: None
            }
        );
        assert_eq!(parse_machine("type=cdir; /home/me").unwrap().name, ".");
        assert!(parse_machine("nonsense").is_none());
    }

    #[test]
    fn unix_and_dos_listings() {
        let e = parse_list("-rwxr-x--- 1 me users 1234 Nov 5 2019 my file.txt").unwrap();
        assert_eq!(e.name, "my file.txt");
        assert_eq!((e.size, e.mode), (1234, Some(0o100_750)));
        let e = parse_list("drwxr-xr-x 2 0 0 4096 Jan 1 2020 d").unwrap();
        assert_eq!((e.kind, e.size, e.uid), (EntryKind::Dir, 0, Some(0)));
        let e = parse_list("lrwxrwxrwx 1 0 0 7 Jan 1 2020 bin -> usr/bin").unwrap();
        assert_eq!(e.name, "bin");
        assert!(
            matches!(e.kind, EntryKind::Symlink { target, .. } if target == Path::new("usr/bin"))
        );
        let e = parse_list("10-19-20  03:19PM  <DIR>  pub").unwrap();
        assert_eq!((e.name.to_str(), e.kind), (Some("pub"), EntryKind::Dir));
        assert!(parse_list("total 12").is_none());
    }

    #[test]
    fn times_round_trip() {
        for text in ["19700101000000", "20000229235959", "20261211120000"] {
            assert_eq!(format_time(parse_time(text).unwrap()).unwrap(), text);
        }
        assert_eq!(parse_time("20201319151930"), None);
        assert_eq!(parse_time("2020"), None);
    }

    #[test]
    fn line_breaks_never_reach_a_command() {
        assert!(Ftp::arg(Path::new("/a\r\nDELE b")).is_err());
        assert_eq!(Ftp::arg(Path::new("/a b")).unwrap(), "/a b");
    }

    #[test]
    fn old_character_sets() {
        let latin = Charset(encoding_rs::WINDOWS_1252);
        assert_eq!(latin.decode(b"caf\xe9"), "café");
        assert_eq!(latin.encode("café").unwrap(), b"caf\xe9");
        assert!(latin.encode("日本").is_err());
    }
}
