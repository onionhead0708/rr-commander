// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The blocking face of a connection: all protocols behind the same calls,
//! each with a time limit and cancellable.

use std::{
    io,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime},
};

use dc_core::{Control, EntryKind, FileEntry};

use crate::{
    ftp::{Ftp, FtpDir, FtpReader, FtpWriter},
    network::Account,
    remote::{Remote, RemoteReader, RemoteWriter},
    runtime::{COMMAND, DATA, block, runtime},
    sftp::{Sftp, SftpDir, SftpReader, SftpWriter},
};

pub(crate) enum Session {
    /// Shared: requests do not get in each other's way.
    Sftp(Arc<Sftp>),
    /// Exclusive.
    Ftp(Box<Ftp>),
    /// Exclusive: the others.
    Other(Box<dyn Remote>),
}

/// A connection in use; goes back to its [`Account`] when dropped.
pub(crate) struct Lease {
    pub(crate) account: Arc<Account>,
    pub(crate) charset: Option<&'static encoding_rs::Encoding>,
    pub(crate) generation: u64,
    pub(crate) session: Option<Session>,
    pub(crate) control: Control,
    /// The connection is gone or out of step.
    pub(crate) broken: bool,
}

pub(crate) enum Dir {
    Sftp(SftpDir),
    Ftp(Box<FtpDir>),
    /// All at once; `None` when read.
    Other(Option<Vec<FileEntry>>),
}

pub(crate) enum Reader {
    Sftp(SftpReader),
    Ftp(Box<FtpReader>),
    Other(Box<dyn RemoteReader>),
}

pub(crate) enum Writer {
    Sftp(SftpWriter),
    Ftp(Box<FtpWriter>),
    Other(Box<dyn RemoteWriter>),
}

/// Whether `err` says something about the connection, not about a file.
pub(crate) fn is_connection_error(err: &io::Error) -> bool {
    use io::ErrorKind::*;
    matches!(
        err.kind(),
        TimedOut
            | ConnectionAborted
            | ConnectionReset
            | ConnectionRefused
            | BrokenPipe
            | NotConnected
            | UnexpectedEof
            | HostUnreachable
            | NetworkUnreachable
    )
}

/// A reader or writer does not belong to the session it is used with.
fn mixed_up() -> io::Error {
    io::Error::other("file of another connection")
}

/// Runs one step of `$session` and notes what it says about the connection.
macro_rules! step {
    ($self:ident, $limit:expr, $sftp:ident => $on_sftp:expr, $ftp:ident => $on_ftp:expr,
     $other:ident => $on_other:expr) => {{
        let result = match $self.session.as_mut() {
            Some(Session::Sftp($sftp)) => block(&$self.control, $limit, async { $on_sftp }),
            Some(Session::Ftp($ftp)) => block(&$self.control, $limit, async { $on_ftp }),
            Some(Session::Other($other)) => block(&$self.control, $limit, async { $on_other }),
            None => Err(io::ErrorKind::NotConnected.into()),
        };
        $self.note(result)
    }};
}

impl Lease {
    fn note<T>(&mut self, result: io::Result<T>) -> io::Result<T> {
        if let Err(err) = &result {
            // An interrupted FTP command leaves its reply behind; the others
            // are better safe as well. Requests of SFTP are independent.
            self.broken |= is_connection_error(err)
                || crate::runtime::is_cancelled(err)
                    && !matches!(self.session, Some(Session::Sftp(_)));
        }
        result
    }

    pub fn home(&self) -> &Path {
        match &self.session {
            Some(Session::Sftp(sftp)) => sftp.home(),
            Some(Session::Ftp(ftp)) => ftp.home(),
            Some(Session::Other(other)) => other.home(),
            None => Path::new("/"),
        }
    }

    /// Whether the server still answers.
    pub fn probe(&mut self, limit: Duration) -> io::Result<()> {
        step!(self, limit,
            sftp => sftp.stat(Path::new("/")).await.map(|_| ()),
            ftp => ftp.noop().await,
            other => other.probe().await)
        .or_else(|err| {
            // "/" may be forbidden; it answered.
            if self.broken { Err(err) } else { Ok(()) }
        })
    }

    pub fn open_dir(&mut self, path: &Path) -> io::Result<Dir> {
        let charset = self.charset;
        let limit = match self.session {
            // That is the whole listing already.
            Some(Session::Other(_)) => DATA,
            _ => COMMAND,
        };
        step!(self, limit,
            sftp => sftp.open_dir(path).await.map(Dir::Sftp),
            ftp => ftp.open_dir(path, charset).await.map(|d| Dir::Ftp(Box::new(d))),
            other => other.list(path).await.map(|entries| Dir::Other(Some(entries))))
    }

    /// The next entries of `dir`, `None` at the end.
    pub fn read_dir(&mut self, dir: &mut Dir) -> io::Result<Option<Vec<FileEntry>>> {
        step!(self, DATA,
        sftp => match dir {
            Dir::Sftp(dir) => sftp.read_dir(dir).await,
            _ => Err(mixed_up()),
        },
        ftp => match dir {
            Dir::Ftp(dir) => ftp.read_dir(dir).await,
            _ => Err(mixed_up()),
        },
        _other => match dir {
            Dir::Other(entries) => Ok(entries.take()),
            _ => Err(mixed_up()),
        })
    }

    pub fn close_dir(&mut self, dir: Dir) -> io::Result<()> {
        step!(self, COMMAND,
        sftp => {
            if let Dir::Sftp(dir) = dir {
                sftp.close_dir(dir).await;
            }
            Ok(())
        },
        ftp => match dir {
            Dir::Ftp(dir) => ftp.close_dir(*dir).await,
            _ => Err(mixed_up()),
        },
        _other => Ok(()))
    }

    /// Whether `path` is a folder (or a link to one) we may open.
    pub fn is_dir(&mut self, path: &Path) -> io::Result<bool> {
        let result = step!(self, COMMAND,
            sftp => {
                let dir = sftp.open_dir(path).await?;
                sftp.close_dir(dir).await;
                Ok(())
            },
            ftp => ftp.enter(path).await,
            other => other.is_dir(path).await);
        match result {
            Ok(()) => Ok(true),
            Err(err) if is_connection_error(&err) || crate::runtime::is_cancelled(&err) => Err(err),
            Err(_) => Ok(false),
        }
    }

    /// Closes `dir` without waiting, also when cancelled.
    pub fn abandon_dir(&mut self, dir: Dir) {
        if let (Some(Session::Sftp(sftp)), Dir::Sftp(dir)) = (&self.session, dir) {
            let sftp = sftp.clone();
            runtime().spawn(async move { sftp.close_dir(dir).await });
        }
        // An FTP listing stays `busy`: the connection is not used again.
    }

    /// Finds out which links lead to folders, where the listing did not
    /// say.
    pub fn look_up_links(&mut self, path: &Path, entries: &mut [FileEntry]) -> io::Result<()> {
        step!(self, COMMAND,
        _sftp => Ok(()),
        ftp => {
            ftp.look_up_links(path, entries).await;
            Ok(())
        },
        _other => Ok(()))
    }

    /// Everything in `path`.
    pub fn list(&mut self, path: &Path) -> io::Result<Vec<FileEntry>> {
        let mut dir = self.open_dir(path)?;
        let mut entries = Vec::new();
        loop {
            match self.read_dir(&mut dir) {
                Ok(Some(batch)) => entries.extend(batch),
                Ok(None) => break,
                Err(err) => {
                    self.abandon_dir(dir);
                    return Err(err);
                }
            }
        }
        self.close_dir(dir)?;
        self.look_up_links(path, &mut entries)?;
        Ok(entries)
    }

    pub fn stat(&mut self, path: &Path) -> io::Result<FileEntry> {
        let charset = self.charset;
        let mut entry = step!(self, DATA,
            sftp => sftp.stat(path).await,
            ftp => ftp.stat(path, charset).await,
            other => other.stat(path).await)?;
        if matches!(
            entry.kind,
            EntryKind::Symlink {
                target_is_dir: None,
                ..
            }
        ) && let Some(parent) = path.parent()
        {
            self.look_up_links(parent, std::slice::from_mut(&mut entry))?;
        }
        Ok(entry)
    }

    pub fn mkdir(&mut self, path: &Path) -> io::Result<()> {
        step!(self, COMMAND, sftp => sftp.mkdir(path).await, ftp => ftp.mkdir(path).await,
            other => other.mkdir(path).await)
    }

    pub fn rmdir(&mut self, path: &Path) -> io::Result<()> {
        step!(self, COMMAND, sftp => sftp.rmdir(path).await, ftp => ftp.rmdir(path).await,
            other => other.rmdir(path).await)
    }

    pub fn remove(&mut self, path: &Path) -> io::Result<()> {
        step!(self, COMMAND, sftp => sftp.remove(path).await, ftp => ftp.remove(path).await,
            other => other.remove(path).await)
    }

    pub fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        step!(self, COMMAND,
            sftp => sftp.rename(from, to).await,
            ftp => ftp.rename(from, to).await,
            other => other.rename(from, to).await)
    }

    pub fn symlink(&mut self, link: &Path, target: &Path) -> io::Result<()> {
        step!(self, COMMAND,
        sftp => sftp.symlink(link, target).await,
        _ftp => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "FTP cannot create links",
        )),
        other => other.symlink(link, target).await)
    }

    pub fn set_attributes(
        &mut self,
        path: &Path,
        modified: Option<SystemTime>,
        mode: Option<u32>,
    ) -> io::Result<()> {
        step!(self, COMMAND,
            sftp => sftp.set_attributes(path, modified, mode).await,
            ftp => ftp.set_attributes(path, modified, mode).await,
            other => other.set_attributes(path, modified, mode).await)
    }

    /// A better modification time than the listing had, if there is one.
    pub fn exact_time(&mut self, path: &Path) -> io::Result<Option<SystemTime>> {
        step!(self, COMMAND, _sftp => Ok(None), ftp => ftp.exact_time(path).await,
            other => other.exact_time(path).await)
    }

    /// [`Self::open_read`] from the byte `at` on.
    pub fn open_read_at(&mut self, path: &Path, at: u64) -> io::Result<Reader> {
        step!(self, COMMAND,
            sftp => sftp.open_read(path).await.map(|r| Reader::Sftp(r.starting_at(at))),
            ftp => ftp.open_read_at(path, at).await.map(|r| Reader::Ftp(Box::new(r))),
            other => other.open_read(path, at).await.map(Reader::Other))
    }

    pub fn open_read(&mut self, path: &Path) -> io::Result<Reader> {
        step!(self, COMMAND,
            sftp => sftp.open_read(path).await.map(Reader::Sftp),
            ftp => ftp.open_read(path).await.map(|r| Reader::Ftp(Box::new(r))),
            other => other.open_read(path, 0).await.map(Reader::Other))
    }

    /// The next block; empty at the end of the file.
    pub fn read(&mut self, reader: &mut Reader) -> io::Result<Vec<u8>> {
        step!(self, DATA,
        sftp => match reader {
            Reader::Sftp(reader) => sftp.read(reader).await,
            _ => Err(mixed_up()),
        },
        ftp => match reader {
            Reader::Ftp(reader) => ftp.read(reader).await,
            _ => Err(mixed_up()),
        },
        _other => match reader {
            Reader::Other(reader) => reader.read().await,
            _ => Err(mixed_up()),
        })
    }

    /// After the last block: an FTP server only now says whether it sent
    /// everything.
    pub fn close_read(&mut self, reader: Reader) -> io::Result<()> {
        step!(self, COMMAND,
        sftp => {
            if let Reader::Sftp(reader) = reader {
                sftp.close_read(reader).await;
            }
            Ok(())
        },
        ftp => match reader {
            Reader::Ftp(reader) => ftp.finish(*reader).await,
            _ => Err(mixed_up()),
        },
        _other => match reader {
            Reader::Other(reader) => reader.finish().await,
            _ => Err(mixed_up()),
        })
    }

    /// Drops a reader in the middle of its file, without waiting.
    pub fn abandon_read(&mut self, reader: Reader) {
        // What drops here may have something to send.
        let _runtime = runtime().enter();
        if let (Some(Session::Sftp(sftp)), Reader::Sftp(reader)) = (&self.session, reader) {
            let sftp = sftp.clone();
            runtime().spawn(async move { sftp.close_read(reader).await });
        }
    }

    /// Writes from the byte `at` of the file on; FTP and a shell can
    /// only write at its end.
    pub fn open_write_at(&mut self, path: &Path, at: u64) -> io::Result<Writer> {
        step!(self, COMMAND,
            sftp => sftp.open_write_at(path, at).await.map(Writer::Sftp),
            ftp => ftp.open_append(path).await.map(|w| Writer::Ftp(Box::new(w))),
            other => other.open_write(path, Some(at)).await.map(Writer::Other))
    }

    pub fn open_write(&mut self, path: &Path) -> io::Result<Writer> {
        step!(self, COMMAND,
            sftp => sftp.open_write(path).await.map(Writer::Sftp),
            ftp => ftp.open_write(path).await.map(|w| Writer::Ftp(Box::new(w))),
            other => other.open_write(path, None).await.map(Writer::Other))
    }

    pub fn write(&mut self, writer: &mut Writer, data: &[u8]) -> io::Result<()> {
        step!(self, DATA,
        sftp => match writer {
            Writer::Sftp(writer) => sftp.write(writer, data).await,
            _ => Err(mixed_up()),
        },
        ftp => match writer {
            Writer::Ftp(writer) => ftp.write(writer, data).await,
            _ => Err(mixed_up()),
        },
        _other => match writer {
            Writer::Other(writer) => writer.write(data).await,
            _ => Err(mixed_up()),
        })
    }

    /// Only when this returns `Ok` does the server have the file.
    pub fn close_write(&mut self, writer: Writer) -> io::Result<()> {
        step!(self, DATA,
        sftp => match writer {
            Writer::Sftp(writer) => sftp.finish_write(writer).await,
            _ => Err(mixed_up()),
        },
        ftp => match writer {
            Writer::Ftp(writer) => ftp.finish(*writer).await,
            _ => Err(mixed_up()),
        },
        _other => match writer {
            Writer::Other(writer) => writer.finish().await,
            _ => Err(mixed_up()),
        })
    }

    /// Drops a writer in the middle of its file, without waiting.
    pub fn abandon_write(&mut self, writer: Writer) {
        let _runtime = runtime().enter();
        if let (Some(Session::Sftp(sftp)), Writer::Sftp(writer)) = (&self.session, writer) {
            let sftp = sftp.clone();
            runtime().spawn(async move {
                let _ = sftp.finish_write(writer).await;
            });
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            self.account
                .give_back(session, self.generation, self.broken);
        }
    }
}
