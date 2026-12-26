// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Where a panel is: a local directory, a directory inside an archive, one
//! on a server, or one of a file system plugin (upstream keeps a stack of
//! file sources per panel, `doublecmd/src/fileviews/ufileview.pas`
//! `FFileSources`; here an archive inside an archive or on a server is not
//! supported, so these kinds are enough).

use std::{
    ffi::{OsStr, OsString},
    fmt,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use dc_core::{FileSource, SourceError};
use dc_vfs_local::LocalFileSource;
use dc_vfs_net::{Network, RemoteFileSource, Server};
use futures::channel::oneshot;

use crate::git_tree::{self, GitVersion};

/// A directory shown in a panel.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Location {
    /// A local directory (absolute).
    Local(PathBuf),
    /// A directory inside an archive file.
    Archive {
        /// The archive file (absolute local path).
        archive: PathBuf,
        /// The directory inside it, `/` for the root.
        inner: PathBuf,
    },
    /// A directory on a server.
    Remote {
        /// The account.
        server: Server,
        /// The absolute path there; empty for the login directory, which is
        /// only known once connected.
        path: PathBuf,
    },
    /// A directory of a file system (WFX) plugin, `wfx://Name/path`.
    Plugin {
        /// The plugin's name in the settings; empty for `wfx://`, the list
        /// of all plugins.
        name: String,
        /// The absolute path there.
        path: PathBuf,
    },
    /// A folder as it was in a commit, only to read.
    Git {
        version: GitVersion,
        /// The absolute path there; `/` is the top of the repository.
        path: PathBuf,
    },
}

/// Starts the addresses of file system plugins (upstream's as well).
const PLUGIN_SCHEME: &str = "wfx://";

/// Runs `f` on a thread of its own. For anything that touches the file
/// system or the network: on a dead network mount it may never end, which
/// would use up the executor's few threads one by one. The result never
/// comes if `f` panics.
pub fn off_ui<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> oneshot::Receiver<T> {
    let (sender, receiver) = oneshot::channel();
    std::thread::Builder::new()
        .name("lookup".into())
        .spawn(move || {
            let _ = sender.send(f());
        })
        .ok();
    receiver
}

/// [`off_ui`] for use in place of `background_spawn`. Never ends if `f`
/// panics.
pub fn file_task<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> impl Future<Output = T> {
    let result = off_ui(f);
    async move {
        match result.await {
            Ok(value) => value,
            Err(_) => std::future::pending().await,
        }
    }
}

/// [`file_task`] for many small unimportant things (icons by content): a
/// few threads of their own do them one after the other.
pub fn probe<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> impl Future<Output = T> {
    type Job = Box<dyn FnOnce() + Send>;
    static QUEUE: std::sync::OnceLock<std::sync::mpsc::Sender<Job>> = std::sync::OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (sender, receiver) = std::sync::mpsc::channel::<Job>();
        let receiver = Arc::new(std::sync::Mutex::new(receiver));
        for _ in 0..4 {
            let receiver = receiver.clone();
            std::thread::Builder::new()
                .name("probe".into())
                .spawn(move || {
                    loop {
                        let job = receiver.lock().unwrap_or_else(|e| e.into_inner()).recv();
                        match job {
                            Ok(job) => job(),
                            Err(_) => break,
                        }
                    }
                })
                .ok();
        }
        sender
    });
    let (sender, result) = oneshot::channel();
    let _ = queue.send(Box::new(move || {
        let _ = sender.send(f());
    }));
    async move {
        match result.await {
            Ok(value) => value,
            Err(_) => std::future::pending().await,
        }
    }
}

/// Whether `text`, typed on a server or in an archive, is a path on this
/// computer: absolute (with its drive on Windows) or from the home folder.
fn names_local(text: &str) -> bool {
    text.starts_with(['/', '~'])
        || (cfg!(windows)
            && (Path::new(text).is_absolute() || (text.len() == 2 && text.ends_with(':'))))
}

/// Whether `text` is meant as a URL, not as a path.
pub fn is_url(text: &str) -> bool {
    text.trim().split_once("://").is_some_and(|(scheme, _)| {
        !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    })
}

impl Location {
    /// The list of all file system plugins.
    pub fn plugin_list() -> Self {
        Self::plugin_root(String::new())
    }

    /// The top folder of the plugin `name`.
    pub fn plugin_root(name: String) -> Self {
        Self::Plugin {
            name,
            path: "/".into(),
        }
    }

    /// Reads a server's URL or a plugin's address; never touches the
    /// network or the plugin.
    pub fn parse_url(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if let Some(start) = text.get(..PLUGIN_SCHEME.len())
            && start.eq_ignore_ascii_case(PLUGIN_SCHEME)
        {
            let rest = text[PLUGIN_SCHEME.len()..].trim_start_matches('/');
            let (name, path) = rest.split_once('/').unwrap_or((rest, ""));
            if name.is_empty() {
                return Ok(Self::plugin_list());
            }
            return match crate::file_systems::configured_name(name) {
                Some(name) => Ok(Self::Plugin {
                    name,
                    path: normalize(&Path::new("/").join(path.trim_start_matches('/'))),
                }),
                None => Err(format!("There is no file system plugin called {name}")),
            };
        }
        if let Some(rest) = text.strip_prefix(git_tree::SCHEME) {
            return match GitVersion::parse(rest) {
                Some((version, path)) => Ok(Self::Git { version, path }),
                None => Err(
                    "To see an earlier version of a repository, use Commands ▸ Git ▸ Open a \
                     version"
                        .into(),
                ),
            };
        }
        match Server::parse_url(text) {
            Some((server, path)) => Ok(Self::Remote {
                server,
                path: path.unwrap_or_default(),
            }),
            // Not the text itself: it may hold a password.
            None => Err(
                "Not an address: sftp://, scp://, ftp://, ftpes://, ftps:// or smb://, then \
                 user@host:port/folder without a password, or wfx://plugin/folder"
                    .into(),
            ),
        }
    }

    /// The server, if this is on one.
    pub fn server(&self) -> Option<&Server> {
        match self {
            Self::Remote { server, .. } => Some(server),
            _ => None,
        }
    }

    /// Whether this is on a server or in a plugin: a listing may take long,
    /// and files have to be copied here before they can be opened.
    pub fn is_remote(&self) -> bool {
        matches!(self, Self::Remote { .. } | Self::Plugin { .. })
    }

    /// The commit, if this is in one.
    pub fn git(&self) -> Option<&GitVersion> {
        match self {
            Self::Git { version, .. } => Some(version),
            _ => None,
        }
    }

    /// This file for another program: itself, or a copy of a file in a
    /// commit. Blocks.
    pub fn file_to_compare(&self) -> Result<PathBuf, String> {
        match self {
            Self::Local(path) => Ok(path.clone()),
            Self::Git { version, path } => {
                git_tree::to_look_at(version, path, &dc_dnd::Staging::default_location())
            }
            _ => Err(crate::i18n::tr("Comparing files in archives is not supported yet").into()),
        }
    }

    /// Whether files can only be read through the file source.
    pub fn needs_source(&self) -> bool {
        self.is_remote() || self.git().is_some()
    }

    /// The key under which this folder's sorting and view are remembered
    /// (ADR-000100); none where there is nothing to say yet (a server's
    /// login directory, the list of plugins). No disk access.
    pub fn folder_key(&self) -> Option<dc_config::FolderKey> {
        use dc_config::FolderKey;
        match self {
            Self::Local(path) => Some(FolderKey::local(path)),
            Self::Archive { archive, inner } => Some(FolderKey::scoped(
                format!("archive:{}", archive.display()),
                &dc_core::slashes(inner),
            )),
            Self::Remote { server, path } => (!path.as_os_str().is_empty())
                .then(|| FolderKey::scoped(format!("server:{server}"), &dc_core::slashes(path))),
            Self::Plugin { name, path } => (!name.is_empty())
                .then(|| FolderKey::scoped(format!("wfx:{name}"), &dc_core::slashes(path))),
            // The same for all commits.
            Self::Git { version, path } => Some(FolderKey::scoped(
                format!("git:{}", version.root.display()),
                &dc_core::slashes(path),
            )),
        }
    }

    /// The file system plugin's name, if this is in one.
    pub fn plugin(&self) -> Option<&str> {
        match self {
            Self::Plugin { name, .. } if !name.is_empty() => Some(name),
            _ => None,
        }
    }

    /// Whether this is the first folder of a file system plugin.
    pub fn is_plugin_root(&self) -> bool {
        self.plugin().is_some() && self.source_path().parent().is_none()
    }

    /// Where plugins can tell more about the files here (plugin columns).
    pub fn values_place(&self) -> Option<crate::content::Place> {
        use crate::content::Place;
        match self {
            Self::Local(dir) => Some(Place::Local(dir.clone())),
            Self::Plugin { name, path } if !name.is_empty() => Some(Place::Plugin {
                name: name.clone(),
                dir: path.clone(),
            }),
            _ => None,
        }
    }

    /// Whether both are read through the same file source.
    pub fn same_source(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Local(_), Self::Local(_)) => true,
            (Self::Archive { archive: a, .. }, Self::Archive { archive: b, .. }) => a == b,
            (Self::Remote { server: a, .. }, Self::Remote { server: b, .. }) => a == b,
            (Self::Plugin { name: a, .. }, Self::Plugin { name: b, .. }) => a == b,
            (Self::Git { version: a, .. }, Self::Git { version: b, .. }) => a == b,
            _ => false,
        }
    }

    /// `path` in the same archive, server or plugin, or on the local disk.
    pub fn at(&self, path: PathBuf) -> Self {
        let mut location = self.clone();
        match &mut location {
            Self::Local(old)
            | Self::Archive { inner: old, .. }
            | Self::Remote { path: old, .. }
            | Self::Plugin { path: old, .. }
            | Self::Git { path: old, .. } => *old = path,
        }
        location
    }

    /// The archive root of `archive`.
    pub fn archive_root(archive: PathBuf) -> Self {
        Self::Archive {
            archive,
            inner: PathBuf::from("/"),
        }
    }

    /// The path handed to the file source's `list`.
    pub fn source_path(&self) -> &Path {
        match self {
            Self::Local(path) => path,
            Self::Archive { inner, .. } => inner,
            Self::Remote { path, .. } | Self::Plugin { path, .. } | Self::Git { path, .. } => path,
        }
    }

    /// The parent location, and the name to put the cursor on there. `None`
    /// at the root of the file system.
    pub fn parent(&self) -> Option<(Self, OsString)> {
        match self {
            Self::Local(path) => {
                let name = path.file_name()?.to_owned();
                Some((Self::Local(path.parent()?.to_owned()), name))
            }
            Self::Archive { archive, inner } => match (inner.parent(), inner.file_name()) {
                (Some(parent), Some(name)) => Some((
                    Self::Archive {
                        archive: archive.clone(),
                        inner: parent.to_owned(),
                    },
                    name.to_owned(),
                )),
                // The archive root: back to the directory holding the archive.
                _ => crate::copies::origin(archive).or_else(|| {
                    Some((
                        Self::Local(archive.parent()?.to_owned()),
                        archive.file_name()?.to_owned(),
                    ))
                }),
            },
            Self::Remote { server, path } => Some((
                Self::Remote {
                    server: server.clone(),
                    path: path.parent()?.to_owned(),
                },
                path.file_name()?.to_owned(),
            )),
            Self::Plugin { name, path } => match (path.parent(), path.file_name()) {
                (Some(parent), Some(file)) => Some((
                    Self::Plugin {
                        name: name.clone(),
                        path: parent.to_owned(),
                    },
                    file.to_owned(),
                )),
                // A plugin's top folder: back to the list of plugins.
                _ if !name.is_empty() => Some((Self::plugin_list(), name.into())),
                _ => None,
            },
            Self::Git { version, path } => match (path.parent(), path.file_name()) {
                (Some(parent), Some(name)) => Some((self.at(parent.to_owned()), name.to_owned())),
                // Back to the working folder.
                _ => Some((Self::Local(version.root.clone()), OsString::new())),
            },
        }
    }

    /// The parts of the path bar, outermost first: each label with the
    /// location a click on it goes to (`/`, `home`, `me`, `a.zip`, `dir`).
    pub fn segments(&self) -> Vec<(String, Location)> {
        let mut parts = Vec::new();
        let mut current = self.clone();
        while let Some((parent, name)) = current.parent() {
            if current.git().is_some() && parent.git().is_none() {
                break;
            }
            parts.push((name.to_string_lossy().into_owned(), current));
            current = parent;
        }
        let root = match &current {
            Self::Local(path) => path.display().to_string(),
            Self::Archive { archive, .. } => format!("{}/", archive.display()),
            Self::Remote { server, .. } => format!("{server}/"),
            Self::Plugin { .. } => PLUGIN_SCHEME.to_owned(),
            Self::Git { version, .. } => format!("{version}/"),
        };
        parts.push((root, current));
        parts.reverse();
        parts
    }

    /// What stands before the last part of this path in the path bar.
    pub fn separator(&self) -> &'static str {
        match self {
            Self::Local(_) => std::path::MAIN_SEPARATOR_STR,
            Self::Archive { inner, .. } if inner.parent().is_none() => {
                std::path::MAIN_SEPARATOR_STR
            }
            _ => "/",
        }
    }

    /// This place as text, ready for a name behind it.
    pub fn with_separator(&self) -> String {
        let mut text = self.to_string();
        let separator = match self {
            Self::Local(_) => std::path::MAIN_SEPARATOR,
            _ => '/',
        };
        if !text.ends_with(['/', separator]) {
            text.push(separator);
        }
        text
    }

    /// The root of the file system or archive this location is in.
    pub fn root(&self) -> Self {
        match self {
            Self::Local(path) => Self::Local(
                path.ancestors()
                    .last()
                    .map(Path::to_owned)
                    .unwrap_or_else(|| PathBuf::from("/")),
            ),
            Self::Archive { archive, .. } => Self::archive_root(archive.clone()),
            Self::Remote { server, .. } => Self::Remote {
                server: server.clone(),
                path: "/".into(),
            },
            Self::Plugin { name, .. } => Self::plugin_root(name.clone()),
            Self::Git { .. } => self.at("/".into()),
        }
    }

    /// The place outside of archives that are in archives or other places
    /// which had to be copied here to be shown.
    pub fn outermost(&self) -> Self {
        let mut current = self.clone();
        while let Self::Archive { archive, .. } = &current
            && let Some((dir, _)) = crate::copies::origin(archive)
        {
            current = dir;
        }
        current
    }

    /// The subdirectory `name`.
    pub fn child(&self, name: &OsStr) -> Self {
        match self {
            Self::Local(path) => Self::Local(path.join(name)),
            Self::Archive { archive, inner } => Self::Archive {
                archive: archive.clone(),
                inner: inner.join(name),
            },
            Self::Remote { server, path } => Self::Remote {
                server: server.clone(),
                path: path.join(name),
            },
            // The list's entries are the plugins.
            Self::Plugin { name: plugin, .. } if plugin.is_empty() => {
                Self::plugin_root(name.to_string_lossy().into_owned())
            }
            Self::Plugin { name: plugin, path } => Self::Plugin {
                name: plugin.clone(),
                path: path.join(name),
            },
            Self::Git { path, .. } => self.at(path.join(name)),
        }
    }

    /// The full path of entry `name` as the source names it (local path, or
    /// path inside the archive).
    pub fn entry_path(&self, name: &OsStr) -> PathBuf {
        self.source_path().join(name)
    }

    /// The local directory, if this is one.
    pub fn local_dir(&self) -> Option<&Path> {
        match self {
            Self::Local(path) => Some(path),
            _ => None,
        }
    }

    /// Opens the file source for this location. Blocking for archives
    /// (reads the file's header); call on a worker thread.
    pub fn open_source(&self) -> Result<Arc<dyn FileSource>, SourceError> {
        Ok(match self {
            Self::Local(_) => Arc::new(LocalFileSource),
            Self::Archive { archive, .. } => crate::archives::open(archive)?,
            // Connects with the first listing.
            Self::Remote { server, .. } => Arc::new(RemoteFileSource::new(
                Network::global().clone(),
                server.clone(),
            )),
            // Loads the plugin with the first listing.
            Self::Plugin { name, .. } => crate::file_systems::open(name)?,
            Self::Git { version, .. } => git_tree::open(version)?,
        })
    }

    /// What `text` most likely is, going by the names alone. For places
    /// that are only looked at later.
    pub fn guess(text: &str, base: &Location) -> Self {
        if let Ok(remote) = Self::parse_url(text) {
            return remote;
        }
        let path = match base {
            Location::Local(dir) => normalize(&dir.join(text.trim())),
            _ => normalize(Path::new(text.trim())),
        };
        let archive = path
            .ancestors()
            .filter(|p| p.file_name().is_some_and(crate::archives::is_archive))
            .last();
        match archive {
            Some(archive) => Self::Archive {
                archive: archive.to_owned(),
                inner: Path::new("/").join(path.strip_prefix(archive).unwrap_or(&path)),
            },
            None => Self::Local(path),
        }
    }

    /// This place as it is on the disk (a folder named like an archive is
    /// a folder), or the nearest one around it that exists (upstream
    /// `GetDeepestExistingPath`). Blocks.
    pub fn existing(self) -> Option<Self> {
        let base = Self::Local("/".into());
        let mut place = Some(self);
        while let Some(here) = place {
            let there = match &here {
                Self::Git { version, path } => {
                    let snapshot = git_tree::snapshot(version);
                    snapshot.is_ok_and(|snapshot| snapshot.is_folder(path))
                }
                _ => true,
            };
            if there && let Some(found) = Self::parse(&here.to_string(), &base) {
                return Some(found);
            }
            place = here.parent().map(|(parent, _)| parent);
        }
        None
    }

    /// [`Location::parse`], but a place that takes longer than two seconds
    /// (a dead network mount) is guessed. Blocks that long at most.
    pub fn parse_soon(text: &str, base: &Location) -> Option<Self> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let (typed, from) = (text.to_owned(), base.clone());
        std::thread::Builder::new()
            .name("lookup".into())
            .spawn(move || sender.send(Self::parse(&typed, &from)))
            .ok()?;
        receiver
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap_or_else(|_| Some(Self::guess(text, base)))
    }

    /// Reads a path typed by the user (path bar, `cd` on the command line),
    /// relative to `base`: `~` is the home directory, `..` is resolved
    /// textually, and a path that runs through an archive file becomes an
    /// archive location. On a server, a relative path is taken as it is;
    /// an absolute one is always local. Checks the file system: never call
    /// it on the UI thread ([`off_ui`]).
    pub fn parse(text: &str, base: &Location) -> Option<Self> {
        Self::parse_outer(text, base).map(crate::copies::resolve)
    }

    fn parse_outer(text: &str, base: &Location) -> Option<Self> {
        let text = text.trim();
        if let Location::Archive { archive, .. } = base
            && !names_local(text)
            && !is_url(text)
            && crate::copies::origin(archive).is_some()
        {
            // `..` may lead out of the copy.
            let mut location = base.clone();
            for component in Path::new(text).components() {
                location = match component {
                    Component::ParentDir => location.parent()?.0,
                    Component::Normal(name) => location.child(name),
                    _ => location,
                };
            }
            return Some(location);
        }
        if is_url(text) {
            return Self::parse_url(text).ok();
        }
        if let Location::Remote { server, path } = base
            && !names_local(text)
        {
            return Some(Self::Remote {
                server: server.clone(),
                path: normalize(&path.join(text)),
            });
        }
        if let Location::Plugin { name, path } = base
            && !name.is_empty()
            && !names_local(text)
        {
            return Some(Self::Plugin {
                name: name.clone(),
                path: normalize(&path.join(text)),
            });
        }
        if let Location::Git { path, .. } = base
            && !names_local(text)
        {
            return Some(base.at(normalize(&path.join(text))));
        }
        let expanded = if text == "~" {
            home_dir()?
        } else if let Some(rest) = text.strip_prefix("~/") {
            home_dir()?.join(rest)
        } else if cfg!(windows) && text.len() == 2 && text.ends_with(':') {
            // Not the folder that a shell would remember for the drive.
            PathBuf::from(format!("{text}\\"))
        } else {
            PathBuf::from(text)
        };
        let joined = if expanded.is_absolute() {
            expanded
        } else {
            match base {
                Location::Local(dir) => dir.join(expanded),
                Location::Archive { archive, inner } => {
                    // Relative to a directory inside the archive.
                    let mut full = archive.clone();
                    full.push(inner.strip_prefix("/").unwrap_or(inner));
                    full.join(expanded)
                }
                // `~user` is nothing we know.
                _ => return None,
            }
        };
        let path = normalize(&joined);
        if path.is_dir() {
            return Some(Self::Local(path));
        }
        // Find the longest prefix that is an archive file.
        for prefix in path.ancestors() {
            if prefix.is_dir() {
                return None;
            }
            if prefix.is_file() && crate::archives::is_archive(prefix.file_name()?) {
                let rest = path.strip_prefix(prefix).ok()?;
                return Some(Self::Archive {
                    archive: prefix.to_owned(),
                    inner: Path::new("/").join(rest),
                });
            }
        }
        None
    }
}

impl fmt::Display for Location {
    /// Upstream style: an archive path continues after the archive name.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(path) => write!(f, "{}", path.display()),
            Self::Archive { archive, inner } => {
                let inner = inner.strip_prefix("/").unwrap_or(inner);
                match crate::copies::origin(archive) {
                    // As if it were a folder there.
                    Some((dir, name)) => write!(f, "{}/", dir.child(&name))?,
                    None => write!(f, "{}/", archive.display())?,
                }
                f.write_str(&dc_core::slashes(inner))
            }
            Self::Remote { server, path } => write!(f, "{server}{}", dc_core::slashes(path)),
            Self::Plugin { name, .. } if name.is_empty() => f.write_str(PLUGIN_SCHEME),
            Self::Plugin { name, path } => {
                write!(f, "{PLUGIN_SCHEME}{name}{}", dc_core::slashes(path))
            }
            Self::Git { version, path } => write!(f, "{version}{}", dc_core::slashes(path)),
        }
    }
}

/// Resolves `.` and `..` without touching the file system.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if out.file_name().is_some() {
                    out.pop();
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// `$HOME`; `C:\Users\name` on Windows.
pub fn home_dir() -> Option<PathBuf> {
    std::env::home_dir().filter(|home| !home.as_os_str().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_keys_separate_places_and_stop_at_each_root() {
        let local = Location::Local("/home/me/".into()).folder_key().unwrap();
        assert_eq!(
            local,
            Location::Local("/home/me".into()).folder_key().unwrap()
        );
        let zip = |inner: &str| Location::Archive {
            archive: "/home/me/a.zip".into(),
            inner: inner.into(),
        };
        let inside = zip("/x").folder_key().unwrap();
        // Same path text, different place: never equal, and the archive's
        // parent chain ends in the archive, not in the folder around it.
        assert_ne!(inside, Location::Local("/x".into()).folder_key().unwrap());
        assert_ne!(
            inside,
            Location::Local("/home/me/a.zip/x".into())
                .folder_key()
                .unwrap()
        );
        assert_eq!(inside.parent(), zip("/").folder_key());
        assert_eq!(zip("/").folder_key().unwrap().parent(), None);
        // The plugin list and a not yet known login directory have no key.
        assert!(
            Location::Plugin {
                name: String::new(),
                path: "/".into()
            }
            .folder_key()
            .is_none()
        );
        let wfx = |name: &str| Location::Plugin {
            name: name.into(),
            path: "/a".into(),
        };
        assert_ne!(wfx("one").folder_key(), wfx("two").folder_key());
    }

    #[test]
    fn segments() {
        let labels = |l: &Location| l.segments().into_iter().map(|(t, _)| t).collect::<Vec<_>>();
        let local = Location::Local("/home/me/tmp".into());
        assert_eq!(labels(&local), ["/", "home", "me", "tmp"]);
        assert_eq!(local.segments()[2].1, Location::Local("/home/me".into()));
        let archive = Location::Archive {
            archive: "/d/a.zip".into(),
            inner: "/x/y".into(),
        };
        assert_eq!(labels(&archive), ["/", "d", "a.zip", "x", "y"]);
        assert_eq!(
            archive.segments()[2].1,
            Location::Archive {
                archive: "/d/a.zip".into(),
                inner: "/".into()
            }
        );
    }

    #[test]
    fn parent_of_archive_root_is_the_containing_directory() {
        let root = Location::archive_root("/data/a.zip".into());
        let (parent, focus) = root.parent().unwrap();
        assert_eq!(parent, Location::Local("/data".into()));
        assert_eq!(focus, "a.zip");

        let sub = root.child(OsStr::new("dir"));
        assert_eq!(sub.to_string(), "/data/a.zip/dir");
        let (up, focus) = sub.parent().unwrap();
        assert_eq!(up, root);
        assert_eq!(focus, "dir");
        assert!(Location::Local("/".into()).parent().is_none());
    }

    #[test]
    fn parse_finds_directories_and_archives() {
        let dir = tempfile::tempdir().unwrap();
        let base = Location::Local(dir.path().to_owned());
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("a.zip"), b"").unwrap();
        std::fs::write(dir.path().join("plain.txt"), b"").unwrap();

        assert_eq!(
            Location::parse("sub/../sub", &base),
            Some(Location::Local(dir.path().join("sub")))
        );
        assert_eq!(
            Location::parse("a.zip/x/y", &base),
            Some(Location::Archive {
                archive: dir.path().join("a.zip"),
                inner: "/x/y".into()
            })
        );
        assert_eq!(
            Location::parse("a.zip", &base),
            Some(Location::archive_root(dir.path().join("a.zip")))
        );
        assert_eq!(Location::parse("plain.txt", &base), None);
        assert_eq!(Location::parse("missing", &base), None);
    }

    #[test]
    fn servers() {
        let home = Location::parse_url("sftp://me@h").unwrap();
        assert_eq!(home.to_string(), "sftp://me@h");
        assert!(home.parent().is_none());
        let www = Location::parse_url("sftp://me@h:2222/srv/www/").unwrap();
        assert_eq!(www.to_string(), "sftp://me@h:2222/srv/www");
        let labels: Vec<_> = www.segments().into_iter().map(|(t, _)| t).collect();
        assert_eq!(labels, ["sftp://me@h:2222/", "srv", "www"]);
        assert!(www.root().parent().is_none());
        assert!(www.same_source(&www.root()) && !www.same_source(&home));

        // Relative to the server, without looking; absolute is local.
        let up = Location::parse("../x y", &www).unwrap();
        assert_eq!(up.to_string(), "sftp://me@h:2222/srv/x y");
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        assert_eq!(
            Location::parse(root, &www),
            Some(Location::Local(root.into()))
        );
        assert_eq!(Location::parse("ftp://h/a", &www).unwrap().to_string(), {
            let (server, _) = Server::parse_url("ftp://h").unwrap();
            format!("{server}/a")
        });
        let err = Location::parse_url("sftp://me:secret@h/").unwrap_err();
        assert!(!err.contains("secret"));
        assert!(!is_url("/a://b") && !is_url("plain") && is_url("http://x"));
    }

    #[test]
    fn normalize_resolves_dots() {
        assert_eq!(normalize(Path::new("/a/./b/../c")), PathBuf::from("/a/c"));
        assert_eq!(normalize(Path::new("/..")), PathBuf::from("/"));
    }

    #[test]
    fn a_missing_place_gives_the_nearest_one() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        std::fs::create_dir_all(root.join("a/looks.zip")).unwrap();
        let local = |path: &str| Location::Local(root.join(path));
        let base = Location::Local("/".into());
        let guess = |path: &str| Location::guess(&root.join(path).to_string_lossy(), &base);

        assert_eq!(guess("a").existing(), Some(local("a")));
        assert_eq!(guess("a/gone/deeper").existing(), Some(local("a")));
        // A folder named like an archive, and an archive that is gone.
        assert_eq!(guess("a/looks.zip").existing(), Some(local("a/looks.zip")));
        assert_eq!(guess("a/gone.zip/in/side").existing(), Some(local("a")));
    }
}
