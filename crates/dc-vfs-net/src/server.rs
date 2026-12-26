// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Server addresses (`sftp://user@host:port/path`) and how to log in.

use std::{
    ffi::OsString,
    fmt,
    path::{Component, Path, PathBuf},
};

/// How to talk to a server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Protocol {
    /// SSH file transfer.
    #[default]
    Sftp,
    /// Files over an SSH shell, for servers without SFTP (upstream
    /// `OnlySCP`).
    Scp,
    /// Plain FTP: nothing is encrypted.
    Ftp,
    /// FTP that switches to TLS before the login (upstream `AutoTLS`).
    FtpTls,
    /// FTP inside TLS from the start (upstream `FullSSL`).
    FtpsImplicit,
    /// Windows shares, SMB 2 and 3.
    Smb,
}

impl Protocol {
    /// All of them, in the order forms list them.
    pub const ALL: [Self; 6] = [
        Self::Sftp,
        Self::Scp,
        Self::Ftp,
        Self::FtpTls,
        Self::FtpsImplicit,
        Self::Smb,
    ];

    /// The URL scheme (`ftpes` and `ftps` as FileZilla uses them).
    pub fn scheme(self) -> &'static str {
        match self {
            Self::Sftp => "sftp",
            Self::Scp => "scp",
            Self::Ftp => "ftp",
            Self::FtpTls => "ftpes",
            Self::FtpsImplicit => "ftps",
            Self::Smb => "smb",
        }
    }

    /// The protocol of a URL scheme.
    pub fn from_scheme(scheme: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|p| p.scheme().eq_ignore_ascii_case(scheme))
    }

    /// Whether it logs in over SSH.
    pub fn is_ssh(self) -> bool {
        matches!(self, Self::Sftp | Self::Scp)
    }

    /// Whether it is one of the kinds of FTP.
    pub fn is_ftp(self) -> bool {
        matches!(self, Self::Ftp | Self::FtpTls | Self::FtpsImplicit)
    }

    /// The port used when none is given.
    pub fn default_port(self) -> u16 {
        match self {
            Self::Sftp | Self::Scp => 22,
            Self::Ftp | Self::FtpTls => 21,
            Self::FtpsImplicit => 990,
            Self::Smb => 445,
        }
    }
}

/// One account on one server: what a connection belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Server {
    /// The protocol.
    pub protocol: Protocol,
    /// Host name or address (IPv6 without brackets).
    pub host: String,
    /// Port.
    pub port: u16,
    /// User name; never empty ([`Server::new`] fills in the default).
    pub user: String,
}

impl Server {
    /// A server; `port` 0 and an empty `user` give the defaults: the login
    /// name, or `anonymous` for FTP.
    pub fn new(protocol: Protocol, host: &str, port: u16, user: &str) -> Self {
        let user = match (user, protocol) {
            ("", protocol) if !protocol.is_ftp() => ["USER", "LOGNAME", "USERNAME"]
                .iter()
                .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
                .unwrap_or_else(|| "root".into()),
            ("", _) => "anonymous".into(),
            (user, _) => user.into(),
        };
        Self {
            protocol,
            host: host.trim_matches(['[', ']']).to_ascii_lowercase(),
            port: if port == 0 {
                protocol.default_port()
            } else {
                port
            },
            user,
        }
    }

    /// Reads `scheme://[user@]host[:port][/path]`. The path is `None` when
    /// the URL has none (start in the login directory). It is taken
    /// literally, as [`fmt::Display`] of a location writes it: no `%41`
    /// escapes. A password in the URL is refused: it would end up in
    /// histories and the settings.
    pub fn parse_url(text: &str) -> Option<(Self, Option<PathBuf>)> {
        let (scheme, rest) = text.trim().split_once("://")?;
        let protocol = Protocol::from_scheme(scheme)?;
        let (authority, path) = match rest.find('/') {
            Some(slash) => (&rest[..slash], Some(&rest[slash..])),
            None => (rest, None),
        };
        // The host part follows the URL rules; the crate checks it.
        let url = url::Url::parse(&format!("ftp://{authority}/")).ok()?;
        if url.password().is_some() {
            return None;
        }
        let host = url.host_str().filter(|h| !h.is_empty())?;
        let user = match authority.rsplit_once('@') {
            Some((user, _)) => decode(user),
            None => String::new(),
        };
        // `Url` drops the port it knows as ftp's default.
        let port = authority
            .rsplit_once(':')
            .and_then(|(_, port)| port.parse().ok())
            .filter(|_| !authority.ends_with(']'))
            .unwrap_or(0);
        Some((
            Self::new(protocol, host, port, &user),
            path.map(|p| normalize(Path::new(p))),
        ))
    }

    /// `host` or `host:port` when the port is not the default.
    pub fn host_port(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if self.port == self.protocol.default_port() {
            host
        } else {
            format!("{host}:{}", self.port)
        }
    }
}

/// `sftp://user@host:port`, without a slash at the end.
impl fmt::Display for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let user = self
            .user
            .replace('%', "%25")
            .replace('@', "%40")
            .replace(':', "%3A")
            .replace('/', "%2F");
        write!(
            f,
            "{}://{user}@{}",
            self.protocol.scheme(),
            self.host_port()
        )
    }
}

/// Undoes `%41`.
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// An absolute remote path with `.` and `..` resolved as text.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for component in path.components() {
        match component {
            Component::Normal(name) => out.push(name),
            Component::ParentDir => {
                out.pop();
            }
            _ => {}
        }
    }
    out
}

/// How to log in to a server, beyond its address (upstream `TConnection`,
/// `ftpfunc.pas:33`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    /// SFTP: the private key file; without one the usual `~/.ssh/id_*`.
    pub private_key: Option<PathBuf>,
    /// SFTP: try the keys of the SSH agent first.
    pub use_agent: bool,
    /// FTP: the client opens the data connections (else the server does).
    pub passive: bool,
    /// FTP: character set of file names (a WHATWG label), empty for UTF-8.
    pub encoding: String,
    /// FTP: commands sent after the login.
    pub init_commands: Vec<String>,
    /// FTP: ask for hidden files too (`LIST -a`).
    pub show_hidden: bool,
    /// The proxy's URL ([`crate::Proxy::parse_url`]); empty for none.
    pub proxy: String,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            private_key: None,
            use_agent: true,
            passive: true,
            encoding: String::new(),
            init_commands: Vec::new(),
            show_hidden: true,
            proxy: String::new(),
        }
    }
}

/// The bytes of a remote path: always `/`-separated.
pub(crate) fn path_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().replace('\\', "/").into_bytes()
    }
}

/// A name the server sent.
pub(crate) fn os_string(bytes: Vec<u8>) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt as _;
        OsString::from_vec(bytes)
    }
    #[cfg(not(unix))]
    {
        String::from_utf8_lossy(&bytes).into_owned().into()
    }
}

/// Whether a server may name an entry like this: one plain component.
/// Anything else (`..`, `a/b`) could make a download write elsewhere.
pub(crate) fn is_plain_name(name: &std::ffi::OsStr) -> bool {
    let path = Path::new(name);
    path.file_name() == Some(name)
        && path.components().count() == 1
        && !name.as_encoded_bytes().contains(&0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_round_trip() {
        for (text, server, path) in [
            (
                "sftp://me@example.org/srv/a b",
                Server::new(Protocol::Sftp, "example.org", 22, "me"),
                Some("/srv/a b"),
            ),
            (
                "ftp://me@example.org:2121",
                Server::new(Protocol::Ftp, "example.org", 2121, "me"),
                None,
            ),
            (
                "ftpes://a%40b@[::1]:2100/x",
                Server::new(Protocol::FtpTls, "::1", 2100, "a@b"),
                Some("/x"),
            ),
        ] {
            let parsed = Server::parse_url(text).unwrap();
            assert_eq!(parsed, (server.clone(), path.map(PathBuf::from)), "{text}");
            let shown = format!("{server}{}", path.unwrap_or(""));
            assert_eq!(shown, text);
        }
    }

    #[test]
    fn defaults_and_dots() {
        let (server, path) = Server::parse_url("FTP://Example.ORG/a/../b/./c%41").unwrap();
        assert_eq!((server.port, server.user.as_str()), (21, "anonymous"));
        assert_eq!(server.host, "example.org");
        assert_eq!(path.unwrap(), Path::new("/b/c%41"));
        let (server, _) = Server::parse_url("ftps://h").unwrap();
        assert_eq!(server.port, 990);
        let (server, _) = Server::parse_url("sftp://u@[::1]").unwrap();
        assert_eq!((server.host.as_str(), server.port), ("::1", 22));
        assert_eq!(server.to_string(), "sftp://u@[::1]");
    }

    #[test]
    fn bad_urls() {
        for text in [
            "http://host/",
            "sftp:///path",
            "/local",
            "sftp://u:secret@host/",
            "sftp://",
        ] {
            assert_eq!(Server::parse_url(text), None, "{text}");
        }
    }

    #[test]
    fn names_must_be_one_component() {
        for (name, plain) in [
            ("a b", true),
            ("...", true),
            ("..", false),
            (".", false),
            ("a/b", false),
            ("/a", false),
            ("a/", false),
            ("", false),
        ] {
            assert_eq!(is_plain_name(name.as_ref()), plain, "{name:?}");
        }
    }
}
