// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Windows shares (upstream `plugins/wfx/samba`). `/` lists the shares of
//! the server, the first part of a path names one.

use std::{collections::HashMap, ffi::OsString, io, path::Path, time::SystemTime};

use dc_core::{EntryKind, FileEntry};
use smb2::{ClientConfig, ErrorKind, FileReader, FileTimes, FileWriter, SmbClient, Tree};

use crate::{
    prompt::{Prompt, Reply},
    remote::{Remote, RemoteReader, RemoteWriter, Step},
    runtime::{COMMAND, CONNECT, block, cancelled},
    server::{Server, is_plain_name},
    sftp::Login,
};

/// Bytes per read.
const CHUNK: u64 = 1024 * 1024;
/// Wrong passwords before giving up; many servers lock an account after a
/// few.
const PASSWORD_TRIES: u32 = 3;

/// A session on one server.
pub(crate) struct Smb {
    client: SmbClient,
    /// The shares in use.
    trees: HashMap<String, Tree>,
}

fn smb_error(err: smb2::Error) -> io::Error {
    let kind = match err.kind() {
        ErrorKind::NotFound => io::ErrorKind::NotFound,
        ErrorKind::AccessDenied | ErrorKind::AuthRequired | ErrorKind::GuestSessionRefused => {
            io::ErrorKind::PermissionDenied
        }
        ErrorKind::AlreadyExists => io::ErrorKind::AlreadyExists,
        ErrorKind::IsADirectory => io::ErrorKind::IsADirectory,
        ErrorKind::NotADirectory => io::ErrorKind::NotADirectory,
        ErrorKind::DiskFull => io::ErrorKind::StorageFull,
        ErrorKind::SharingViolation => io::ErrorKind::ResourceBusy,
        ErrorKind::ConnectionLost | ErrorKind::SessionExpired => io::ErrorKind::ConnectionAborted,
        ErrorKind::TimedOut => io::ErrorKind::TimedOut,
        ErrorKind::Unsupported => io::ErrorKind::Unsupported,
        _ => io::ErrorKind::Other,
    };
    let text = match err.kind() {
        // What the library says names its own steps.
        ErrorKind::NotFound => "not found".to_owned(),
        ErrorKind::AccessDenied => "access denied".to_owned(),
        ErrorKind::AlreadyExists => "already exists".to_owned(),
        ErrorKind::SharingViolation => "in use by another program".to_owned(),
        ErrorKind::InvalidName => "the server does not allow this name".to_owned(),
        _ => err.to_string(),
    };
    io::Error::new(kind, text)
}

/// Domain and user of `DOMAIN;user` or `DOMAIN\user`.
fn split_user(user: &str) -> (&str, &str) {
    user.split_once([';', '\\']).unwrap_or(("", user))
}

/// Connects and logs in.
pub(crate) fn connect(server: &Server, login: &mut Login) -> io::Result<Smb> {
    if login.tunnel.is_some() {
        return Err(unsupported("Windows shares do not work through a proxy"));
    }
    let (domain, user) = split_user(&server.user);
    // Nobody has to type an empty password.
    let guest = user.eq_ignore_ascii_case("guest") || user.eq_ignore_ascii_case("anonymous");
    let mut attempt = 0;
    loop {
        let password = match login.password.take() {
            Some(password) => password,
            None if guest && attempt == 0 => String::new(),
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
        let host = match server.host.contains(':') {
            true => format!("[{}]", server.host),
            false => server.host.clone(),
        };
        let anonymous = user.eq_ignore_ascii_case("anonymous") && password.is_empty();
        let config = ClientConfig {
            addr: format!("{host}:{}", server.port),
            timeout: CONNECT,
            response_timeout: Some(COMMAND),
            username: if anonymous { "" } else { user }.to_owned(),
            password: password.clone(),
            domain: domain.to_owned(),
            // A lost connection is ours to replace.
            auto_reconnect: false,
            ..ClientConfig::default()
        };
        let result = block(login.control, CONNECT + COMMAND, async {
            SmbClient::connect(config).await.map_err(smb_error)
        });
        match result {
            Ok(client) => {
                login.password = Some(password);
                return Ok(Smb {
                    client,
                    trees: HashMap::new(),
                });
            }
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                attempt += 1;
                if attempt >= PASSWORD_TRIES {
                    return Err(err);
                }
            }
            Err(err) => return Err(err),
        }
    }
}

fn unsupported(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, text.to_owned())
}

/// The share and the path in it; `None` for the list of shares.
fn split(path: &Path) -> io::Result<Option<(String, String)>> {
    let path = crate::server::path_bytes(path);
    let text = String::from_utf8(path)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "the name is no Unicode"))?;
    let text = text.trim_matches('/');
    if text.is_empty() {
        return Ok(None);
    }
    let (share, rest) = text.split_once('/').unwrap_or((text, ""));
    Ok(Some((share.to_owned(), rest.trim_matches('/').to_owned())))
}

/// [`split`] for steps that change something in a share.
fn inside(path: &Path) -> io::Result<(String, String)> {
    split(path)?
        .filter(|(_, rest)| !rest.is_empty())
        .ok_or_else(|| unsupported("the shares themselves cannot be changed from here"))
}

fn folder(name: OsString) -> FileEntry {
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

fn kind_of(is_link: bool, is_directory: bool) -> EntryKind {
    match (is_link, is_directory) {
        (true, dir) => EntryKind::Symlink {
            target: Default::default(),
            target_is_dir: Some(dir),
        },
        (_, true) => EntryKind::Dir,
        _ => EntryKind::File,
    }
}

impl Smb {
    /// Connects to `share`, or finds it connected already.
    async fn enter(&mut self, share: &str) -> io::Result<()> {
        if !self.trees.contains_key(share) {
            let tree = self.client.connect_share(share).await.map_err(smb_error)?;
            self.trees.insert(share.to_owned(), tree);
        }
        Ok(())
    }
}

/// Runs `$step` with the client and the share's tree.
macro_rules! on_share {
    ($self:ident, $share:expr, $client:ident, $tree:ident => $step:expr) => {{
        $self.enter($share).await?;
        let $client = &mut $self.client;
        match $self.trees.get_mut($share) {
            Some($tree) => $step.await.map_err(smb_error),
            None => Err(io::ErrorKind::NotFound.into()),
        }
    }};
}

impl Remote for Smb {
    fn home(&self) -> &Path {
        Path::new("/")
    }

    fn is_closed(&self) -> bool {
        self.client.is_disconnected()
    }

    fn probe(&mut self) -> Step<'_, ()> {
        Box::pin(async {
            let shares = self.client.list_shares().await;
            shares.map(|_| ()).map_err(smb_error)
        })
    }

    fn list<'a>(&'a mut self, path: &'a Path) -> Step<'a, Vec<FileEntry>> {
        Box::pin(async move {
            let Some((share, path)) = split(path)? else {
                let shares = self.client.list_shares().await.map_err(smb_error)?;
                return Ok(shares
                    .into_iter()
                    .map(|share| folder(share.name.into()))
                    .filter(|entry| is_plain_name(&entry.name))
                    .collect());
            };
            let entries =
                on_share!(self, &share, client, tree => client.list_directory(tree, &path))?;
            Ok(entries
                .into_iter()
                .filter(|entry| entry.name != "." && entry.name != "..")
                .filter_map(|entry| {
                    let kind = kind_of(entry.is_link(), entry.is_directory);
                    let name = OsString::from(entry.name);
                    if !is_plain_name(&name) {
                        tracing::warn!(?name, "entry with an unsafe name left out");
                        return None;
                    }
                    Some(FileEntry {
                        size: if entry.is_directory { 0 } else { entry.size },
                        modified: entry.modified.to_system_time(),
                        created: entry.created.to_system_time(),
                        kind,
                        ..folder(name)
                    })
                })
                .collect())
        })
    }

    fn is_dir<'a>(&'a mut self, path: &'a Path) -> Step<'a, ()> {
        Box::pin(async move {
            match split(path)? {
                None => Ok(()),
                Some((share, path)) if path.is_empty() => self.enter(&share).await,
                Some((share, path)) => {
                    let info = on_share!(self, &share, client, tree => client.stat(tree, &path))?;
                    match info.is_directory {
                        true => Ok(()),
                        false => Err(io::ErrorKind::NotADirectory.into()),
                    }
                }
            }
        })
    }

    fn stat<'a>(&'a mut self, path: &'a Path) -> Step<'a, FileEntry> {
        Box::pin(async move {
            let name = path.file_name().unwrap_or_default().to_owned();
            let Some((share, path)) = split(path)? else {
                return Ok(folder(name));
            };
            if path.is_empty() {
                self.enter(&share).await?;
                return Ok(folder(name));
            }
            let info = on_share!(self, &share, client, tree => client.stat(tree, &path))?;
            Ok(FileEntry {
                kind: kind_of(info.is_link(), info.is_directory),
                size: if info.is_directory { 0 } else { info.size },
                modified: info.modified.to_system_time(),
                accessed: info.accessed.to_system_time(),
                created: info.created.to_system_time(),
                ..folder(name)
            })
        })
    }

    fn mkdir<'a>(&'a mut self, path: &'a Path) -> Step<'a, ()> {
        Box::pin(async move {
            let (share, path) = inside(path)?;
            on_share!(self, &share, client, tree => client.create_directory(tree, &path))
        })
    }

    fn rmdir<'a>(&'a mut self, path: &'a Path) -> Step<'a, ()> {
        Box::pin(async move {
            let (share, path) = inside(path)?;
            on_share!(self, &share, client, tree => client.delete_directory(tree, &path))
        })
    }

    fn remove<'a>(&'a mut self, path: &'a Path) -> Step<'a, ()> {
        Box::pin(async move {
            let (share, path) = inside(path)?;
            // Also a junction, which counts as a folder.
            on_share!(self, &share, client, tree => client.delete_link(tree, &path))
        })
    }

    fn rename<'a>(&'a mut self, from: &'a Path, to: &'a Path) -> Step<'a, ()> {
        Box::pin(async move {
            let (share, from) = inside(from)?;
            let (other, to) = inside(to)?;
            if share != other {
                return Err(io::Error::new(
                    io::ErrorKind::CrossesDevices,
                    "another share",
                ));
            }
            on_share!(self, &share, client, tree => client.rename(tree, &from, &to))
        })
    }

    fn symlink<'a>(&'a mut self, _: &'a Path, _: &'a Path) -> Step<'a, ()> {
        Box::pin(async { Err(unsupported("links cannot be created on a Windows share")) })
    }

    /// The time only: a share has no Unix permissions.
    fn set_attributes<'a>(
        &'a mut self,
        path: &'a Path,
        modified: Option<SystemTime>,
        _: Option<u32>,
    ) -> Step<'a, ()> {
        Box::pin(async move {
            let Some(modified) = modified else {
                return Ok(());
            };
            let (share, path) = inside(path)?;
            let times = FileTimes::new().set_modified(modified);
            on_share!(self, &share, client, tree => client.set_times(tree, &path, times))
        })
    }

    fn open_read<'a>(&'a mut self, path: &'a Path, at: u64) -> Step<'a, Box<dyn RemoteReader>> {
        Box::pin(async move {
            let (share, path) = inside(path)?;
            let file =
                on_share!(self, &share, client, tree => client.open_file_reader(tree, &path))?;
            let reader: Box<dyn RemoteReader> = Box::new(SmbReader { file, at });
            Ok(reader)
        })
    }

    fn open_write<'a>(
        &'a mut self,
        path: &'a Path,
        at: Option<u64>,
    ) -> Step<'a, Box<dyn RemoteWriter>> {
        Box::pin(async move {
            let (share, path) = inside(path)?;
            let file = match at {
                None => {
                    on_share!(self, &share, client, tree => client.create_file_writer(tree, &path))
                }
                Some(at) => {
                    on_share!(self, &share, client, tree => client.create_file_writer_at(tree, &path, at))
                }
            }?;
            let writer: Box<dyn RemoteWriter> = Box::new(SmbWriter(file));
            Ok(writer)
        })
    }
}

struct SmbReader {
    file: FileReader,
    at: u64,
}

impl RemoteReader for SmbReader {
    fn read(&mut self) -> Step<'_, Vec<u8>> {
        Box::pin(async {
            let data = self.file.read_at(self.at, CHUNK).await.map_err(smb_error)?;
            self.at += data.len() as u64;
            if data.is_empty() && self.at < self.file.size() {
                return Err(io::Error::other(
                    "the file became shorter while it was read",
                ));
            }
            Ok(data)
        })
    }

    fn finish(self: Box<Self>) -> Step<'static, ()> {
        Box::pin(async move { self.file.close().await.map_err(smb_error) })
    }
}

struct SmbWriter(FileWriter);

impl RemoteWriter for SmbWriter {
    fn write<'a>(&'a mut self, data: &'a [u8]) -> Step<'a, ()> {
        Box::pin(async move { self.0.write_chunk(data).await.map_err(smb_error) })
    }

    fn finish(self: Box<Self>) -> Step<'static, ()> {
        Box::pin(async move { self.0.finish().await.map(|_| ()).map_err(smb_error) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_and_users() {
        let parts = |path: &str| split(Path::new(path)).unwrap();
        assert_eq!(parts("/"), None);
        assert_eq!(parts("/pub"), Some(("pub".into(), String::new())));
        assert_eq!(parts("/pub/a/b c"), Some(("pub".into(), "a/b c".into())));
        assert!(inside(Path::new("/pub/")).is_err());
        assert_eq!(split_user("WORK;me"), ("WORK", "me"));
        assert_eq!(split_user("WORK\\me"), ("WORK", "me"));
        assert_eq!(split_user("me"), ("", "me"));
    }
}
