// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Creating links (upstream `TfrmSymLink.btnOKClick`,
//! `doublecmd/src/fsymlink.pas`, and `TfrmHardLink.btnOKClick`,
//! `doublecmd/src/fhardlink.pas`). Upstream's administrator elevation is
//! not ported.

use std::{
    io,
    path::{Component, Path, PathBuf},
};

/// Which link to make.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    /// `cm_SymLink`.
    Symbolic,
    /// `cm_HardLink`.
    Hard,
}

/// Makes the symbolic link `link` with the text `target`. Windows wants to know
/// whether it leads to a folder; `None`: as what is there says. A `/` in the
/// text would lead nowhere there.
pub fn make_symlink(target: &Path, link: &Path, to_dir: Option<bool>) -> io::Result<()> {
    #[cfg(unix)]
    {
        let _ = to_dir;
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        let target: PathBuf = target.to_string_lossy().replace('/', "\\").into();
        let to_dir = to_dir.unwrap_or_else(|| link.parent().unwrap_or(link).join(&target).is_dir());
        if to_dir {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        }
    }
}

/// `path` made absolute against `base` (upstream `GetAbsoluteFileName`):
/// relative paths are joined, `.` and `..` resolved lexically.
pub fn absolute(base: &Path, path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_owned()
    } else {
        base.join(path)
    };
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Lazarus `CreateRelativePath`: absolute `path` as seen from directory
/// `base`, lexically (`/a/b/c` from `/a/d` is `../b/c`); a relative
/// `path`, or one with no root in common (another Windows drive), is
/// returned as it is.
pub fn relative_path(path: &Path, base: &Path) -> PathBuf {
    if !path.is_absolute() || !base.is_absolute() {
        return path.to_owned();
    }
    let (to, from) = (parts(path), parts(base));
    if to.first() != from.first() {
        return path.to_owned();
    }
    let common = to.iter().zip(&from).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..from.len() {
        out.push("..");
    }
    for part in &to[common..] {
        out.push(part);
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

fn parts(path: &Path) -> Vec<Component<'_>> {
    path.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect()
}

/// Creates a link at `link` to `existing`, both taken against `cwd` when
/// relative, as upstream's forms do. A symbolic link stores `existing` as
/// typed, or relative to the link's folder with `relative`; a hard link
/// needs the absolute file. Nothing happens when the two names are equal.
pub fn create_link(
    kind: LinkKind,
    existing: &Path,
    link: &Path,
    cwd: &Path,
    relative: bool,
) -> io::Result<()> {
    if existing == link {
        return Ok(());
    }
    let link = absolute(cwd, link);
    match kind {
        LinkKind::Symbolic => {
            let target = if relative {
                let dir = link.parent().unwrap_or(cwd);
                relative_path(&absolute(cwd, existing), dir)
            } else {
                existing.to_owned()
            };
            make_symlink(&target, &link, None)
        }
        LinkKind::Hard => std::fs::hard_link(absolute(cwd, existing), &link),
    }
}

/// A link as each system makes it.
#[cfg(test)]
pub(crate) fn test_symlink(target: impl AsRef<Path>, link: impl AsRef<Path>) -> io::Result<()> {
    make_symlink(target.as_ref(), link.as_ref(), None)
}

/// Lets nobody write to the file `path`, or everybody.
#[cfg(test)]
pub(crate) fn test_read_only(path: &Path, on: bool) {
    let mut permissions = std::fs::metadata(path).unwrap().permissions();
    permissions.set_readonly(on);
    std::fs::set_permissions(path, permissions).unwrap();
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs;

    use super::*;

    #[cfg(windows)]
    #[test]
    fn relative_paths_on_drives() {
        let r = |p: &str, b: &str| relative_path(Path::new(p), Path::new(b));
        assert_eq!(r(r"C:\a\b\c", r"C:\a\d"), Path::new(r"..\b\c"));
        assert_eq!(r(r"C:\a", r"D:\a"), Path::new(r"C:\a"));
        assert_eq!(r(r"C:\a", r"c:\b"), Path::new(r"..\a"));
    }

    #[cfg(unix)]
    #[test]
    fn relative_paths_follow_lazarus() {
        let r = |p: &str, b: &str| relative_path(Path::new(p), Path::new(b));
        assert_eq!(r("/a/b/c", "/a/d"), Path::new("../b/c"));
        assert_eq!(r("/a/b/c", "/a/b"), Path::new("c"));
        assert_eq!(r("/a/b", "/a/b/c/d"), Path::new("../.."));
        assert_eq!(r("/a", "/a"), Path::new("."));
        assert_eq!(r("x/y", "/a"), Path::new("x/y"));
        assert_eq!(r("/x/y", "/"), Path::new("x/y"));
    }

    #[test]
    fn absolute_resolves_dots_lexically() {
        let cwd = Path::new("/home/u/dir");
        assert_eq!(absolute(cwd, Path::new("../x")), Path::new("/home/u/x"));
        assert_eq!(absolute(cwd, Path::new("./y")), Path::new("/home/u/dir/y"));
        assert_eq!(absolute(cwd, Path::new("/abs")), Path::new("/abs"));
    }

    #[cfg(unix)]
    #[test]
    fn symbolic_links_as_typed_or_relative() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("a")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        fs::write(root.join("a/f"), b"x").unwrap();
        let existing = root.join("a/f");
        create_link(
            LinkKind::Symbolic,
            &existing,
            Path::new("b/abs"),
            root,
            false,
        )
        .unwrap();
        assert_eq!(fs::read_link(root.join("b/abs")).unwrap(), existing);
        create_link(
            LinkKind::Symbolic,
            &existing,
            Path::new("b/rel"),
            root,
            true,
        )
        .unwrap();
        assert_eq!(
            fs::read_link(root.join("b/rel")).unwrap(),
            Path::new("../a/f")
        );
        assert_eq!(fs::read(root.join("b/rel")).unwrap(), b"x");
        let err = create_link(
            LinkKind::Symbolic,
            &existing,
            Path::new("b/rel"),
            root,
            true,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
    }

    #[cfg(unix)]
    #[test]
    fn hard_links_share_the_file() {
        use std::os::unix::fs::MetadataExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join("f"), b"x").unwrap();
        create_link(LinkKind::Hard, Path::new("f"), Path::new("g"), root, false).unwrap();
        let (f, g) = (
            fs::metadata(root.join("f")).unwrap(),
            fs::metadata(root.join("g")).unwrap(),
        );
        assert_eq!(f.ino(), g.ino());
        assert_eq!(f.nlink(), 2);
        // The same name twice does nothing (upstream: `CompareFilenames`).
        create_link(LinkKind::Hard, Path::new("f"), Path::new("f"), root, false).unwrap();
    }
}
