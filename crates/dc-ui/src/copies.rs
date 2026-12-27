// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Copies of files that are in archives, on servers or in plugins, made so
//! that they can be opened (ADR-000076; upstream `ShowFileExecuteYourSelf`
//! and `ChooseArchive`, `doublecmd/src/filesources/`). A copy of an archive
//! can be shown in a panel, as if it were still where it came from.
//!
//! Copies to edit (ADR-000136; upstream `TEditorWaitData`) are watched: what
//! the editor saves goes back to where the file is from.

use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    fs::Permissions,
    io,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
    time::SystemTime,
};

use dc_dnd::{Cancel, Staging};

use crate::{
    drag::{DragEntry, promise},
    location::Location,
};

/// Where a copy is from.
#[derive(Clone, Debug)]
struct Origin {
    dir: Location,
    name: OsString,
    state: State,
}

/// What the original was like: a changed one is copied again.
#[derive(Clone, Debug, PartialEq, Eq)]
struct State {
    size: u64,
    modified: Option<SystemTime>,
    /// The archive it is in.
    archive: Option<(u64, Option<SystemTime>)>,
}

static COPIES: Mutex<Option<HashMap<PathBuf, Origin>>> = Mutex::new(None);

fn copies() -> MutexGuard<'static, Option<HashMap<PathBuf, Origin>>> {
    COPIES.lock().unwrap_or_else(|e| e.into_inner())
}

/// The file to open.
pub struct Original {
    /// Its folder.
    pub dir: Location,
    /// Its name there.
    pub name: OsString,
    /// As listed.
    pub size: u64,
    /// As listed.
    pub modified: Option<SystemTime>,
}

/// A read-only copy of `file`, the one made before if nothing has changed.
/// Blocking.
pub fn fetch(file: &Original, cancel: &Cancel) -> io::Result<PathBuf> {
    fetch_to(&Staging::default_location(), file, cancel)
}

fn fetch_to(staging: &Staging, file: &Original, cancel: &Cancel) -> io::Result<PathBuf> {
    let state = file.state()?;
    let known = copies().as_ref().and_then(|copies| {
        let same = |o: &&Origin| o.dir == file.dir && o.name == file.name && o.state == state;
        let (path, _) = copies.iter().find(|(_, o)| same(o))?;
        Some(path.clone())
    });
    if let Some(path) = known.filter(|path| path.is_file()) {
        return Ok(path);
    }
    let path = copy(staging, file, true, cancel)?;
    let origin = Origin {
        dir: file.dir.clone(),
        name: file.name.clone(),
        state,
    };
    copies()
        .get_or_insert_default()
        .insert(path.clone(), origin);
    Ok(path)
}

impl Original {
    fn state(&self) -> io::Result<State> {
        let archive = match &self.dir {
            Location::Archive { archive, .. } => {
                let about = archive.metadata()?;
                Some((about.len(), about.modified().ok()))
            }
            _ => None,
        };
        Ok(State {
            size: self.size,
            modified: self.modified,
            archive,
        })
    }
}

/// Makes the copy.
fn copy(
    staging: &Staging,
    file: &Original,
    read_only: bool,
    cancel: &Cancel,
) -> io::Result<PathBuf> {
    let entry = DragEntry {
        name: file.name.clone(),
        is_dir: false,
        size: file.size,
    };
    let promise = promise(&file.dir, &entry).map_err(io::Error::other)?;
    let name = Path::new(&file.name)
        .file_name()
        .ok_or(io::ErrorKind::InvalidInput)?;
    // Private, as other users may not see what is in the archive.
    let dir = staging.session_dir(uuid::Uuid::new_v4());
    make_private_dir(&dir)?;
    let path = dir.join(name);
    let made = promise.write_to(&path, cancel).and_then(|()| {
        cancel.check()?;
        // Not through a link an archive may have made of it.
        let about = path.symlink_metadata()?;
        if !about.is_file() {
            return Err(io::Error::other("not a regular file"));
        }
        // Changes would be lost, so programs should say so.
        let permissions = with_read_only(about.permissions(), read_only);
        std::fs::set_permissions(&path, permissions)
    });
    if let Err(err) = made {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(err);
    }
    Ok(path)
}

fn with_read_only(mut permissions: Permissions, read_only: bool) -> Permissions {
    #[cfg(unix)]
    if !read_only {
        // Only for the user, not for everyone.
        use std::os::unix::fs::PermissionsExt as _;
        let mode = permissions.mode();
        permissions.set_mode(mode | 0o600);
        return permissions;
    }
    permissions.set_readonly(read_only);
    permissions
}

pub(crate) fn make_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// The folder and name that the archive `path` is a copy of, if it is one.
pub fn origin(path: &Path) -> Option<(Location, OsString)> {
    let copies = copies();
    let origin = copies.as_ref()?.get(path)?;
    Some((origin.dir.clone(), origin.name.clone()))
}

/// `location`, or the place in a copy if it leads through an archive there
/// is a copy of: the copy is what can be listed.
pub fn resolve(mut location: Location) -> Location {
    loop {
        let next = copies().as_ref().and_then(|copies| {
            copies.iter().find_map(|(path, origin)| {
                if !origin.dir.same_source(&location) || !is_archive(&origin.name) {
                    return None;
                }
                let outer = origin.dir.entry_path(&origin.name);
                let rest = location.source_path().strip_prefix(outer).ok()?;
                Some(Location::Archive {
                    archive: path.clone(),
                    inner: Path::new("/").join(rest),
                })
            })
        });
        match next {
            Some(next) => location = next,
            None => return location,
        }
    }
}

fn is_archive(name: &OsStr) -> bool {
    Path::new(name)
        .file_name()
        .is_some_and(crate::archives::is_archive)
}

/// What a copy on disk is like; another one means that it was saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    size: u64,
    modified: Option<SystemTime>,
}

impl Stamp {
    /// `None` while an editor replaces the file.
    fn of(path: &Path) -> Option<Self> {
        let about = path.metadata().ok()?;
        Some(Self {
            size: about.len(),
            modified: about.modified().ok(),
        })
    }
}

/// A copy in an editor.
struct Edited {
    dir: Location,
    name: OsString,
    /// The original the copy was made from.
    state: State,
    /// As it is where it came from.
    saved: Stamp,
    /// At the last look.
    seen: Stamp,
    /// Already handed out by [`changed`].
    offered: Option<Stamp>,
}

static EDITED: Mutex<Option<HashMap<PathBuf, Edited>>> = Mutex::new(None);

fn edited() -> MutexGuard<'static, Option<HashMap<PathBuf, Edited>>> {
    EDITED.lock().unwrap_or_else(|e| e.into_inner())
}

/// An edited copy to put back.
#[derive(Clone, Debug)]
pub struct Change {
    /// The copy.
    pub path: PathBuf,
    /// Where it goes.
    pub dir: Location,
    /// The name of the original there.
    pub name: OsString,
    /// What was saved.
    pub stamp: Stamp,
}

/// A copy of `file` that can be changed, and is watched from now on. The one
/// there is already if that is as good, or has changes that did not go back
/// yet. Blocking.
pub fn fetch_to_edit(file: &Original, cancel: &Cancel) -> io::Result<PathBuf> {
    edit_in(&Staging::default_location(), file, cancel)
}

fn edit_in(staging: &Staging, file: &Original, cancel: &Cancel) -> io::Result<PathBuf> {
    let state = file.state()?;
    let known = edited().as_ref().and_then(|edited| {
        let good = |(path, e): &(&PathBuf, &Edited)| {
            let now = Stamp::of(path);
            e.dir == file.dir
                && e.name == file.name
                && now.is_some_and(|now| now != e.saved || e.state == state)
        };
        edited.iter().find(good).map(|(path, _)| path.clone())
    });
    if let Some(path) = known {
        return Ok(path);
    }
    let path = copy(staging, file, false, cancel)?;
    let stamp = Stamp::of(&path).ok_or(io::ErrorKind::NotFound)?;
    let new = Edited {
        dir: file.dir.clone(),
        name: file.name.clone(),
        state,
        saved: stamp,
        seen: stamp,
        offered: None,
    };
    edited().get_or_insert_default().insert(path.clone(), new);
    Ok(path)
}

/// The edited copies that were saved since they were last handed out, once
/// they have stayed the same between two calls: an editor may still be
/// writing. `None` if none is watched. Blocking.
pub fn changed() -> Option<Vec<Change>> {
    let mut edited = edited();
    let edited = edited.as_mut().filter(|edited| !edited.is_empty())?;
    let mut changes = Vec::new();
    for (path, copy) in edited {
        let Some(now) = Stamp::of(path) else { continue };
        let settled = std::mem::replace(&mut copy.seen, now) == now;
        if settled && now != copy.saved && copy.offered != Some(now) {
            copy.offered = Some(now);
            changes.push(Change {
                path: path.clone(),
                dir: copy.dir.clone(),
                name: copy.name.clone(),
                stamp: now,
            });
        }
    }
    Some(changes)
}

/// `change` is where it came from now.
pub fn put_back(change: &Change) {
    if let Some(copy) = edited().as_mut().and_then(|e| e.get_mut(&change.path)) {
        copy.saved = change.stamp;
    }
}

/// Whether copies are being edited.
pub fn any_edited() -> bool {
    edited().as_ref().is_some_and(|edited| !edited.is_empty())
}

/// The names of the files with changes that did not go back. Blocking.
pub fn not_put_back() -> Vec<String> {
    let edited = edited();
    let mut names: Vec<String> = (edited.iter().flatten())
        .filter(|(path, copy)| Stamp::of(path).is_some_and(|now| now != copy.saved))
        .map(|(_, copy)| copy.name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Whether there are copies to remove before the program ends.
pub fn any() -> bool {
    copies().as_ref().is_some_and(|copies| !copies.is_empty()) || any_edited()
}

/// Removes all copies. Blocking.
pub fn clean_up() {
    let all = copies().take().unwrap_or_default();
    let edited = edited().take().unwrap_or_default();
    let paths = all.keys().chain(edited.keys());
    for dir in paths.filter_map(|path| path.parent()) {
        if let Err(err) = std::fs::remove_dir_all(dir) {
            tracing::warn!(dir = %dir.display(), "opened copy not removed: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{Target, Transfer, plan_delete, plan_pack, plan_put_back, plan_transfer};

    fn tar(path: &Path, name: &str, data: &[u8]) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(name), data).unwrap();
        let settings = dc_config::Settings::default().file_operations;
        let planned = plan_pack(dir.path(), &[name.into()], path, false, &settings).unwrap();
        let (asker, _questions) = dc_core::ask::ChannelAsker::new();
        let control = dc_core::Control::new();
        let mut ctx = dc_core::OpContext::new(control, Box::new(asker), None);
        let mut operation = planned.operation;
        operation.run(&mut ctx).unwrap();
    }

    /// The copies are one list for the whole program, and `clean_up` empties
    /// it: these tests run one after the other.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    #[test]
    fn archives_in_archives() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let staging = Staging::at(dir.path().join("staging"));
        let (inner, outer) = (dir.path().join("in.tar.zst"), dir.path().join("out.zip"));
        tar(&inner, "readme.txt", b"hello");
        tar(&outer, "in.tar.zst", &std::fs::read(&inner).unwrap());

        let root = Location::archive_root(outer.clone());
        let file = |dir: &Location, name: &str| Original {
            dir: dir.clone(),
            name: name.into(),
            size: 1,
            modified: None,
        };
        let cancel = Cancel::new();
        let get = |file: &Original| fetch_to(&staging, file, &cancel);
        let copy = get(&file(&root, "in.tar.zst")).unwrap();
        assert!(copy.metadata().unwrap().permissions().readonly());
        assert_eq!(get(&file(&root, "in.tar.zst")).unwrap(), copy);

        // It looks like a folder of the outer archive.
        let nested = Location::archive_root(copy.clone());
        let shown = format!("{}/in.tar.zst/", outer.display());
        assert_eq!(nested.to_string(), shown);
        assert_eq!(
            nested.parent().unwrap(),
            (root.clone(), "in.tar.zst".into())
        );
        assert_eq!(nested.outermost(), root);
        let base = Location::Local("/".into());
        assert_eq!(Location::parse(&shown, &base).unwrap(), nested);
        let sub = nested.child(OsStr::new("a"));
        assert_eq!(Location::parse(&sub.to_string(), &base).unwrap(), sub);
        assert_eq!(Location::parse("..", &sub).unwrap(), nested);
        assert_eq!(Location::parse("../..", &sub).unwrap(), root);

        // And what is in it can be opened in turn.
        let text = get(&file(&nested, "readme.txt")).unwrap();
        assert_eq!(std::fs::read(text).unwrap(), b"hello");

        // Changes would be lost.
        let settings = dc_config::Settings::default().file_operations;
        let names: [OsString; 1] = ["readme.txt".into()];
        let local = Location::Local(dir.path().to_owned());
        let plan = |how, from: &Location, to: &Location| {
            plan_transfer(how, from, &names, &Target::Into(to.clone()), &settings).map(|_| ())
        };
        assert!(plan(Transfer::Copy, &nested, &local).is_ok());
        assert!(plan(Transfer::Move, &nested, &local).is_err());
        assert!(plan(Transfer::Copy, &local, &nested).is_err());
        assert!(plan_delete(&nested, &names, false, &settings).is_err());
        assert!(plan_pack(dir.path(), &names, &copy, false, &settings).is_err());

        // A changed archive is read again; a failure leaves nothing.
        tar(&outer, "more.txt", b"more");
        assert_ne!(get(&file(&root, "in.tar.zst")).unwrap(), copy);
        let count = || std::fs::read_dir(staging.root()).unwrap().count();
        let before = count();
        assert!(get(&file(&root, "missing")).is_err());
        cancel.cancel();
        assert!(get(&file(&root, "more.txt")).is_err());
        assert_eq!(count(), before);

        clean_up();
        assert!(!any() && count() == 0);
    }

    #[test]
    fn edited_copies_are_noticed_when_saved() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let staging = Staging::at(dir.path().join("staging"));
        let archive = dir.path().join("edit.zip");
        tar(&archive, "readme.txt", b"hello");
        let file = Original {
            dir: Location::archive_root(archive.clone()),
            name: "readme.txt".into(),
            size: 5,
            modified: None,
        };
        let copy = edit_in(&staging, &file, &Cancel::new()).unwrap();
        assert!(!copy.metadata().unwrap().permissions().readonly());
        let mine = || -> Vec<Change> {
            let all = changed().unwrap();
            all.into_iter().filter(|c| c.path == copy).collect()
        };
        assert!(mine().is_empty() && mine().is_empty());
        std::fs::write(&copy, "hello, world").unwrap();
        // Another one may follow at once.
        assert!(mine().is_empty());
        let change = mine().pop().unwrap();
        assert!(mine().is_empty(), "once is enough");
        assert_eq!(not_put_back(), ["readme.txt"]);
        // The changed copy is the one to go on with.
        assert_eq!(edit_in(&staging, &file, &Cancel::new()).unwrap(), copy);

        let settings = dc_config::Settings::default().file_operations;
        let mut planned = plan_put_back(&change, &settings).unwrap();
        let (asker, _questions) = dc_core::ask::ChannelAsker::new();
        let control = dc_core::Control::new();
        let mut ctx = dc_core::OpContext::new(control, Box::new(asker), None);
        assert!(planned.operation.run(&mut ctx).unwrap().complete);
        assert!(not_put_back().is_empty());
        let again = edit_in(&staging, &file, &Cancel::new()).unwrap();
        assert_ne!(again, copy, "the archive is another one now");
        assert_eq!(std::fs::read(again).unwrap(), b"hello, world");
        assert!(crate::ops::can_put_back(&file.dir).is_ok());
    }
}
