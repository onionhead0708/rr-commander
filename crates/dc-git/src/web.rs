// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The address of a file on the website of its server. Nothing connects.

use std::path::Path;

use crate::{
    blob::git_name,
    repo::Repo,
    run::{Git, GitError, failed},
};

/// The server's part of an address, and the path of the repository there.
#[derive(Debug, PartialEq, Eq)]
struct Site {
    host: String,
    path: String,
}

/// Takes apart `https://host/path.git`, `ssh://git@host:22/path` and
/// `git@host:path`. Names and passwords are left out.
fn site(url: &str) -> Option<Site> {
    let (host, path) = match url.split_once("://") {
        Some((scheme, rest)) => {
            let (host, path) = rest.split_once('/')?;
            let host = host.rsplit('@').next()?;
            let web = matches!(scheme, "https" | "http");
            if !web && !matches!(scheme, "ssh" | "git" | "git+ssh") {
                return None;
            }
            // The port of ssh is not the website's.
            let host = if web { host } else { host.split(':').next()? };
            (host, path)
        }
        None => {
            let (host, path) = url.split_once(':')?;
            if host.contains(['/', '\\']) || host.len() < 2 {
                return None;
            }
            (host.rsplit('@').next()?, path)
        }
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    // GitHub's ssh for networks that let only port 443 through.
    let host = match host {
        "ssh.github.com" => "github.com",
        host => host,
    };
    (!host.is_empty() && !path.is_empty()).then(|| Site {
        host: host.to_ascii_lowercase(),
        path: path.to_owned(),
    })
}

impl Site {
    /// What stands between the repository and the commit, for a file or a
    /// folder. `None` for a website we do not know.
    fn view(&self, folder: bool) -> Option<&'static str> {
        let host = self.host.split(':').next()?;
        let is = |name: &str| host.split('.').any(|part| part == name);
        Some(match folder {
            _ if is("bitbucket") && host.ends_with(".org") => "src",
            _ if is("codeberg") || is("gitea") || is("forgejo") => "src/commit",
            true if is("github") => "tree",
            false if is("github") => "blob",
            true if is("gitlab") => "-/tree",
            false if is("gitlab") => "-/blob",
            _ => return None,
        })
    }
}

fn encoded(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            out.push(byte.into());
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The name of the folder git makes for a clone of `address`, if it looks
/// like the address of a repository: used for what is in the clipboard.
pub fn repository_name(address: &str) -> Option<String> {
    let address = address.trim();
    if address.len() > 500 || address.contains(char::is_whitespace) {
        return None;
    }
    let site = site(address)?;
    let web = address.starts_with("http");
    let two = site.path.split('/').count() == 2;
    // Not every page of the web, nor a page of a repository.
    if web
        && !address.trim_end_matches('/').ends_with(".git")
        && !(two && site.view(true).is_some())
    {
        return None;
    }
    // `C:\x`, `word:word`
    if !address.contains("://") && !address.split(':').next()?.contains(['@', '.']) {
        return None;
    }
    site.path.rsplit('/').next().map(str::to_owned)
}

/// The name git would give the folder of a clone of `address`, which may be
/// a local path.
pub fn clone_name(address: &str) -> Option<String> {
    let address = address.trim_end_matches(['/', '\\']);
    let address = address.strip_suffix("/.git").unwrap_or(address);
    let name = address.rsplit(['/', '\\', ':']).next()?;
    let name = name.strip_suffix(".git").unwrap_or(name);
    (!name.is_empty()).then(|| name.to_owned())
}

impl Git {
    /// Where the server shows `path` (from the root; empty for the root), as
    /// it is in the last commit.
    pub fn web_address(&self, repo: &Repo, path: &Path) -> Result<String, GitError> {
        if !self.has_commit(repo)? {
            return Err(GitError::NoCommit);
        }
        let upstream = self.branch(repo).ok().and_then(|branch| branch.upstream);
        let mut remotes = self.remotes(repo)?;
        remotes.sort_by_key(|remote| match &upstream {
            Some(upstream) if upstream.remote() == remote => 0,
            _ if remote == "origin" => 1,
            _ => 2,
        });
        let Some(remote) = remotes.first() else {
            return Err(GitError::NoRemote);
        };
        let mut command = self.look(repo);
        command.args(["remote", "get-url", "--", remote]);
        let out = Self::output(command)?;
        if !out.status.success() {
            return Err(failed(&out));
        }
        let url = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let site = site(&url).ok_or(GitError::NoWebsite)?;

        let mut command = self.look(repo);
        command.args(["rev-parse", "--verify", "HEAD^{commit}"]);
        let out = Self::output(command)?;
        let commit = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let mut name = std::ffi::OsString::from("HEAD:");
        name.push(git_name(path));
        let mut command = self.look(repo);
        command.args(["cat-file", "-t"]).arg(name);
        let out = Self::output(command)?;
        let folder = match out.stdout.trim_ascii() {
            b"tree" => true,
            b"blob" => false,
            _ => return Err(GitError::NotCommitted),
        };
        let view = site.view(folder).ok_or(GitError::NoWebsite)?;
        let mut command = self.look(repo);
        command.args(["for-each-ref", "--count=1", "--contains=HEAD"]);
        command.arg(format!("refs/remotes/{remote}/"));
        if Self::output(command)?.stdout.is_empty() {
            return Err(GitError::NotPushed);
        }
        let scheme = if url.starts_with("http://") {
            "http"
        } else {
            "https"
        };
        let file = encoded(git_name(path).as_encoded_bytes());
        let address = format!(
            "{scheme}://{}/{}/{view}/{commit}/{file}",
            site.host, site.path
        );
        Ok(address.trim_end_matches('/').to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_taken_apart() {
        let shown = |url| site(url).map(|site| format!("{} {}", site.host, site.path));
        for url in [
            "https://github.com/a/b.git",
            "https://user:secret@github.com/a/b/",
            "git@github.com:a/b.git",
            "ssh://git@ssh.github.com:443/a/b.git",
        ] {
            assert_eq!(shown(url).unwrap(), "github.com a/b", "{url}");
        }
        assert_eq!(shown("http://git.x:8080/a/b").unwrap(), "git.x:8080 a/b");
        for url in ["/srv/a", "../a", "file:///srv/a", r"C:\a", "https://x"] {
            assert_eq!(shown(url), None, "{url}");
        }
    }

    #[test]
    fn what_is_in_the_clipboard() {
        let name = |text| repository_name(text);
        assert_eq!(name(" https://github.com/a/b\n").unwrap(), "b");
        assert_eq!(name("https://example.com/x/y/b.git").unwrap(), "b");
        assert_eq!(name("git@example.com:a/b.git").unwrap(), "b");
        for text in [
            "https://example.com/a/b",
            "https://github.com/a/b/issues",
            "note: this",
            "a:b",
            "two words",
            "",
        ] {
            assert_eq!(name(text), None, "{text}");
        }
    }

    #[test]
    fn names_for_clones() {
        for address in [
            "https://x.org/a/b.git",
            "git@x.org:b",
            "/srv/b/",
            "/srv/b/.git",
            r"C:\srv\b",
        ] {
            assert_eq!(clone_name(address).unwrap(), "b", "{address}");
        }
        assert_eq!(clone_name("/"), None);
    }

    #[test]
    fn names_in_addresses() {
        assert_eq!(encoded("a b/ü#?.x".as_bytes()), "a%20b/%C3%BC%23%3F.x");
    }
}
