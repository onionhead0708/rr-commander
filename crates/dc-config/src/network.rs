// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Saved servers (upstream: the FTP plugin's connections in `wfx.ini`,
//! `doublecmd/plugins/wfx/ftp/src/ftpfunc.pas:149`). Passwords are never in
//! here; the system's keyring holds them.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Everything about servers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Network {
    /// The connection list.
    pub sites: Vec<Site>,
    /// Servers (URLs without a path) whose password is in the keyring.
    pub stored_passwords: Vec<String>,
    /// TLS certificates accepted for good.
    pub certificates: Vec<Certificate>,
}

/// A certificate that could not be verified but was accepted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Certificate {
    /// The server's URL without a path.
    pub server: String,
    /// SHA-256, hexadecimal.
    pub fingerprint: String,
}

/// A saved connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Site {
    /// What the list shows.
    pub name: String,
    /// `sftp://user@host:port/folder`; without a folder the login's.
    pub url: String,
    /// SFTP: private key file.
    pub private_key: String,
    /// SFTP: try the keys of the SSH agent.
    pub use_agent: bool,
    /// FTP: passive mode.
    pub passive: bool,
    /// FTP: character set of file names; empty for UTF-8.
    pub encoding: String,
    /// FTP: commands after the login.
    pub init_commands: Vec<String>,
    /// FTP: ask for hidden files.
    pub show_hidden: bool,
    /// The proxy to go through, `socks5://user@host:port` (or `socks4`,
    /// `http`); empty for none.
    pub proxy: String,
}

impl Default for Site {
    fn default() -> Self {
        Self {
            name: String::new(),
            url: String::new(),
            private_key: String::new(),
            use_agent: true,
            passive: true,
            encoding: String::new(),
            init_commands: Vec::new(),
            show_hidden: true,
            proxy: String::new(),
        }
    }
}

/// `user` as it stands in a URL.
fn escaped(user: &str) -> String {
    let user = user.replace('%', "%25").replace('@', "%40");
    user.replace(':', "%3A").replace('/', "%2F")
}

/// Reads the connections from the text of a `wfx.ini`. Passwords (which
/// upstream stores in plain Base64 or under its master password) are left
/// behind; the second value has remarks.
pub fn import_wfx_ini(text: &str) -> (Vec<Site>, Vec<String>) {
    let mut section = String::new();
    let mut values: HashMap<String, &str> = HashMap::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.to_ascii_lowercase();
        } else if section == "ftp"
            && !line.starts_with(';')
            && let Some((key, value)) = line.split_once('=')
        {
            // Like `TIniFile`: the first one wins.
            values
                .entry(key.trim().to_ascii_lowercase())
                .or_insert(value.trim());
        }
    }
    // Upstream `LoadProxyList`; their passwords stay behind as well.
    let mut proxies: HashMap<&str, String> = HashMap::new();
    let count = values.get("proxycount").and_then(|n| n.parse().ok());
    for index in 1..=count.unwrap_or(0usize).min(1000) {
        let get = |key: &str| {
            let key = format!("proxy{index}{key}");
            values.get(&key).copied().unwrap_or("")
        };
        let scheme = match get("type") {
            "1" => "socks4",
            "2" => "socks5",
            "3" => "http",
            _ => continue,
        };
        let mut url = format!("{scheme}://");
        if !get("user").is_empty() {
            url.push_str(&format!("{}@", escaped(get("user"))));
        }
        url.push_str(get("host"));
        if !get("port").is_empty() {
            url.push_str(&format!(":{}", get("port")));
        }
        proxies.insert(get("id"), url);
    }
    let mut sites = Vec::new();
    let mut warnings = Vec::new();
    let count: usize = values
        .get("connectioncount")
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    for index in 1..=count.min(10_000) {
        let get = |key: &str| {
            let key = format!("connection{index}{key}").to_ascii_lowercase();
            values.get(&key).copied().unwrap_or("")
        };
        let flag = |key: &str, default: bool| match get(key) {
            "" => default,
            // Lazarus writes 0 and 1.
            value => value == "1" || value.eq_ignore_ascii_case("true"),
        };
        let host = get("Host");
        if host.is_empty() {
            continue;
        }
        let name = match get("Name") {
            "" => host,
            name => name,
        };
        let scheme = if flag("OpenSSH", false) {
            if flag("OnlySCP", false) {
                "scp"
            } else {
                "sftp"
            }
        } else if flag("FullSSL", false) {
            "ftps"
        } else if flag("AutoTLS", false) {
            "ftpes"
        } else {
            "ftp"
        };
        let proxy = match get("Proxy") {
            "" => String::new(),
            id => proxies.get(id).cloned().unwrap_or_else(|| {
                warnings.push(format!("{name}: its proxy is not in the list"));
                String::new()
            }),
        };
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        let mut url = format!("{scheme}://");
        if !get("UserName").is_empty() {
            url.push_str(&escaped(get("UserName")));
            url.push('@');
        }
        url.push_str(&host);
        if !get("Port").is_empty() {
            url.push_str(&format!(":{}", get("Port")));
        }
        let path = get("Path");
        if !path.is_empty() {
            if !path.starts_with('/') {
                url.push('/');
            }
            url.push_str(path);
        }
        let encoding = match get("Encoding").to_ascii_lowercase().as_str() {
            "" | "auto" | "utf-8" | "utf8" => String::new(),
            // Lazarus' names: `cp1252`, `iso88591`.
            other => match other.strip_prefix("cp") {
                Some(page) if page.len() == 4 => format!("windows-{page}"),
                Some(page) => format!("ibm{page}"),
                None => other.to_owned(),
            },
        };
        sites.push(Site {
            name: name.to_owned(),
            url,
            private_key: get("PrivateKey").to_owned(),
            use_agent: true,
            passive: flag("PassiveMode", true),
            encoding,
            init_commands: get("InitCommands")
                .split(';')
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_owned)
                .collect(),
            show_hidden: flag("ShowHiddenItems", true),
            proxy,
        });
    }
    (sites, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connections_of_the_ftp_plugin() {
        let text = "[General]\nConnectionCount=9\n[FTP]\nConnectionCount=3\n\
            Connection1Name=Work\nConnection1Path=/srv/www\nConnection1Host=example.org\n\
            Connection1Port=2222\nConnection1UserName=me\nConnection1Password=c2VjcmV0\n\
            Connection1OpenSSH=1\nConnection1PrivateKey=/k/id\n\
            Connection2Host=old.example.org\nConnection2AutoTLS=1\nConnection2PassiveMode=0\n\
            Connection2Encoding=cp1251\nConnection2InitCommands=SITE UMASK 022; NOOP\n\
            Connection3Name=empty\nConnection1Proxy=out\nProxyCount=1\nProxy1ID=out\n\
            Proxy1Type=2\nProxy1Host=p.example.org\nProxy1Port=9050\nProxy1User=u@x\n\
            Proxy1Password=c2VjcmV0\n";
        let (sites, warnings) = import_wfx_ini(text);
        assert!(warnings.is_empty());
        assert_eq!(sites.len(), 2);
        assert_eq!(sites[0].name, "Work");
        assert_eq!(sites[0].url, "sftp://me@example.org:2222/srv/www");
        assert_eq!(sites[0].private_key, "/k/id");
        assert_eq!(sites[1].name, "old.example.org");
        assert_eq!(sites[1].url, "ftpes://old.example.org");
        assert_eq!(sites[0].proxy, "socks5://u%40x@p.example.org:9050");
        assert!(!sites[1].passive);
        assert_eq!(sites[1].encoding, "windows-1251");
        assert_eq!(sites[1].init_commands, ["SITE UMASK 022", "NOOP"]);
        assert!(!format!("{sites:?}").contains("c2VjcmV0"));
    }
}
