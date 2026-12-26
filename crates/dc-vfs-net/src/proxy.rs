// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Reaching a server through a proxy (upstream `ftpproxy.pas`): SOCKS 4a
//! and 5, and HTTP `CONNECT`. The proxy looks up the server's name, so no
//! DNS question about it leaves this machine.

use std::{fmt, io, net::IpAddr};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpStream,
};

/// What the proxy speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyKind {
    /// SOCKS 4a; knows a user name, but no password.
    Socks4,
    /// SOCKS 5.
    Socks5,
    /// HTTP `CONNECT`.
    Http,
}

/// A proxy, written `socks5://user@host:port`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proxy {
    /// Its protocol.
    pub kind: ProxyKind,
    /// Host name or address (IPv6 without brackets).
    pub host: String,
    /// Port.
    pub port: u16,
    /// User name; empty for none.
    pub user: String,
}

impl Proxy {
    /// Reads `socks4://`, `socks5://` or `http://` `[user@]host[:port]`. A
    /// password is refused, as in a server's address: it is asked for.
    pub fn parse_url(text: &str) -> Option<Self> {
        let text = text.trim().trim_end_matches('/');
        let (scheme, rest) = text.split_once("://")?;
        let (kind, port) = match scheme.to_ascii_lowercase().as_str() {
            "socks4" | "socks4a" => (ProxyKind::Socks4, 1080),
            "socks5" | "socks5h" | "socks" => (ProxyKind::Socks5, 1080),
            "http" => (ProxyKind::Http, 8080),
            _ => return None,
        };
        if rest.contains('/') {
            return None;
        }
        // The rules for host, port and user are those of a server.
        let (server, _) = crate::Server::parse_url(&format!("ftp://{rest}"))?;
        let user = rest.contains('@').then_some(server.user);
        let given = rest.rsplit('@').next()?.trim_end_matches(']');
        let port_given = given.rsplit_once(':').is_some_and(|(_, port)| {
            !rest.ends_with(']') && port.parse::<u16>().is_ok_and(|port| port != 0)
        });
        Some(Self {
            kind,
            host: server.host,
            port: if port_given { server.port } else { port },
            user: user.unwrap_or_default(),
        })
    }

    /// Whether it wants a password for its user.
    pub(crate) fn needs_password(&self) -> bool {
        !self.user.is_empty() && self.kind != ProxyKind::Socks4
    }
}

/// As people write it; the user is left as it is.
impl fmt::Display for Proxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scheme = match self.kind {
            ProxyKind::Socks4 => "socks4",
            ProxyKind::Socks5 => "socks5",
            ProxyKind::Http => "http",
        };
        write!(f, "{scheme}://")?;
        if !self.user.is_empty() {
            write!(f, "{}@", self.user)?;
        }
        write!(f, "{}:{}", bracketed(&self.host), self.port)
    }
}

fn bracketed(host: &str) -> String {
    match host.contains(':') {
        true => format!("[{host}]"),
        false => host.to_owned(),
    }
}

/// A proxy with the password for it.
#[derive(Clone)]
pub(crate) struct Tunnel {
    pub proxy: Proxy,
    pub password: String,
}

fn refused(why: impl fmt::Display) -> io::Error {
    io::Error::other(format!("proxy: {why}"))
}

fn bad_login() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "proxy: the login was refused",
    )
}

/// One length byte and the text, as SOCKS wants it.
fn short(text: &str) -> io::Result<Vec<u8>> {
    let len = u8::try_from(text.len()).map_err(|_| refused("name or password too long"))?;
    Ok([&[len], text.as_bytes()].concat())
}

impl Tunnel {
    /// Asks the proxy at the other end of `stream` for a connection to
    /// `host`; afterwards `stream` is that connection.
    pub async fn open(&self, stream: &mut TcpStream, host: &str, port: u16) -> io::Result<()> {
        match self.proxy.kind {
            ProxyKind::Socks4 => self.socks4(stream, host, port).await,
            ProxyKind::Socks5 => self.socks5(stream, host, port).await,
            ProxyKind::Http => self.http(stream, host, port).await,
        }
    }

    async fn socks4(&self, stream: &mut TcpStream, host: &str, port: u16) -> io::Result<()> {
        if host.contains('\0') || self.proxy.user.contains('\0') {
            return Err(refused("this name cannot be sent"));
        }
        let mut request = vec![4, 1];
        request.extend(port.to_be_bytes());
        match host.parse() {
            Ok(IpAddr::V4(ip)) => {
                request.extend(ip.octets());
                request.extend(self.proxy.user.bytes().chain([0]));
            }
            Ok(IpAddr::V6(_)) => return Err(refused("SOCKS 4 knows no IPv6 addresses")),
            Err(_) => {
                // 4a: an impossible address, and the name at the end.
                request.extend([0, 0, 0, 1]);
                request.extend(self.proxy.user.bytes().chain([0]));
                request.extend(host.bytes().chain([0]));
            }
        }
        stream.write_all(&request).await?;
        let mut reply = [0; 8];
        stream.read_exact(&mut reply).await?;
        match (reply[0], reply[1]) {
            (0, 90) => Ok(()),
            (0, 92 | 93) => Err(bad_login()),
            (0, 91) => Err(refused(format!("no connection to {host}:{port}"))),
            _ => Err(refused("this is no SOCKS 4 proxy")),
        }
    }

    async fn socks5(&self, stream: &mut TcpStream, host: &str, port: u16) -> io::Result<()> {
        let login = self.proxy.needs_password();
        let hello: &[u8] = if login { &[5, 2, 0, 2] } else { &[5, 1, 0] };
        stream.write_all(hello).await?;
        let mut choice = [0; 2];
        stream.read_exact(&mut choice).await?;
        match choice {
            [5, 0] => {}
            [5, 2] if login => {
                let mut request = vec![1];
                request.extend(short(&self.proxy.user)?);
                request.extend(short(&self.password)?);
                stream.write_all(&request).await?;
                let mut reply = [0; 2];
                stream.read_exact(&mut reply).await?;
                if reply[1] != 0 {
                    return Err(bad_login());
                }
            }
            [5, _] if login => return Err(refused("it knows no login with a password")),
            [5, _] => return Err(refused("it wants a login: give a user name")),
            _ => return Err(refused("this is no SOCKS 5 proxy")),
        }
        let mut request = vec![5, 1, 0];
        match host.parse() {
            Ok(IpAddr::V4(ip)) => {
                request.push(1);
                request.extend(ip.octets());
            }
            Ok(IpAddr::V6(ip)) => {
                request.push(4);
                request.extend(ip.octets());
            }
            Err(_) => {
                request.push(3);
                request.extend(short(host)?);
            }
        }
        request.extend(port.to_be_bytes());
        stream.write_all(&request).await?;
        let mut reply = [0; 4];
        stream.read_exact(&mut reply).await?;
        if reply[1] != 0 {
            let why = match reply[1] {
                2 => "not allowed",
                3 => "network unreachable",
                4 => "host unreachable",
                5 => "connection refused",
                6 => "timed out",
                8 => "this kind of address is not supported",
                _ => "it failed",
            };
            return Err(refused(format!("{host}:{port}: {why}")));
        }
        // The address it uses, which nobody needs.
        let len = match reply[3] {
            1 => 4,
            4 => 16,
            3 => stream.read_u8().await?.into(),
            _ => return Err(refused("strange reply")),
        };
        stream.read_exact(&mut vec![0; len + 2]).await?;
        Ok(())
    }

    async fn http(&self, stream: &mut TcpStream, host: &str, port: u16) -> io::Result<()> {
        let target = format!("{}:{port}", bracketed(host));
        let mut request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
        if self.proxy.needs_password() {
            let login = STANDARD.encode(format!("{}:{}", self.proxy.user, self.password));
            request += &format!("Proxy-Authorization: Basic {login}\r\n");
        }
        stream.write_all((request + "\r\n").as_bytes()).await?;
        // Byte by byte: what follows the head is the server's already.
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() > 16 * 1024 {
                return Err(refused("this is no HTTP proxy"));
            }
            head.push(stream.read_u8().await?);
        }
        let head = String::from_utf8_lossy(&head);
        let status = head.lines().next().unwrap_or_default();
        let mut words = status.splitn(3, ' ');
        match (words.next(), words.next()) {
            (Some(http), Some(code)) if http.starts_with("HTTP/1.") => match code {
                _ if code.len() == 3 && code.starts_with('2') => Ok(()),
                "407" => Err(bad_login()),
                _ => Err(refused(format!("{target}: {status}"))),
            },
            _ => Err(refused("this is no HTTP proxy")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        for (text, shown) in [
            ("socks5://me@p.example:9050", "socks5://me@p.example:9050"),
            ("socks5://p.example", "socks5://p.example:1080"),
            ("HTTP://P.example/", "http://p.example:8080"),
            ("http://[::1]", "http://[::1]:8080"),
            ("socks4://[::1]:21", "socks4://[::1]:21"),
        ] {
            assert_eq!(Proxy::parse_url(text).unwrap().to_string(), shown);
        }
        for text in [
            "",
            "p.example:1080",
            "ftp://p",
            "http://u:pw@p",
            "http://p/x",
        ] {
            assert_eq!(Proxy::parse_url(text), None, "{text}");
        }
    }
}
