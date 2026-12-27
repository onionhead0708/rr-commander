// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Real repositories, read with the installed git.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use dc_git::{
    Activity, Change, Discard, Git, GitError, Join, Joined, Kind, Mark, Place, Pulled, Push,
    Pushed, State, Status, Switch, Version, find, is_repository,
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
    // Windows has no names with `*`.
    let file = if cfg!(windows) {
        "sub/ü [a]"
    } else {
        "sub/ü [a]*"
    };
    let repo = Folder::repository(&[file, "same"]);
    repo.write(file, "staged\n");
    repo.git(&["add", "."]);
    repo.write(file, "working\n");
    repo.write("sub/ü a", "not this one\n");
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

/// Follows git without stopping it.
fn quietly<T>(work: impl FnOnce(&mut dc_git::Talk<'_>) -> T) -> T {
    work(&mut dc_git::Talk {
        stopped: &|| false,
        said: &mut |_, _| {},
    })
}

/// A server, and two repositories that use it.
struct Team {
    server: Folder,
    we: Folder,
    they: Folder,
}

impl Team {
    fn new() -> Self {
        let server = Folder::new();
        server.git(&["init", "-q", "--bare", "-b", "main"]);
        let url = server.path.to_str().unwrap().to_owned();
        let we = Folder::repository(&["a"]);
        we.git(&["remote", "add", "origin", &url]);
        we.git(&["push", "-qu", "origin", "main"]);
        let they = Folder::new();
        they.git(&["clone", "-q", &url, "."]);
        for repo in [&we, &they] {
            repo.git(&["config", "user.name", "t"]);
            repo.git(&["config", "user.email", "t@example.com"]);
            repo.git(&["config", "commit.gpgsign", "false"]);
            repo.git(&["config", "core.autocrlf", "false"]);
        }
        Self { server, we, they }
    }

    /// The others push `text` in `file`.
    fn theirs(&self, file: &str, text: &str) {
        self.they.git(&["pull", "-q", "--rebase"]);
        self.they.write(file, text);
        self.they.git(&["add", "."]);
        self.they.git(&["commit", "-qm", "theirs"]);
        self.they.git(&["push", "-q", "origin", "HEAD"]);
    }

    fn ours(&self, file: &str, text: &str) {
        self.we.write(file, text);
        self.we.git(&["add", "."]);
        self.we.git(&["commit", "-qm", "ours"]);
    }

    fn pull(&self) -> Result<Pulled, GitError> {
        quietly(|talk| git().pull(&self.we.place().repo, true, talk))
    }

    fn diverged(&self) -> dc_git::Upstream {
        match self.pull().unwrap() {
            Pulled::Diverged {
                ahead: 1,
                behind: 1,
                upstream,
            } => upstream,
            other => panic!("{other:?}"),
        }
    }

    fn join(&self, how: Join) -> Result<Joined, GitError> {
        let upstream = self.diverged();
        quietly(|talk| git().join(&self.we.place().repo, true, &upstream, how, talk))
    }

    fn push(&self) -> Result<Pushed, GitError> {
        let repo = self.we.place().repo;
        match git().destination(&repo)? {
            Push::To(to) => quietly(|talk| git().push(&repo, true, &to, talk)),
            Push::New(to) => quietly(|talk| git().push(&repo, true, &to[0], talk)),
        }
    }
}

#[test]
fn pulling_what_is_new() {
    let team = Team::new();
    assert_eq!(team.pull().unwrap(), Pulled::Nothing { ahead: 0 });
    team.theirs("b", "1");
    let repo = team.we.place().repo;
    quietly(|talk| git().fetch(&repo, true, talk)).unwrap();
    assert_eq!(team.we.status().head.ahead_behind, Some((0, 1)));
    assert!(!team.we.path.join("b").exists());
    assert_eq!(team.pull().unwrap(), Pulled::Forward { commits: 1 });
    assert!(team.we.path.join("b").exists());

    // Changes that are in the way stay.
    team.theirs("a", "theirs");
    team.we.write("a", "mine");
    assert!(matches!(team.pull(), Err(GitError::Local(_))));
    assert_eq!(fs::read(team.we.path.join("a")).unwrap(), b"mine");
}

#[test]
fn both_sides_have_new_commits() {
    for how in [Join::Merge, Join::Rebase] {
        let team = Team::new();
        team.theirs("b", "theirs");
        team.ours("c", "ours");
        // Must not get in the way of what the user has chosen.
        team.we.git(&["config", "merge.ff", "only"]);
        assert!(matches!(team.push(), Err(GitError::Behind(name)) if name == "origin/main"));
        assert_eq!(team.join(how).unwrap(), Joined::Done);
        assert!(team.we.path.join("b").exists());
        let ahead = if how == Join::Merge { 2 } else { 1 };
        assert_eq!(team.we.status().head.ahead_behind, Some((ahead, 0)));
        assert_eq!(team.push().unwrap(), Pushed::Done);
        assert_eq!(team.push().unwrap(), Pushed::Nothing);
    }
}

#[test]
fn conflicts_are_solved_or_given_up() {
    for how in [Join::Merge, Join::Rebase] {
        let team = Team::new();
        team.theirs("a", "theirs\n");
        team.ours("a", "ours\n");
        assert_eq!(team.join(how).unwrap(), Joined::Conflicts);
        let repo = team.we.place().repo;
        assert!(repo.activity().is_some());
        assert!(matches!(team.pull(), Err(GitError::Unfinished(_))));
        assert!(matches!(team.push(), Err(GitError::Unfinished(_))));
        let go_on = || quietly(|talk| git().go_on(&repo, true, talk));
        assert_eq!(go_on().unwrap(), Joined::Conflicts);

        quietly(|talk| git().abort(&repo, true, talk)).unwrap();
        assert_eq!(repo.activity(), None);
        assert_eq!(fs::read(team.we.path.join("a")).unwrap(), b"ours\n");
        assert!(matches!(go_on(), Err(GitError::NothingOpen)));

        assert_eq!(team.join(how).unwrap(), Joined::Conflicts);
        team.we.write("a", "both\n");
        team.we.stage(&["a"]);
        assert_eq!(go_on().unwrap(), Joined::Done);
        assert_eq!(repo.activity(), None);
        assert_eq!(team.push().unwrap(), Pushed::Done);
    }
}

#[test]
fn where_a_push_goes() {
    let team = Team::new();
    let repo = team.we.place().repo;
    let names = || match git().destination(&repo).unwrap() {
        Push::To(to) => (false, vec![to.name()]),
        Push::New(to) => (true, to.iter().map(|to| to.name()).collect()),
    };
    let list = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    assert_eq!(names(), (false, list(&["origin/main"])));

    // Follows `origin/main`, and must not go there.
    team.we
        .git(&["checkout", "-q", "--track", "-b", "topic", "origin/main"]);
    assert_eq!(names(), (true, list(&["origin/topic"])));
    team.we.git(&["config", "push.default", "upstream"]);
    assert_eq!(names(), (false, list(&["origin/main"])));
    team.we.git(&["config", "--unset", "push.default"]);

    team.we.git(&["checkout", "-q", "--no-track", "-b", "new"]);
    assert!(matches!(team.pull(), Err(GitError::NoUpstream(name)) if name == "new"));
    team.we.git(&["remote", "add", "backup", "/nowhere"]);
    assert_eq!(names(), (true, list(&["origin/new", "backup/new"])));
    assert_eq!(team.push().unwrap(), Pushed::Done);
    assert_eq!(names(), (false, list(&["origin/new"])));
    assert!(
        team.server
            .try_git(&["rev-parse", "--verify", "refs/heads/new"])
    );
    // `+` in the settings would overwrite the server's commits.
    team.we
        .git(&["config", "remote.origin.push", "+refs/heads/*:refs/heads/*"]);
    team.they.git(&["fetch", "-q"]);
    team.they.git(&["checkout", "-q", "new"]);
    team.theirs("b", "theirs");
    team.ours("c", "ours");
    assert!(matches!(team.push(), Err(GitError::Behind(_))));
    team.we.git(&["config", "--unset", "remote.origin.push"]);

    team.server.git(&["branch", "-D", "new"]);
    team.we.git(&["fetch", "-q", "--prune"]);
    assert!(matches!(
        team.pull(),
        Err(GitError::Failed(_) | GitError::Gone(_))
    ));
    assert_eq!(team.push().unwrap(), Pushed::Done);
    team.we.git(&["checkout", "-q", "--detach"]);
    assert!(matches!(team.push(), Err(GitError::NoBranch)));

    let alone = Folder::repository(&["a"]);
    let repo = alone.place().repo;
    assert!(matches!(git().destination(&repo), Err(GitError::NoRemote)));
    let fetched = quietly(|talk| git().fetch(&repo, true, talk));
    assert!(matches!(fetched, Err(GitError::NoRemote)));
}

#[test]
fn switching_branches() {
    let team = Team::new();
    for name in ["old", "used", "topic/x"] {
        team.we.git(&["branch", name]);
    }
    team.we.git(&["switch", "-q", "used"]);
    team.we.git(&["switch", "-q", "main"]);
    team.we
        .git(&["push", "-q", "origin", "main:theirs", "main:old"]);
    let repo = team.we.place().repo;
    let switch = |to: &Switch| quietly(|talk| git().switch(&repo, false, to, talk));
    let branches = git().branches(&repo).unwrap();
    assert_eq!(branches[0], Switch::To("used".into()));
    let theirs = Switch::From {
        remote: "origin".into(),
        name: "theirs".into(),
    };
    assert_eq!(branches[3], theirs);
    assert_eq!(branches.len(), 4);

    switch(&theirs).unwrap();
    let head = team.we.status().head;
    assert_eq!(head.branch.as_deref(), Some("theirs"));
    assert_eq!(head.ahead_behind, Some((0, 0)));
    // Goes along.
    team.we.write("a", "mine");
    switch(&Switch::New("new".into())).unwrap();
    assert_eq!(team.we.short(), [" M a"]);
    for bad in ["a b", "-f", "main"] {
        let refused = switch(&Switch::New(bad.into()));
        assert!(matches!(refused, Err(GitError::Local(_))), "{bad}");
    }
    // Would be overwritten.
    team.we.git(&["commit", "-qam", "mine"]);
    team.we.write("a", "again");
    let refused = switch(&Switch::To("main".into()));
    assert!(matches!(refused, Err(GitError::Local(_))));
    assert_eq!(fs::read(team.we.path.join("a")).unwrap(), b"again");

    team.we.git(&["checkout", "-q", "--detach"]);
    team.we.git(&["commit", "-qam", "on no branch"]);
    let refused = switch(&Switch::To("main".into()));
    assert!(matches!(refused, Err(GitError::Loose)));
    switch(&Switch::New("kept".into())).unwrap();
    switch(&Switch::To("main".into())).unwrap();
}

#[test]
fn ignoring_files_with_strange_names() {
    let repo = Folder::repository(&["a"]);
    // Windows allows none of `*?` and spaces at the end.
    let mut names = vec!["[x].log", "#h", "!b", "a b", "ü"];
    if cfg!(unix) {
        names.extend(["x*y", "q?", "end  ", r"back\slash"]);
    }
    let place = repo.place().repo;
    let paths = paths(&names);
    for name in &names {
        repo.write(name, "");
    }
    repo.write("other", "");
    assert!(!git().follows_any(&place, &paths).unwrap());
    assert!(git().follows_any(&place, &[PathBuf::from("a")]).unwrap());
    let lines: Vec<_> = paths
        .iter()
        .map(|path| dc_git::ignore::line_for(path, false).unwrap())
        .collect();
    repo.write(".gitignore", "# ours\r\nold");
    place.ignore(&lines).unwrap();
    place.ignore(&lines).unwrap();
    assert!(git().ignores_all(&place, &paths).unwrap());
    let other = [PathBuf::from("other")];
    assert!(!git().ignores_all(&place, &other).unwrap());
    let text = fs::read_to_string(repo.path.join(".gitignore")).unwrap();
    assert!(text.starts_with("# ours\r\nold\r\n/[") || text.starts_with("# ours\r\nold\r\n/\\["));
    assert_eq!(text.lines().count(), 2 + names.len());
    assert_eq!(text.matches("\r\n").count(), 2 + names.len());
}

#[test]
fn the_address_of_a_file_on_the_web() {
    let team = Team::new();
    let repo = team.we.place().repo;
    team.we
        .git(&["config", "remote.origin.url", "git@github.com:me/x.git"]);
    let head = team.we.last().unwrap();
    let address = |path: &str| git().web_address(&repo, Path::new(path));
    let shown = address("a").unwrap();
    assert!(shown.starts_with(&format!("https://github.com/me/x/blob/{}", head.id)));
    assert!(shown.ends_with("/a"));
    assert!(address("").unwrap().contains("/tree/"));
    assert!(matches!(address("new"), Err(GitError::NotCommitted)));
    team.ours("dir/b", "");
    assert!(matches!(address("dir/b"), Err(GitError::NotPushed)));
    team.we
        .git(&["config", "remote.origin.url", "https://example.com/x"]);
    assert!(matches!(address("a"), Err(GitError::NoWebsite)));
}

#[test]
fn the_history_of_a_file() {
    // Windows has no names with `*`.
    let first = if cfg!(windows) { "[a]ü" } else { "*ü" };
    let repo = Folder::new();
    repo.git(&["init", "-q", "-b", "main"]);
    let history = |from: Option<&str>, file: &str, most: usize| {
        let mut found = Vec::new();
        let place = repo.place().repo;
        git()
            .history(&place, from, Path::new(file), &mut |revision| {
                found.push(revision);
                found.len() < most
            })
            .map(|()| found)
    };
    assert_eq!(history(None, "a", 9).unwrap(), []);
    let text = |last: usize| (0..last).map(|i| format!("{i}\n")).collect::<String>();
    repo.write(first, &text(30));
    repo.write("other", "x");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "one"]);
    repo.write("other", "y");
    repo.git(&["commit", "-qam", "of another file"]);
    fs::create_dir(repo.path.join("dir")).unwrap();
    repo.git(&["mv", first, "dir/b"]);
    repo.write("dir/b", &text(31));
    repo.git(&["commit", "-qam", "moved"]);
    repo.git(&["rm", "-q", "dir/b"]);
    repo.git(&["commit", "-qm", "gone"]);

    let found = history(None, "dir/b", 9).unwrap();
    let path = |text: &str| Some(PathBuf::from(text));
    let names: Vec<_> = found
        .iter()
        .map(|r| (r.subject.as_str(), r.before.clone(), r.path.clone()))
        .collect();
    assert_eq!(
        names,
        [
            ("gone", path("dir/b"), None),
            ("moved", path(first), path("dir/b")),
            ("one", None, path(first)),
        ]
    );
    assert_eq!(found[0].parent.as_ref(), Some(&found[1].id));
    assert_eq!(found[2].parent, None);
    assert!(found[0].time.is_some() && !found[0].author.is_empty());
    assert_eq!(history(None, "dir/b", 1).unwrap().len(), 1);
    assert_eq!(history(Some(&found[2].id), first, 9).unwrap().len(), 1);
    assert_eq!(history(None, "never", 9).unwrap(), []);
    assert!(history(Some("0123456"), "dir/b", 9).is_err());

    // Renamed since, and only staged.
    repo.git(&["mv", "other", "new name"]);
    assert_eq!(history(None, "new name", 9).unwrap().len(), 2);
}

#[test]
fn a_commit_as_a_folder() {
    use dc_core::{EntryKind, FileSource as _};
    use dc_git::Name;
    let repo = Folder::new();
    repo.git(&["init", "-q", "-b", "main"]);
    repo.write(
        ".gitattributes",
        "*.crlf text eol=crlf\nnot export-ignore\n",
    );
    repo.write("not", "x");
    repo.write("dir/a.crlf", "1\n2\n");
    repo.write("dir/deep/ü ' (1)", "old");
    for i in 0..30 {
        repo.write(&format!("many/{i}/f"), &format!("{i}"));
    }
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "first"]);
    repo.git(&["tag", "-a", "v1", "-m", "a tag"]);
    repo.write("dir/deep/ü ' (1)", "new");
    repo.git(&["commit", "-qam", "second"]);
    let place = repo.place().repo;

    let names = git().named(&place, 10).unwrap();
    let names: Vec<_> = names.iter().map(|n| (n.kind, n.subject.as_str())).collect();
    assert_eq!(
        names,
        [
            (Name::Branch, "second"),
            (Name::Tag, "a tag"),
            (Name::Commit, "second"),
            (Name::Commit, "first")
        ]
    );
    for bad in ["nothing", "", "--all", "HEAD:dir"] {
        let found = git().snapshot(&place, bad);
        assert!(matches!(found, Err(GitError::NoSuchVersion(_))), "{bad}");
    }

    let old = git().snapshot(&place, "v1").unwrap();
    let list = |dir: &str| -> Result<Vec<String>, String> {
        let batches = old.list(Path::new(dir), 2).map_err(|err| err.to_string())?;
        let entries = batches.flat_map(|batch| batch.unwrap());
        Ok(entries.map(|e| e.name.into_string().unwrap()).collect())
    };
    assert_eq!(list("/").unwrap(), [".gitattributes", "dir", "many", "not"]);
    assert_eq!(list("/dir/deep").unwrap(), ["ü ' (1)"]);
    assert!(list("/nowhere").is_err());
    assert!(list("/not").is_err());
    assert!(old.is_folder(Path::new("/dir")) && !old.is_folder(Path::new("/not")));
    // More than are asked for one by one.
    for i in 0..30 {
        assert_eq!(list(&format!("/many/{i}")).unwrap(), ["f"]);
    }
    assert!(list("/nowhere").is_err());
    assert_eq!(list("/dir").unwrap(), ["a.crlf", "deep"]);
    let batch = old.list(Path::new("/"), 9).unwrap().next().unwrap();
    let entries = batch.unwrap();
    assert_eq!(entries[1].kind, EntryKind::Dir);
    assert_eq!((&entries[3].kind, entries[3].size), (&EntryKind::File, 1));
    assert_eq!(entries[3].modified, Some(old.time()));

    let read = |file: &str| old.read(Path::new(file)).unwrap();
    assert_eq!(read("/dir/deep/ü ' (1)"), b"old");
    assert_eq!(read("/dir/a.crlf"), b"1\n2\n");
    assert!(old.read(Path::new("/dir")).is_err());

    let export = |wanted: &[&str]| {
        let out = Folder::new();
        let dest = out.path.join("to");
        fs::create_dir(&dest).unwrap();
        let wanted: Vec<_> = wanted.iter().map(PathBuf::from).collect();
        old.export(false, &wanted, &dest, &|| false).map(|()| out)
    };
    let out = export(&["/dir/a.crlf", "/dir/deep", "/not"]).unwrap();
    let to = |file: &str| fs::read_to_string(out.path.join("to").join(file));
    // As in the working folder, and `export-ignore` does not matter.
    assert_eq!(to("dir/a.crlf").unwrap(), "1\r\n2\r\n");
    assert_eq!(to("dir/deep/ü ' (1)").unwrap(), "old");
    assert_eq!(to("not").unwrap(), "x");
    assert!(to("many/1/f").is_err());
    assert_eq!(fs::read_dir(&out.path).unwrap().count(), 1);
    let all = export(&["/"]).unwrap();
    assert!(all.path.join("to/many/29/f").is_file());
    assert!(export(&["/nowhere"]).is_err());
    assert!(repo.short().is_empty());
}

#[cfg(unix)]
#[test]
fn links_and_submodules_in_a_commit() {
    use dc_core::{EntryKind, FileSource as _};
    use std::os::unix::fs::PermissionsExt as _;
    let repo = Folder::repository(&["run"]);
    let run = repo.path.join("run");
    fs::set_permissions(run, fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink("../away", repo.path.join("link")).unwrap();
    repo.git(&["init", "-q", "sub"]);
    repo.git(&["-C", "sub", "commit", "-q", "--allow-empty", "-m", "s"]);
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "2"]);
    let now = git().snapshot(&repo.place().repo, "HEAD").unwrap();
    let list = |dir: &str| {
        let batches = now.list(Path::new(dir), 9).unwrap();
        batches.flat_map(|b| b.unwrap()).collect::<Vec<_>>()
    };
    let entries = list("/");
    let link = EntryKind::Symlink {
        target: "../away".into(),
        target_is_dir: None,
    };
    let kinds: Vec<_> = entries.iter().map(|e| e.kind.clone()).collect();
    assert_eq!(kinds, [link, EntryKind::File, EntryKind::Dir]);
    assert_eq!(entries[1].mode, Some(0o100755));
    assert!(list("/sub").is_empty());
    let out = Folder::new();
    let dest = out.path.join("to");
    fs::create_dir(&dest).unwrap();
    now.export(false, &["/".into()], &dest, &|| false).unwrap();
    let mode = dest.join("run").metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o111, 0o111);
    assert_eq!(
        fs::read_link(dest.join("link")).unwrap(),
        Path::new("../away")
    );
    assert!(dest.join("sub").is_dir());
}

#[test]
fn stashing() {
    use dc_git::Applied;
    let repo = Folder::repository(&["a", "b", "c"]);
    let place = repo.place().repo;
    let stash = |new| quietly(|talk| git().stash(&place, false, "-x: my\nwork", new, talk));
    let entries = || git().stashes(&place).unwrap();
    let back = |remove| {
        let entry = &entries()[0];
        quietly(|talk| git().unstash(&place, false, entry, remove, talk))
    };
    assert!(entries().is_empty());
    assert!(matches!(stash(true), Err(GitError::NoChanges)));

    repo.write("a", "staged");
    repo.git(&["add", "a"]);
    repo.write("a", "changed again");
    fs::remove_file(repo.path.join("b")).unwrap();
    repo.write("new/ü", "new");
    let changed = [" D b", "?? new/ü", "MM a"];
    assert_eq!(repo.short(), changed);
    stash(false).unwrap();
    assert_eq!(repo.short(), ["?? new/ü"]);
    assert_eq!(back(true).unwrap(), Applied::Done);
    assert_eq!(repo.short(), changed);
    stash(true).unwrap();
    assert!(repo.short().is_empty());
    assert_eq!(entries()[0].text, "On main: -x: my work");
    let files = git().stashed_files(&place, &entries()[0]).unwrap();
    assert_eq!(files, ["a", "b", "new/ü"].map(PathBuf::from));

    // Nothing is written if something is in the way.
    repo.write("new/ü", "other");
    let blocked = |file: &str| match back(false) {
        Err(GitError::InTheWay(files)) => assert_eq!(files, [PathBuf::from(file)]),
        other => panic!("{other:?}"),
    };
    blocked("new/ü");
    assert_eq!(repo.short(), ["?? new/ü"]);
    fs::remove_dir_all(repo.path.join("new")).unwrap();
    repo.write("new", "a file");
    blocked("new/ü");
    fs::remove_file(repo.path.join("new")).unwrap();
    repo.write("a", "mine");
    blocked("a");
    assert_eq!(repo.short(), [" M a"]);
    repo.git(&["restore", "a"]);
    // Others are not.
    repo.write("c", "mine");
    assert_eq!(back(false).unwrap(), Applied::Done);
    assert_eq!(repo.short(), [" D b", " M c", "?? new/ü", "MM a"]);
    repo.git(&["reset", "-q", "--hard"]);
    fs::remove_dir_all(repo.path.join("new")).unwrap();

    // The file is another one by now.
    repo.write("a", "more\n");
    repo.git(&["commit", "-qam", "more"]);
    assert_eq!(back(true).unwrap(), Applied::Conflicts);
    assert_eq!(entries().len(), 1);
    repo.git(&["reset", "-q", "--hard"]);
    fs::remove_dir_all(repo.path.join("new")).unwrap();

    // Of several the right one goes.
    let old = entries().remove(0);
    repo.write("c", "newer");
    stash(false).unwrap();
    git().drop_stashed(&place, false, &old).unwrap();
    assert_eq!(entries().len(), 1);
    assert_ne!(entries()[0], old);
    let again = git().drop_stashed(&place, false, &old);
    assert!(matches!(again, Err(GitError::NotStashed)));
    assert_eq!(back(true).unwrap(), Applied::Done);
    assert_eq!(repo.short(), [" M c"]);
    assert!(entries().is_empty());
}

#[test]
fn stashing_where_the_staged_does_not_fit() {
    use dc_git::Applied;
    let repo = Folder::new();
    repo.git(&["init", "-q", "-b", "main"]);
    repo.write("a", "1\n2\n3\n4\n5\n6\n7\n8\n9\n");
    repo.write(".gitignore", "*.o\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "1"]);
    let place = repo.place().repo;
    let stash = || quietly(|talk| git().stash(&place, false, "", true, talk));
    let back = || {
        let entry = &git().stashes(&place).unwrap()[0];
        quietly(|talk| git().unstash(&place, false, entry, true, talk))
    };
    // The end is staged, and then taken back in the file.
    repo.write("a", "1\n2\n3\n4\n5\n6\n7\n8\nstaged\n");
    repo.git(&["add", "a"]);
    repo.write("a", "first\n2\n3\n4\n5\n6\n7\n8\n9\n");
    stash().unwrap();
    repo.write("a", "1\n2\n3\n4\n5\n6\n7\n8\nother\n");
    repo.git(&["commit", "-qam", "2"]);
    assert_eq!(back().unwrap(), Applied::Unstaged);
    assert_eq!(repo.short(), [" M a"]);
    let text = fs::read_to_string(repo.path.join("a")).unwrap();
    assert_eq!(text, "first\n2\n3\n4\n5\n6\n7\n8\nother\n");
    repo.git(&["reset", "-q", "--hard"]);

    // An ignored file is not written over either.
    repo.write("x.o", "theirs");
    repo.git(&["add", "-f", "x.o"]);
    stash().unwrap();
    repo.write("x.o", "precious");
    assert!(matches!(back(), Err(GitError::InTheWay(_))));
    assert_eq!(
        fs::read_to_string(repo.path.join("x.o")).unwrap(),
        "precious"
    );
    fs::remove_file(repo.path.join("x.o")).unwrap();

    // Not in the middle of a merge, which git would forget.
    repo.git(&["switch", "-qc", "topic"]);
    repo.git(&["commit", "-q", "--allow-empty", "-m", "topic"]);
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-ff", "--no-commit", "topic"]);
    repo.write("a", "x");
    assert!(matches!(stash(), Err(GitError::Unfinished(_))));
}

#[test]
fn the_sides_of_a_conflict() {
    use dc_git::Sides;
    let repo = Folder::repository(&["a", "gone"]);
    repo.git(&["switch", "-qc", "topic"]);
    repo.write("a", "topic");
    repo.write("new", "topic");
    fs::remove_file(repo.path.join("gone")).unwrap();
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "topic"]);
    repo.git(&["switch", "-q", "main"]);
    repo.write("a", "main");
    repo.write("new", "main");
    repo.write("gone", "main");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "main"]);

    let sides = |file: &str| {
        let dir = Folder::new();
        let place = repo.place().repo;
        let sides = git().sides(&place, false, Path::new(file), &dir.path)?;
        Ok::<_, GitError>(match sides {
            Sides::Files { base, mine, theirs } => {
                let read = |path: &PathBuf| fs::read_to_string(path).unwrap();
                format!("{:?} {} {}", base.is_some(), read(&mine), read(&theirs))
            }
            Sides::Gone { mine, theirs } => format!("gone {mine} {theirs}"),
        })
    };
    assert!(matches!(sides("a"), Err(GitError::NoConflict)));
    repo.try_git(&["merge", "topic"]);
    assert_eq!(sides("a").unwrap(), "true main topic");
    assert_eq!(sides("new").unwrap(), "false main topic");
    assert_eq!(sides("gone").unwrap(), "gone false true");
    repo.git(&["merge", "--abort"]);
    // Mine are the commits of the branch, though git builds on the other.
    repo.git(&["switch", "-q", "topic"]);
    repo.try_git(&["rebase", "main"]);
    assert_eq!(sides("a").unwrap(), "true topic main");
    assert_eq!(sides("gone").unwrap(), "gone true false");
}

#[test]
fn cloning() {
    let team = Team::new();
    let into = Folder::new();
    let url = team.server.path.to_str().unwrap();
    let clone = |url: &str, name: &str| quietly(|talk| git().clone_to(&into.path, url, name, talk));
    clone(url, "new").unwrap();
    assert!(into.path.join("new/a").exists());
    assert!(matches!(clone(url, "new"), Err(GitError::Local(_))));
    assert!(matches!(
        clone("ext::sh -c id", "x"),
        Err(GitError::Failed(_))
    ));
    assert!(!into.path.join("x").exists());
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
    fn a_commit_runs_filters_only_when_trusted() {
        use dc_core::FileSource as _;
        let repo = Folder::repository(&["a"]);
        repo.write(".gitattributes", "a filter=evil\n");
        repo.git(&["add", "."]);
        repo.git(&["commit", "-qm", "2"]);
        let (sprung, program) = trap(&repo, "cat");
        repo.git(&["config", "filter.evil.smudge", &program]);
        // Hooks git runs whenever it writes an index.
        fs::create_dir_all(repo.path.join(".git/hooks")).unwrap();
        fs::copy(&program, repo.path.join(".git/hooks/post-index-change")).unwrap();
        let now = git().snapshot(&repo.place().repo, "HEAD").unwrap();
        now.list(Path::new("/"), 9).unwrap().count();
        now.read(Path::new("/a")).unwrap();
        let out = Folder::new();
        let dest = out.path.join("to");
        fs::create_dir(&dest).unwrap();
        let export = |trusted| now.export(trusted, &["/a".into()], &dest, &|| false);
        assert!(matches!(export(false), Err(GitError::NotTrusted)));
        assert!(!sprung.exists());
        repo.git(&["config", "--unset", "filter.evil.smudge"]);
        export(false).unwrap();
        assert!(!sprung.exists(), "a hook was run");
        repo.git(&["config", "filter.evil.smudge", &program]);
        fs::remove_file(dest.join("a")).unwrap();
        export(true).unwrap();
        assert!(sprung.exists());
    }

    #[test]
    fn stashing_runs_no_hook_unasked() {
        let repo = Folder::repository(&["a"]);
        let (sprung, program) = trap(&repo, "");
        fs::create_dir_all(repo.path.join(".git/hooks")).unwrap();
        fs::copy(&program, repo.path.join(".git/hooks/post-index-change")).unwrap();
        repo.write("a", "2");
        let place = repo.place().repo;
        let stash = |trusted| quietly(|talk| git().stash(&place, trusted, "", true, talk));
        assert!(matches!(stash(false), Err(GitError::WouldRun(_))));
        assert!(!sprung.exists());
        stash(true).unwrap();
        assert!(sprung.exists());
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
    fn a_hook_is_run_by_switching_only_when_trusted() {
        let folder = Folder::repository(&["a"]);
        let (sprung, program) = trap(&folder, "");
        fs::copy(program, folder.path.join(".git/hooks/post-checkout")).unwrap();
        let repo = folder.place().repo;
        let new = Switch::New("new".into());
        let switch = |trusted| quietly(|talk| git().switch(&repo, trusted, &new, talk));
        assert!(matches!(switch(false), Err(GitError::WouldRun(_))));
        assert!(!sprung.exists());
        assert_ne!(folder.status().head.branch.as_deref(), Some("new"));
        switch(true).unwrap();
        assert!(sprung.exists());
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
    fn a_server_is_asked_only_when_trusted() {
        let team = Team::new();
        let we = &team.we;
        let repo = we.place().repo;
        let (sprung, program) = trap(we, "exit 1");
        let refused = |done: Result<(), GitError>| match done {
            Err(GitError::WouldRun(programs)) => programs,
            other => panic!("{other:?}"),
        };
        let fetch = |trusted| quietly(|talk| git().fetch(&repo, trusted, talk));
        let pull = || quietly(|talk| git().pull(&repo, false, talk)).map(drop);
        let push = || match git().destination(&repo).unwrap() {
            Push::To(to) => quietly(|talk| git().push(&repo, false, &to, talk)).map(drop),
            other => panic!("{other:?}"),
        };
        fetch(false).unwrap();
        pull().unwrap();
        // A folder has hooks of its own.
        let own = format!("hooks in {}", team.server.path.display());
        assert_eq!(refused(push()), [own]);
        we.git(&["config", "remote.origin.pushurl", "https://localhost:1/x"]);

        for name in [
            "core.sshCommand",
            "core.gitProxy",
            "core.askPass",
            "core.alternateRefsCommand",
            "credential.helper",
            "credential.https://localhost.helper",
            "remote.origin.uploadpack",
            "remote.origin.receivepack",
            "remote.origin.vcs",
            "protocol.ext.allow",
            "gpg.program",
        ] {
            we.git(&["config", name, &program]);
            let shown = [name.to_lowercase()];
            assert_eq!(refused(fetch(false)), shown);
            assert_eq!(refused(pull()), shown);
            assert_eq!(refused(push()), shown);
            we.git(&["config", "--unset", name]);
        }
        we.git(&["config", "merge.x.driver", &program]);
        assert_eq!(refused(pull()), ["merge.x.driver"]);
        we.git(&["config", "--unset", "merge.x.driver"]);
        let hooks = we.path.join(".git/hooks");
        fs::create_dir_all(&hooks).unwrap();
        fs::copy(&program, hooks.join("post-merge")).unwrap();
        assert_eq!(refused(pull()), ["post-merge"]);
        fs::copy(&program, hooks.join("pre-push")).unwrap();
        assert_eq!(refused(push()), ["pre-push"]);
        fetch(false).unwrap();
        assert!(!sprung.exists());

        we.git(&["config", "remote.origin.uploadpack", &program]);
        assert!(matches!(fetch(true), Err(GitError::Failed(_))));
        assert!(sprung.exists());
    }

    #[test]
    fn stopping_ends_what_git_started() {
        let team = Team::new();
        let repo = team.we.place().repo;
        let (sprung, program) = trap(&team.we, "exec sleep 60");
        team.we
            .git(&["config", "remote.origin.uploadpack", &program]);
        let start = std::time::Instant::now();
        let stopped = git().fetch(
            &repo,
            true,
            &mut dc_git::Talk {
                stopped: &|| sprung.exists(),
                said: &mut |_, _| {},
            },
        );
        assert!(matches!(stopped, Err(GitError::Stopped)));
        assert!(start.elapsed().as_secs() < 20);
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
