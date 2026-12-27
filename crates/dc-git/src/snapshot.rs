// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A commit as a tree of files, only to read.

use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    fs,
    io::{self, BufRead as _, BufReader, Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Stdio},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, SystemTime},
};

use dc_core::{
    Capabilities, EntryKind, FileEntry, FileSource, Listing, SourceError,
    host::{self, Lifetime},
};

use crate::{
    blob::{Object, git_name},
    repo::Repo,
    run::{Git, GitError, failed},
    status::path,
};

/// After so many folders the rest is read at once: a git for each of
/// thousands takes long.
const SINGLY: usize = 16;

/// Names in one call of git; Windows allows 32 KiB for all.
const NAMES: usize = 100;

/// Something with a commit that can be looked at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Named {
    /// What git finds it by.
    pub name: String,
    pub kind: Name,
    /// The first line of the commit's message.
    pub subject: String,
    pub time: Option<SystemTime>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Name {
    Branch,
    /// Of a server.
    Remote,
    Tag,
    Commit,
}

impl Git {
    /// The branches and tags, and the last `commits` commits of the current
    /// branch.
    pub fn named(&self, repo: &Repo, commits: usize) -> Result<Vec<Named>, GitError> {
        let seconds = |text: &str| {
            let time = Duration::from_secs(text.parse().ok()?);
            Some(SystemTime::UNIX_EPOCH + time)
        };
        let mut command = self.look(repo);
        command.args(["for-each-ref", "--sort=-creatordate"]);
        command.arg("--format=%(refname)%00%(symref)%00%(creatordate:unix)%00%(contents:subject)");
        command.args(["refs/heads", "refs/tags", "refs/remotes"]);
        let out = Self::output(command)?;
        if !out.status.success() {
            return Err(failed(&out));
        }
        let mut found = Vec::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let fields: Vec<&str> = line.splitn(4, '\0').collect();
            let [full, "", time, subject] = fields[..] else {
                continue;
            };
            let kinds = [
                ("refs/heads/", Name::Branch),
                ("refs/tags/", Name::Tag),
                ("refs/remotes/", Name::Remote),
            ];
            let kind = kinds
                .iter()
                .find_map(|(start, kind)| Some((full.strip_prefix(start)?, *kind)));
            if let Some((name, kind)) = kind {
                found.push(Named {
                    name: name.to_owned(),
                    kind,
                    subject: subject.to_owned(),
                    time: seconds(time),
                });
            }
        }
        found.sort_by_key(|named| match named.kind {
            Name::Branch => 0,
            Name::Tag => 1,
            _ => 2,
        });
        if self.has_commit(repo)? {
            let mut command = self.look(repo);
            command.args(["log", "--no-show-signature", "--no-color", "-n"]);
            command.arg(commits.to_string());
            command.args(["--format=%h%x00%ct%x00%s", "HEAD", "--"]);
            let out = Self::output(command)?;
            if !out.status.success() {
                return Err(failed(&out));
            }
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let fields: Vec<&str> = line.splitn(3, '\0').collect();
                if let [id, time, subject] = fields[..] {
                    found.push(Named {
                        name: id.to_owned(),
                        kind: Name::Commit,
                        subject: subject.to_owned(),
                        time: seconds(time),
                    });
                }
            }
        }
        Ok(found)
    }

    /// The files of the commit called `name`.
    pub fn snapshot(&self, repo: &Repo, name: &str) -> Result<Snapshot, GitError> {
        let unknown = || GitError::NoSuchVersion(name.to_owned());
        if name.is_empty() || name.starts_with('-') {
            return Err(unknown());
        }
        let mut command = self.look(repo);
        command.args(["rev-parse", "--verify", "--quiet"]);
        command.arg(format!("{name}^{{commit}}"));
        let out = Self::output(command)?;
        let id = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !out.status.success() || id.is_empty() {
            let text = String::from_utf8_lossy(&out.stderr);
            return Err(match text.contains("safe.directory") {
                true => failed(&out),
                false => unknown(),
            });
        }
        let mut command = self.look(repo);
        command.args(["log", "-1", "--no-show-signature", "--no-color"]);
        command.args(["--format=%ct", &id, "--"]);
        let out = Self::output(command)?;
        if !out.status.success() {
            return Err(failed(&out));
        }
        let seconds = String::from_utf8_lossy(&out.stdout).trim().parse();
        Ok(Snapshot {
            git: self.clone(),
            repo: repo.clone(),
            id,
            time: SystemTime::UNIX_EPOCH + Duration::from_secs(seconds.unwrap_or(0)),
            known: Mutex::default(),
            reader: Mutex::default(),
        })
    }
}

/// Something in a folder of a commit.
struct Item {
    name: OsString,
    object: Object,
    size: u64,
}

impl Item {
    /// Reads "mode type id size TAB name".
    fn parse(record: &[u8]) -> Option<(PathBuf, Self)> {
        let tab = record.iter().position(|b| *b == b'\t')?;
        let path = path(&record[tab + 1..])?;
        let about = String::from_utf8_lossy(&record[..tab]);
        let mut fields = about.split_ascii_whitespace();
        let mode = fields.next()?.to_owned();
        let id = fields.nth(1)?.to_owned();
        let item = Self {
            name: path.file_name()?.to_owned(),
            object: Object { mode, id },
            size: fields.next()?.parse().unwrap_or(0),
        };
        Some((path, item))
    }

    fn is_folder(&self) -> bool {
        self.object.mode == "040000"
    }

    fn is_link(&self) -> bool {
        self.object.mode == "120000"
    }

    /// Another repository, of which only the commit is known.
    fn is_submodule(&self) -> bool {
        self.object.mode == "160000"
    }
}

type Items = Arc<Vec<Item>>;

#[derive(Default)]
struct Known {
    folders: HashMap<PathBuf, Items>,
    whole: bool,
}

/// The files of a commit. Paths are absolute, `/` being the top folder.
pub struct Snapshot {
    git: Git,
    repo: Repo,
    id: String,
    time: SystemTime,
    known: Mutex<Known>,
    reader: Mutex<Option<Reader>>,
}

impl Snapshot {
    /// The commit's full number.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// When it was made. git has no times of files.
    pub fn time(&self) -> SystemTime {
        self.time
    }

    /// Whether `path` is a folder there.
    pub fn is_folder(&self, path: &Path) -> bool {
        self.items(inner(path)).is_ok()
    }

    /// The file or folder `path`, but no submodule, is there.
    pub fn has(&self, path: &Path) -> Result<bool, GitError> {
        let found = self.find(inner(path))?;
        Ok(found.is_some_and(|(items, at)| !items[at].is_submodule()))
    }

    /// What git calls the contents of the file `path`: the same for the same
    /// contents.
    pub fn contents_id(&self, path: &Path) -> Result<Option<String>, GitError> {
        let found = self.find(inner(path))?;
        Ok(found.map(|(items, at)| items[at].object.id.clone()))
    }

    /// The contents of the file `path` as git keeps them: line ends can be
    /// others than in the working folder. Runs no filters.
    pub fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let item = self.find(inner(path)).map_err(io::Error::other)?;
        let (items, at) = item.ok_or(io::ErrorKind::NotFound)?;
        if items[at].is_folder() || items[at].is_submodule() {
            return Err(io::ErrorKind::IsADirectory.into());
        }
        self.contents(&items[at].object.id)
    }

    /// Writes `wanted`, files and folders with all that is in them, to the
    /// same paths below the folder `dest`, as git would check them out. Runs
    /// filters, so [`GitError::NotTrusted`] if the repository brings its own
    /// and is not `trusted`.
    pub fn export(
        &self,
        trusted: bool,
        wanted: &[PathBuf],
        dest: &Path,
        stopped: &dyn Fn() -> bool,
    ) -> Result<(), GitError> {
        self.git.check_trust(&self.repo, trusted)?;
        // git's own checkout, with an index of only these files.
        let scratch = Scratch::new(dest)?;
        let index = scratch.0.join("index");
        let mut records = Vec::new();
        let mut folders = Vec::new();
        for wanted in wanted {
            let wanted = inner(wanted);
            if wanted.as_os_str().is_empty() {
                folders.push(wanted.to_owned());
                continue;
            }
            let (items, at) = self
                .find(wanted)?
                .ok_or_else(|| GitError::Failed(format!("{}: not there", wanted.display())))?;
            let item = &items[at];
            if item.is_folder() {
                folders.push(wanted.to_owned());
                continue;
            }
            let Object { mode, id } = &item.object;
            records.extend(format!("{mode} {id}\t").into_bytes());
            records.extend(git_name(wanted).as_encoded_bytes());
            records.push(0);
        }
        if folders.iter().any(|folder| folder.as_os_str().is_empty()) {
            records = self.tree(&[])?;
        } else {
            for folders in folders.chunks(NAMES) {
                records.extend(self.tree(folders)?);
            }
        }
        // The repository's hooks know nothing of this index.
        let work = || {
            let mut command = self.git.look(&self.repo);
            command.args(["-c", "core.hooksPath=/dev/null"]);
            command
        };
        let run = |mut command: std::process::Command, input: &[u8]| {
            command.env("GIT_INDEX_FILE", &index);
            let mut command = host::command(command, Lifetime::Ours);
            command.stdin(Stdio::piped()).stdout(Stdio::null());
            // A file, as nobody reads a pipe while we write.
            let said = scratch.0.join("said");
            command.stderr(fs::File::create(&said)?);
            let mut child = command.spawn()?;
            let wrote = child.stdin.take().map(|mut pipe| pipe.write_all(input));
            let status = loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                if stopped() {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(GitError::Stopped);
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            if !status.success() {
                let text = fs::read_to_string(&said).unwrap_or_default();
                return Err(GitError::Failed(text.trim().to_owned()));
            }
            wrote.transpose()?;
            Ok(())
        };
        let mut command = work();
        command.args(["update-index", "-z", "--index-info"]);
        run(command, &records)?;
        let mut command = work();
        let mut prefix = OsString::from("--prefix=");
        prefix.push(git_name(dest));
        prefix.push("/");
        command.args(["checkout-index", "--all", "--quiet"]);
        command.arg(prefix);
        run(command, &[])
    }

    // --- helpers ------------------------------------------------------------

    /// All files in `folders`, or in all of them, as `ls-tree` names them.
    fn tree(&self, folders: &[PathBuf]) -> Result<Vec<u8>, GitError> {
        let mut command = self.git.look(&self.repo);
        command.args(["ls-tree", "-r", "-z", "--full-tree", &self.id, "--"]);
        command.args(folders.iter().map(|folder| git_name(folder)));
        let out = Git::output(command)?;
        match out.status.success() {
            true => Ok(out.stdout),
            false => Err(failed(&out)),
        }
    }

    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn find(&self, path: &Path) -> Result<Option<(Items, usize)>, GitError> {
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return Ok(None);
        };
        let items = match self.items(folder) {
            Err(GitError::NotThere) => return Ok(None),
            items => items?,
        };
        let at = items.binary_search_by(|item| item.name.as_os_str().cmp(name));
        Ok(at.ok().map(|at| (items, at)))
    }

    /// What is in `folder`, sorted by name.
    fn items(&self, folder: &Path) -> Result<Items, GitError> {
        let mut known = self.known();
        if let Some(items) = known.folders.get(folder) {
            return Ok(items.clone());
        }
        if known.whole {
            return Err(GitError::NotThere);
        }
        let whole = known.folders.len() >= SINGLY;
        let mut command = self.git.look(&self.repo);
        command.args(["ls-tree", "-z", "-l", "--full-tree"]);
        if whole {
            command.args(["-r", "-t"]).arg(&self.id);
        } else {
            let mut place = OsString::from(format!("{}:", self.id));
            place.push(git_name(folder));
            command.arg(place);
        }
        let out = Git::output(command)?;
        if !out.status.success() {
            let error = failed(&out);
            // The folder is not in this commit, or is a file or submodule.
            let submodule = !folder.as_os_str().is_empty() && {
                drop(known);
                let found = self.find(folder)?;
                known = self.known();
                match found {
                    None => return Err(GitError::NotThere),
                    Some((items, at)) if items[at].is_submodule() => true,
                    Some((items, at)) if !items[at].is_folder() => {
                        return Err(GitError::NotThere);
                    }
                    Some(_) => false,
                }
            };
            if !submodule {
                return Err(error);
            }
        }
        let mut folders: HashMap<PathBuf, Vec<Item>> = HashMap::new();
        folders.insert(folder.to_owned(), Vec::new());
        for record in out.stdout.split(|b| *b == 0) {
            let Some((path, item)) = Item::parse(record) else {
                continue;
            };
            let inside = match whole {
                true => path.parent().unwrap_or(Path::new("")).to_owned(),
                false => folder.to_owned(),
            };
            if whole && (item.is_folder() || item.is_submodule()) {
                folders.entry(path).or_default();
            }
            folders.entry(inside).or_default().push(item);
        }
        if whole {
            // `folder` was only put in to be sure it has a list.
            known.whole = true;
        }
        for (path, mut items) in folders {
            items.sort_by(|a, b| a.name.cmp(&b.name));
            known.folders.insert(path, Arc::new(items));
        }
        Ok(known.folders[folder].clone())
    }

    fn contents(&self, id: &str) -> io::Result<Vec<u8>> {
        let mut reader = self.reader.lock().unwrap_or_else(|e| e.into_inner());
        let mut at_work = match reader.take() {
            Some(at_work) => at_work,
            None => Reader::start(&self.git, &self.repo)?,
        };
        // After an error it would be somewhere in the middle.
        let contents = at_work.read(id)?;
        *reader = Some(at_work);
        Ok(contents)
    }

    fn entry(&self, item: &Item) -> FileEntry {
        let kind = if item.is_folder() || item.is_submodule() {
            EntryKind::Dir
        } else if item.is_link() {
            let target = self.contents(&item.object.id).unwrap_or_default();
            EntryKind::Symlink {
                target: path(&target).unwrap_or_default(),
                target_is_dir: None,
            }
        } else {
            EntryKind::File
        };
        let mode = match item.object.mode.as_str() {
            "040000" | "160000" => 0o040755,
            mode => u32::from_str_radix(mode, 8).unwrap_or(0o100644),
        };
        FileEntry {
            name: item.name.clone(),
            kind,
            size: item.size,
            modified: Some(self.time),
            accessed: None,
            created: None,
            mode: Some(mode),
            uid: None,
            gid: None,
            attributes: None,
        }
    }
}

/// `path` without the `/` it starts with.
fn inner(path: &Path) -> &Path {
    path.strip_prefix("/").unwrap_or(path)
}

impl FileSource for Snapshot {
    fn capabilities(&self) -> Capabilities {
        Capabilities::LIST | Capabilities::COPY_OUT
    }

    fn list(&self, dir: &Path, batch_size: usize) -> Result<Listing, SourceError> {
        let items = self.items(inner(dir)).map_err(|err| SourceError::Io {
            path: dir.to_owned(),
            source: match err {
                GitError::NotThere => io::ErrorKind::NotFound.into(),
                err => io::Error::other(err),
            },
        })?;
        let batches: Vec<_> = items
            .chunks(batch_size.max(1))
            .map(|items| Ok(items.iter().map(|item| self.entry(item)).collect()))
            .collect();
        Ok(Box::new(batches.into_iter()))
    }

    fn real_path(&self, _: &Path) -> Option<PathBuf> {
        None
    }
}

/// A git that gives the contents of one object after the other.
struct Reader {
    child: Child,
    ask: Option<ChildStdin>,
    answers: BufReader<ChildStdout>,
}

impl Reader {
    fn start(git: &Git, repo: &Repo) -> io::Result<Self> {
        let mut command = git.look(repo);
        command.args(["cat-file", "--batch"]);
        let mut command = host::command(command, Lifetime::Ours);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn()?;
        let (ask, answers) = (child.stdin.take(), child.stdout.take());
        Ok(Self {
            child,
            ask,
            answers: BufReader::new(answers.ok_or(io::ErrorKind::BrokenPipe)?),
        })
    }

    fn read(&mut self, id: &str) -> io::Result<Vec<u8>> {
        let ask = self.ask.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        writeln!(ask, "{id}")?;
        ask.flush()?;
        // "id type size", or "id missing".
        let mut head = String::new();
        self.answers.read_line(&mut head)?;
        let size = head.split_ascii_whitespace().nth(2);
        let size: u64 = size
            .and_then(|size| size.parse().ok())
            .ok_or_else(|| io::Error::other(format!("git: {}", head.trim())))?;
        let mut contents = Vec::new();
        (&mut self.answers).take(size).read_to_end(&mut contents)?;
        let mut end = [0];
        self.answers.read_exact(&mut end)?;
        Ok(contents)
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // It ends when there are no more questions.
        self.ask = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A folder for the time of an export, next to where it goes.
struct Scratch(PathBuf);

impl Scratch {
    fn new(dest: &Path) -> io::Result<Self> {
        let mut name = dest.file_name().unwrap_or(OsStr::new("git")).to_owned();
        name.push(".index");
        let dir = dest.with_file_name(name);
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
