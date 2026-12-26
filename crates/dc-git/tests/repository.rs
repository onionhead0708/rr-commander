// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Real repositories, read with the installed git.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use dc_git::{
    Activity, Change, Discard, Git, GitError, Kind, Mark, Place, State, Status, Version, find,
    is_repository,
};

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
    assert_eq!(repo.discard(&["dir"]).left_out, 1);
    // Would lose both sides.
    repo.unstage(&["dir"]);
    assert_eq!(repo.changes(&["dir"])[0].kind, Kind::Conflict);
    repo.write("dir/a", "resolved\n");
    repo.stage(&["dir"]);
    assert_eq!(repo.short(), ["M  dir/a"]);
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

impl Folder {
    fn changes(&self, wanted: &[&str]) -> Vec<Change> {
        let wanted: Vec<PathBuf> = wanted.iter().map(PathBuf::from).collect();
        let mut changes = git().changes(&self.place().repo, false, &wanted).unwrap();
        changes.sort_by(|a, b| a.path.cmp(&b.path));
        changes
    }

    fn stage(&self, wanted: &[&str]) {
        let repo = self.place().repo;
        git().stage(&repo, false, &self.changes(wanted)).unwrap();
    }

    fn unstage(&self, wanted: &[&str]) {
        let repo = self.place().repo;
        git().unstage(&repo, false, &self.changes(wanted)).unwrap();
    }

    fn discard(&self, wanted: &[&str]) -> Discard {
        let paths: Vec<PathBuf> = wanted.iter().map(PathBuf::from).collect();
        Discard::of(&self.changes(wanted), &paths)
    }

    /// `git status --short`, sorted.
    fn short(&self) -> Vec<String> {
        let out = Command::new("git")
            .current_dir(&self.path)
            .args(["-c", "core.quotepath=false", "status", "--porcelain"])
            .args(["--no-renames", "-uall"])
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        lines.sort();
        lines
    }
}

fn paths(list: &[&str]) -> Vec<PathBuf> {
    list.iter().map(PathBuf::from).collect()
}

#[test]
fn staging_and_unstaging() {
    let repo = Folder::repository(&["dir/a", "dir/gone", "other"]);
    repo.write(".gitignore", "*.o\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "two"]);
    repo.write("dir/a", "two\n");
    repo.write("dir/new/ü", "");
    repo.write("dir/x.o", "");
    repo.write("other", "two\n");
    fs::remove_file(repo.path.join("dir/gone")).unwrap();
    repo.stage(&["dir"]);
    let staged = ["A  dir/new/ü", "D  dir/gone", "M  dir/a", " M other"];
    let sorted = |list: &[&str]| {
        let mut list: Vec<String> = list.iter().map(|s| (*s).to_owned()).collect();
        list.sort();
        list
    };
    let quoted = |list: Vec<String>| -> Vec<String> {
        list.iter().map(|line| line.replace('"', "")).collect()
    };
    assert_eq!(quoted(repo.short()), sorted(&staged));
    // Nothing chosen is not everything.
    repo.stage(&["dir/x.o"]);
    repo.unstage(&["other"]);
    assert_eq!(quoted(repo.short()), sorted(&staged));
    repo.unstage(&["dir/new", "dir/gone"]);
    assert_eq!(
        quoted(repo.short()),
        sorted(&["?? dir/new/ü", " D dir/gone", "M  dir/a", " M other"])
    );
    assert_eq!(
        fs::read_to_string(repo.path.join("dir/a")).unwrap(),
        "two\n"
    );
}

#[test]
fn unstaging_before_the_first_commit() {
    let repo = Folder::new();
    repo.git(&["init", "-q", "-b", "main"]);
    repo.write("a", "");
    repo.stage(&["a"]);
    assert_eq!(repo.short(), ["A  a"]);
    repo.unstage(&["a"]);
    assert_eq!(repo.short(), ["?? a"]);
}

#[test]
fn unstaging_a_renamed_file_takes_its_old_name_along() {
    let repo = Folder::repository(&["old", "other"]);
    repo.git(&["mv", "old", "new"]);
    repo.unstage(&["new"]);
    assert_eq!(repo.short(), [" D old", "?? new"]);
}

#[cfg(unix)]
#[test]
fn files_folders_and_links_in_place_of_each_other() {
    let repo = Folder::repository(&["file", "folder/x", "folder2/x", "[a]", "a"]);
    fs::remove_file(repo.path.join("file")).unwrap();
    repo.write("file/inner", "");
    for folder in ["folder", "folder2"] {
        fs::remove_dir_all(repo.path.join(folder)).unwrap();
    }
    std::os::unix::fs::symlink("file", repo.path.join("folder")).unwrap();
    repo.write("folder2", "");
    repo.write("[a]", "two\n");
    repo.write("a", "two\n");
    repo.stage(&["file", "folder", "folder2", "[a]"]);
    assert_eq!(
        repo.short(),
        [
            " M a",
            "A  file/inner",
            "A  folder",
            "A  folder2",
            "D  file",
            "D  folder/x",
            "D  folder2/x",
            "M  [a]",
        ]
    );
}

#[test]
fn a_repository_inside_is_left_alone() {
    let repo = Folder::repository(&["a"]);
    repo.write("new/file", "");
    repo.write("new/inner/file", "");
    let inner = repo.path.join("new/inner");
    assert!(repo.try_git(&["init", "-q", inner.to_str().unwrap()]));
    let found = repo.changes(&["new"]);
    let kinds: Vec<Kind> = found.iter().map(|change| change.kind).collect();
    assert_eq!(kinds, [Kind::Untracked, Kind::Repository]);
    let discard = repo.discard(&["new"]);
    assert_eq!(discard.untracked, paths(&["new/file"]));
    assert_eq!(discard.left_out, 1);
    repo.stage(&["new"]);
    assert_eq!(repo.short(), ["?? new/inner/", "A  new/file"]);
}

#[test]
fn what_is_discarded() {
    let files = ["changed", "staged", "both", "sub/gone", "sub/same"];
    let repo = Folder::repository(&files);
    repo.write(".gitignore", "*.o\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "two"]);
    for file in ["changed", "staged", "both"] {
        repo.write(file, "two\n");
    }
    repo.git(&["add", "staged", "both"]);
    repo.write("both", "three\n");
    fs::remove_file(repo.path.join("sub/gone")).unwrap();
    repo.write("sub/new", "");
    repo.write("whole/1", "");
    repo.write("whole/deep/2", "");
    repo.write("mixed/1", "");
    repo.write("mixed/x.o", "");
    repo.write("mixed/deep/2", "");
    let all = [
        "changed", "staged", "both", "sub", "whole", "mixed", "missing",
    ];
    let discard = repo.discard(&all);
    assert_eq!(discard.changed, paths(&["both", "changed"]));
    assert_eq!(discard.gone, paths(&["sub/gone"]));
    // Not the ignored file, so not its folder.
    let untracked = ["mixed/1", "mixed/deep", "sub/new", "whole"];
    assert_eq!(discard.untracked, paths(&untracked));
    assert_eq!((discard.left_out, discard.only_staged), (0, 1));
    // Only what was chosen.
    assert_eq!(
        repo.discard(&["whole/deep"]).untracked,
        paths(&["whole/deep"])
    );
    assert_eq!(repo.discard(&["whole/1"]).untracked, paths(&["whole/1"]));
    assert!(repo.discard(&["staged"]).is_empty());
}

#[test]
fn restoring_brings_back_the_staged_version_and_overwrites_nothing() {
    let repo = Folder::repository(&["a", "dir/b", "m", "deep/x"]);
    repo.write("a", "staged\n");
    repo.git(&["add", "a"]);
    let place = repo.place().repo;
    let gone = paths(&["a", "dir/b", "m", "deep/x"]);
    let scratch = Folder::new();
    git()
        .try_restore(&place, false, &gone, &scratch.path)
        .unwrap();
    assert!(scratch.path.join("dir/b").exists());
    fs::remove_file(repo.path.join("a")).unwrap();
    fs::remove_dir_all(repo.path.join("dir")).unwrap();
    // git would delete the folder.
    fs::remove_file(repo.path.join("m")).unwrap();
    repo.write("m/precious", "mine");
    // And this file.
    fs::remove_dir_all(repo.path.join("deep")).unwrap();
    repo.write("deep", "mine");
    let left = git().restore(&place, false, &gone).unwrap();
    assert_eq!(left, paths(&["m", "deep/x"]));
    let read = |file: &str| fs::read_to_string(repo.path.join(file)).unwrap();
    assert_eq!(read("a"), "staged\n");
    assert_eq!(read("dir/b"), "one\n");
    assert_eq!(read("m/precious"), "mine");
    assert_eq!(read("deep"), "mine");
}

#[test]
fn what_cannot_be_restored_is_known_before() {
    let repo = Folder::repository(&["a"]);
    let place = repo.place().repo;
    let scratch = Folder::new();
    let try_it = |file| git().try_restore(&place, false, &paths(&[file]), &scratch.path);
    assert!(matches!(try_it("unknown"), Err(GitError::Failed(_))));
    repo.write(".git/index.lock", "");
    assert!(matches!(try_it("a"), Err(GitError::Busy)));
}

impl Folder {
    /// Commits as the user does, with a name set in the repository.
    fn commit(&self, message: &str, amend: bool) -> Result<(), GitError> {
        self.git(&["config", "user.name", "t"]);
        self.git(&["config", "user.email", "t@example.com"]);
        self.git(&["config", "commit.gpgsign", "false"]);
        git().commit(&self.place().repo, false, message, amend)
    }

    fn last(&self) -> Option<dc_git::Last> {
        git().last(&self.place().repo).unwrap()
    }
}

#[test]
fn committing_takes_what_is_staged_and_the_message_as_it_is() {
    let repo = Folder::new();
    repo.git(&["init", "-q", "-b", "main"]);
    assert_eq!(repo.last(), None);
    repo.write("a", "staged\n");
    repo.write("b", "");
    repo.git(&["add", "a"]);
    repo.write("a", "later\n");
    // Would take the line with `#` out.
    repo.git(&["config", "commit.cleanup", "strip"]);
    repo.commit("\nTitel ü\n\n#12 is fixed  \n\n\n", false)
        .unwrap();
    let last = repo.last().unwrap();
    assert_eq!(last.message, "Titel ü\n\n#12 is fixed");
    assert!(!last.pushed);
    assert_eq!(repo.short(), [" M a", "?? b"]);

    repo.git(&["add", "b"]);
    repo.commit("Better", true).unwrap();
    let amended = repo.last().unwrap();
    assert_eq!(amended.message, "Better");
    assert_ne!(amended.id, last.id);
    assert_eq!(repo.short(), [" M a"]);
    // Only the message.
    repo.commit("Best", true).unwrap();

    let Err(GitError::Failed(text)) = repo.commit("nothing", false) else {
        panic!("there was nothing to commit");
    };
    assert!(!text.is_empty());
    assert!(repo.commit(" \n", true).is_err());
    assert_eq!(repo.last().unwrap().message, "Best");
}

#[test]
fn a_pushed_commit_is_known() {
    let server = Folder::new();
    server.git(&["init", "-q", "--bare"]);
    let repo = Folder::repository(&["a"]);
    repo.git(&["remote", "add", "origin", server.path.to_str().unwrap()]);
    assert!(!repo.last().unwrap().pushed);
    repo.git(&["push", "-q", "origin", "main"]);
    assert!(repo.last().unwrap().pushed);
}

#[test]
fn a_merge_has_its_message_ready() {
    let repo = Folder::repository(&["a"]);
    assert_eq!(repo.place().repo.prepared_message(), None);
    repo.git(&["checkout", "-qb", "other"]);
    repo.write("a", "theirs\n");
    repo.git(&["commit", "-qam", "theirs"]);
    repo.git(&["checkout", "-q", "main"]);
    repo.write("a", "ours\n");
    repo.git(&["commit", "-qam", "ours"]);
    assert!(!repo.try_git(&["merge", "other"]));
    let message = repo.place().repo.prepared_message().unwrap();
    assert_eq!(message, "Merge branch 'other'");
    assert!(repo.commit(&message, false).is_err());
    // As it was before: a merge may well change nothing.
    repo.write("a", "ours\n");
    repo.stage(&["a"]);
    repo.commit(&message, false).unwrap();
    assert_eq!(repo.last().unwrap().message, message);
    assert_eq!(repo.status().activity, None);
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
    fn hooks_are_not_run() {
        let repo = Folder::repository(&["a"]);
        let (sprung, program) = trap(&repo, "exit 1");
        for hook in ["post-index-change", "post-checkout"] {
            let to = repo.path.join(".git/hooks").join(hook);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::copy(&program, to).unwrap();
        }
        repo.write("a", "two\n");
        repo.stage(&["a"]);
        repo.unstage(&["a"]);
        fs::remove_file(repo.path.join("a")).unwrap();
        let place = repo.place().repo;
        git().restore(&place, false, &paths(&["a"])).unwrap();
        assert!(!sprung.exists());
        // They would be.
        repo.write("a", "two\n");
        repo.git(&["add", "a"]);
        assert!(sprung.exists());
    }

    #[test]
    fn hooks_run_for_a_commit_only_when_trusted() {
        let repo = Folder::repository(&["a"]);
        let (sprung, program) = trap(&repo, "echo '\x1b[31mno good'; exit 1");
        repo.write("a", "two\n");
        repo.stage(&["a"]);
        let hooks = repo.path.join(".git/hooks");
        fs::create_dir_all(&hooks).unwrap();
        fs::copy(&program, hooks.join("pre-commit")).unwrap();
        let would_run = |repo: &Folder| match repo.commit("x", false) {
            Err(GitError::WouldRun(programs)) => programs,
            other => panic!("{other:?}"),
        };
        assert_eq!(would_run(&repo), ["pre-commit"]);
        repo.git(&["config", "gpg.ssh.program", &program]);
        assert_eq!(would_run(&repo), ["gpg.ssh.program", "pre-commit"]);
        repo.git(&["config", "core.hooksPath", "tools"]);
        assert_eq!(would_run(&repo), ["gpg.ssh.program"]);
        fs::create_dir(repo.path.join("tools")).unwrap();
        fs::copy(&program, repo.path.join("tools/commit-msg")).unwrap();
        assert_eq!(would_run(&repo), ["gpg.ssh.program", "commit-msg"]);
        assert!(!sprung.exists());
        let place = repo.place().repo;
        let Err(GitError::Failed(text)) = git().commit(&place, true, "x", false) else {
            panic!("the hook says no");
        };
        assert_eq!(text, "no good");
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
