// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Real repositories, read with the installed git.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use dc_git::{Activity, Git, GitError, Mark, Place, State, Status, Version, find, is_repository};

struct Folder {
    _temp: tempfile::TempDir,
    /// Resolved: on macOS the temporary folder is behind a link.
    path: PathBuf,
}

impl Folder {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let path = dunce::canonicalize(temp.path()).unwrap();
        Self { _temp: temp, path }
    }

    /// With one commit that has `files`.
    fn repository(files: &[&str]) -> Self {
        let folder = Self::new();
        folder.git(&["init", "-q", "-b", "main"]);
        for file in files {
            folder.write(file, "one\n");
        }
        folder.git(&["add", "."]);
        folder.git(&["commit", "-q", "--allow-empty", "-m", "one"]);
        folder
    }

    fn git(&self, args: &[&str]) {
        assert!(self.try_git(args), "git {args:?}");
    }

    fn try_git(&self, args: &[&str]) -> bool {
        let config = ["user.name=t", "user.email=t@example.com"];
        Command::new("git")
            .current_dir(&self.path)
            .args(config.iter().flat_map(|c| ["-c", c]))
            .args(["-c", "core.autocrlf=false", "-c", "commit.gpgsign=false"])
            .args(["-c", "protocol.file.allow=always"])
            .args(args)
            .output()
            .unwrap()
            .status
            .success()
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.path.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn place(&self) -> Place {
        find(&self.path).unwrap()
    }

    fn read(&self, trusted: bool) -> Result<Status, GitError> {
        git().status(&self.place().repo, trusted)
    }

    fn status(&self) -> Status {
        self.read(false).unwrap()
    }
}

fn git() -> Git {
    Git::locate("").expect("these tests need git")
}

fn state(status: &Status, path: &str) -> State {
    status.state(Path::new(path))
}

#[test]
fn every_kind_of_file() {
    let repo = Folder::repository(&["plain", "changed", "staged", "both", "sub/gone", "ünï c"]);
    repo.write(".gitignore", "target/\n*.o\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "two"]);
    for file in ["changed", "staged", "both", "ünï c"] {
        repo.write(file, "another\n");
    }
    repo.git(&["add", "staged", "both"]);
    repo.write("both", "and once more\n");
    fs::remove_file(repo.path.join("sub/gone")).unwrap();
    repo.write("new/deep/file", "");
    repo.write("target/debug/x", "");
    repo.write("a.o", "");

    let status = repo.status();
    let mark = |path: &str, folder| state(&status, path).mark(folder);
    assert_eq!(mark("plain", false), None);
    assert_eq!(mark("changed", false), Some(Mark::Changed));
    assert_eq!(mark("ünï c", false), Some(Mark::Changed));
    assert_eq!(mark("staged", false), Some(Mark::Staged));
    assert_eq!(mark("both", false), Some(Mark::Mixed));
    assert_eq!(mark("sub", true), Some(Mark::Changed));
    assert_eq!(mark("new", true), Some(Mark::Untracked));
    assert_eq!(mark("new/deep/file", false), Some(Mark::Untracked));
    assert!(state(&status, "target").ignored);
    assert!(state(&status, "target/debug/x").ignored);
    assert!(state(&status, "a.o").ignored);
    assert!(!state(&status, "plain").ignored);
    assert_eq!(status.head.branch.as_deref(), Some("main"));
    assert_eq!(status.head.ahead_behind, None);
    assert_eq!(status.activity, None);
}

#[test]
fn before_the_first_commit() {
    let repo = Folder::new();
    repo.git(&["init", "-q", "-b", "main"]);
    repo.write("a", "");
    repo.git(&["add", "a"]);
    let status = repo.status();
    assert!(state(&status, "a").staged);
    assert_eq!(status.head.commit, None);
}

#[test]
fn a_merge_with_a_conflict() {
    let repo = Folder::repository(&["dir/a"]);
    repo.git(&["checkout", "-qb", "other"]);
    repo.write("dir/a", "theirs\n");
    repo.git(&["commit", "-qam", "theirs"]);
    repo.git(&["checkout", "-q", "main"]);
    repo.write("dir/a", "ours\n");
    repo.git(&["commit", "-qam", "ours"]);
    assert!(!repo.try_git(&["merge", "-q", "other"]));
    let status = repo.status();
    assert!(state(&status, "dir/a").conflict);
    assert_eq!(old(&repo, Version::Head, "dir/a").unwrap(), "ours\n");
    assert!(matches!(
        old(&repo, Version::Staged, "dir/a"),
        Err(GitError::Conflict)
    ));
    assert_eq!(state(&status, "dir").mark(true), Some(Mark::Conflict));
    assert_eq!(status.activity, Some(Activity::Merge));
}

#[test]
fn ahead_and_behind() {
    let origin = Folder::repository(&["a"]);
    let clone = Folder::new();
    clone.git(&["clone", "-q", origin.path.to_str().unwrap(), "."]);
    clone.git(&["commit", "-q", "--allow-empty", "-m", "mine"]);
    clone.git(&["commit", "-q", "--allow-empty", "-m", "mine"]);
    assert_eq!(clone.status().head.ahead_behind, Some((2, 0)));
    origin.git(&["commit", "-q", "--allow-empty", "-m", "theirs"]);
    clone.git(&["fetch", "-q"]);
    assert_eq!(clone.status().head.ahead_behind, Some((2, 1)));
}

#[test]
fn where_a_folder_is() {
    let repo = Folder::repository(&["sub/deep/a"]);
    let place = find(&repo.path.join("sub/deep")).unwrap();
    assert_eq!(place.repo.root, repo.path);
    assert_eq!(place.prefix, Path::new("sub/deep"));
    assert_eq!(repo.place().prefix, Path::new(""));
    assert_eq!(find(&repo.path.join(".git/objects")), None);
    assert!(is_repository(&repo.path));
    assert!(!is_repository(&repo.path.join("sub")));

    // A folder that is only called so.
    let plain = Folder::new();
    plain.write(".git/file", "");
    assert_eq!(find(&plain.path), None);
    plain.write("x/.git", "gitdir: nowhere");
    assert_eq!(find(&plain.path.join("x")), None);
}

#[cfg(unix)]
#[test]
fn a_link_to_a_folder_of_a_repository() {
    let repo = Folder::repository(&["sub/a"]);
    let other = Folder::new();
    let link = other.path.join("link");
    std::os::unix::fs::symlink(repo.path.join("sub"), &link).unwrap();
    let place = find(&link).unwrap();
    assert_eq!(place.repo.root, repo.path);
    assert_eq!(place.prefix, Path::new("sub"));
}

#[test]
fn a_worktree_has_a_folder_of_its_own() {
    let repo = Folder::repository(&["a"]);
    let other = Folder::new();
    let tree = other.path.join("tree");
    repo.git(&["worktree", "add", "-q", tree.to_str().unwrap()]);
    fs::write(tree.join("a"), "changed\n").unwrap();
    let place = find(&tree).unwrap();
    assert_eq!(place.repo.root, tree);
    assert!(place.repo.git_dir.starts_with(repo.path.join(".git")));
    let status = git().status(&place.repo, false).unwrap();
    assert!(state(&status, "a").changed);
    assert!(!state(&repo.status(), "a").changed);
}

/// Else our own look would wake the watch on the git folder, for ever.
#[test]
fn looking_leaves_the_index_alone() {
    let repo = Folder::repository(&["a"]);
    let index = repo.path.join(".git/index");
    // Its times no longer fit the index, which git then likes to repair.
    let file = fs::File::options()
        .write(true)
        .open(repo.path.join("a"))
        .unwrap();
    file.set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000))
        .unwrap();
    drop(file);
    let before = fs::read(&index).unwrap();
    assert!(!state(&repo.status(), "a").changed);
    assert_eq!(fs::read(&index).unwrap(), before);
    // It would have.
    repo.git(&["status"]);
    assert_ne!(fs::read(&index).unwrap(), before);
}

#[test]
fn a_broken_repository_is_not_taken_for_the_one_around_it() {
    let repo = Folder::repository(&["a"]);
    repo.write("inner/.git/HEAD", "nonsense");
    let place = find(&repo.path.join("inner")).unwrap();
    assert_eq!(place.repo.root, repo.path.join("inner"));
    assert!(matches!(
        git().status(&place.repo, false),
        Err(GitError::Failed(_))
    ));
}

/// `version` of `file`, as extracted.
fn old(repo: &Folder, version: Version, file: &str) -> Result<String, GitError> {
    let dir = Folder::new();
    let place = repo.place();
    let path = git().extract(&place.repo, false, version, Path::new(file), &dir.path)?;
    assert!(fs::metadata(&path).unwrap().permissions().readonly());
    Ok(fs::read_to_string(path).unwrap())
}

#[test]
fn earlier_versions_of_a_file() {
    let repo = Folder::repository(&["sub/ü [a]*", "same"]);
    repo.write("sub/ü [a]*", "staged\n");
    repo.git(&["add", "."]);
    repo.write("sub/ü [a]*", "working\n");
    repo.write("sub/ü a", "not this one\n");
    let file = "sub/ü [a]*";
    assert_eq!(old(&repo, Version::Head, file).unwrap(), "one\n");
    assert_eq!(old(&repo, Version::Staged, file).unwrap(), "staged\n");
    // git does not know it.
    assert_eq!(old(&repo, Version::Head, "sub/ü a").unwrap(), "");
    assert_eq!(old(&repo, Version::Staged, "sub/ü a").unwrap(), "");
    for version in [Version::Head, Version::Staged] {
        assert!(matches!(
            old(&repo, version, "sub"),
            Err(GitError::NotAFile)
        ));
    }
}

#[test]
fn a_renamed_file_has_its_old_version() {
    let repo = Folder::new();
    repo.git(&["init", "-q", "-b", "main"]);
    repo.write("new", "x\n");
    repo.git(&["add", "."]);
    assert_eq!(old(&repo, Version::Head, "new").unwrap(), "");
    let text = "some text\nthat git knows\nagain\n";
    repo.write("dir/before", text);
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "one"]);
    repo.git(&["mv", "dir/before", "after"]);
    assert_eq!(old(&repo, Version::Head, "after").unwrap(), text);
}

#[test]
fn line_ends_are_those_of_the_working_folder() {
    let repo = Folder::repository(&[]);
    repo.write(".gitattributes", "*.txt text eol=crlf\n");
    repo.write("a.txt", "1\r\n2\r\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "two"]);
    assert_eq!(old(&repo, Version::Head, "a.txt").unwrap(), "1\r\n2\r\n");
    assert_eq!(old(&repo, Version::Staged, "a.txt").unwrap(), "1\r\n2\r\n");
}

/// Programs a repository from somewhere else can name. Each test first sees
/// that git by itself does run it.
#[cfg(unix)]
mod foreign {
    use super::*;

    /// `then`: what it does after leaving its trace.
    fn trap(repo: &Folder, then: &str) -> (PathBuf, String) {
        let sprung = repo.path.join(".git/sprung");
        let program = repo.path.join(".git/trap");
        fs::write(
            &program,
            format!("#!/bin/sh\necho > '{}'\n{then}\n", sprung.display()),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        (sprung, program.to_str().unwrap().to_owned())
    }

    fn springs(repo: &Folder, sprung: &Path) {
        repo.try_git(&["--no-optional-locks", "status"]);
        assert!(sprung.exists(), "the trap does not work");
        fs::remove_file(sprung).unwrap();
    }

    #[test]
    fn a_monitor_is_not_run() {
        let repo = Folder::repository(&["a"]);
        let (sprung, program) = trap(&repo, "cat");
        repo.git(&["config", "core.fsmonitor", &program]);
        springs(&repo, &sprung);
        repo.read(true).unwrap();
        assert!(!sprung.exists());
    }

    #[test]
    fn a_filter_is_run_only_when_trusted() {
        for include in [false, true] {
            let repo = Folder::repository(&["a"]);
            let (sprung, program) = trap(&repo, "cat");
            if include {
                let text = format!("[filter \"f\"]\n\tclean = {program}\n");
                fs::write(repo.path.join(".git/more"), text).unwrap();
                repo.git(&["config", "include.path", "more"]);
            } else {
                repo.git(&["config", "filter.f.clean", &program]);
            }
            repo.write(".git/info/attributes", "* filter=f\n");
            // As long as before, so that git has to look into it.
            repo.write("a", "two\n");
            springs(&repo, &sprung);
            assert!(matches!(repo.read(false), Err(GitError::NotTrusted)));
            assert!(!sprung.exists());
            assert!(state(&repo.read(true).unwrap(), "a").changed);
            assert!(sprung.exists());
        }
    }

    #[test]
    fn a_filter_for_reading_is_run_only_when_trusted() {
        let repo = Folder::repository(&["a"]);
        let (sprung, program) = trap(&repo, "cat");
        repo.git(&["config", "filter.f.smudge", &program]);
        repo.write(".git/info/attributes", "* filter=f\n");
        assert!(matches!(
            old(&repo, Version::Head, "a"),
            Err(GitError::NotTrusted)
        ));
        assert!(!sprung.exists());
        let dir = Folder::new();
        git()
            .extract(
                &repo.place().repo,
                true,
                Version::Head,
                Path::new("a"),
                &dir.path,
            )
            .unwrap();
        assert!(sprung.exists());
    }

    #[test]
    fn a_missing_object_is_not_fetched() {
        let repo = Folder::repository(&["a"]);
        let (sprung, program) = trap(&repo, "exit 1");
        for (key, value) in [
            ("extensions.partialClone", "o"),
            ("remote.o.promisor", "true"),
            ("remote.o.url", &format!("ext::{program}")),
            ("protocol.ext.allow", "always"),
        ] {
            repo.git(&["config", key, value]);
        }
        let tree = Command::new("git")
            .current_dir(&repo.path)
            .args(["rev-parse", "HEAD^{tree}"])
            .output()
            .unwrap();
        let tree = String::from_utf8(tree.stdout).unwrap();
        let (dir, file) = tree.trim().split_at(2);
        fs::remove_file(repo.path.join(".git/objects").join(dir).join(file)).unwrap();
        // It keeps the tree in there as well.
        fs::remove_file(repo.path.join(".git/index")).unwrap();
        springs(&repo, &sprung);
        assert!(repo.read(true).is_err());
        assert!(!sprung.exists());
    }
}
