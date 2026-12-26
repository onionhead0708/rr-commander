// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Turning F5–F8 into core operations (upstream `TMainCommands.cm_Copy`,
//! `cm_Rename`, `cm_MakeDir`, `cm_Delete` and `uFileSourceUtil`): which
//! operation a pair of locations needs, with the options from the settings.
//!
//! Every pair of local directories and archives, copy or move: local ↔
//! local, archive → local (extract), local → archive (pack), archive →
//! archive (through a temporary directory). A move across an archive deletes
//! only what was copied (`dc_vfs_archive::transfer`). Servers take part in
//! all of it (`dc_vfs_net`), except moves from and to archives; so do file
//! system plugins (`dc_plugins::wfx`), except moves to anything but local
//! folders and themselves.

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

use dc_config::FileOperations;
use dc_core::{OpContext, OpError, OpOutcome, Operation};
use dc_plugins::{
    PackerCaps,
    wfx::{
        WfxCopyMoveOperation, WfxDeleteOperation, WfxDownloadOperation, WfxFileSource,
        WfxMakeDirOperation, WfxUploadOperation,
    },
};
use dc_vfs_archive::{
    ArchiveAccess, ArchiveToArchiveOperation, DeleteInArchiveOperation, ExtractOptions,
    MakeArchiveDirOperation, MoveInOperation, MoveOutOperation, PackOperation, PackOptions, Rename,
    source::inner_path,
};
use dc_vfs_local::{
    CopyOperation, CopyOptions, CreateDirectoryOperation, DeleteOperation, DeleteOptions,
    Destination, Mode,
};
use dc_vfs_net::{
    DeleteRemoteOperation, MakeRemoteDirOperation, Network, Place, TransferOperation,
};
use dc_vfs_trash::{TrashOperation, TrashOptions};

use crate::{
    archives::{self, Extract, can_create, is_archive, plugin_cannot},
    copies, git_tree,
    i18n::{tr, trf},
    location::Location,
};

/// Copy or move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transfer {
    /// F5.
    Copy,
    /// F6.
    Move,
}

/// Where the user sends the files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Into this directory, under their own names.
    Into(Location),
    /// One item, under a new name in this directory.
    As(Location, OsString),
}

/// An operation ready to hand to the operation manager.
pub struct Planned {
    /// What the queue shows, e.g. "Copy 3 items to /tmp".
    pub name: String,
    /// The operation.
    pub operation: Box<dyn Operation>,
}

impl std::fmt::Debug for Planned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Planned").field("name", &self.name).finish()
    }
}

/// Copy options from the settings (upstream `TFileSystemCopyOperation`
/// reads the same globals).
pub fn copy_options(settings: &FileOperations) -> CopyOptions {
    CopyOptions {
        file_exists: settings.file_exists,
        dir_exists: settings.dir_exists,
        symlinks: settings.symlinks,
        attributes: settings.copy_attributes(),
        duplicate_rename: settings.duplicate_rename,
        auto_rename_itself: false,
        buffer_size: settings.buffer_size.max(4096) as usize,
        process_comments: settings.process_comments,
        verify: settings.verify,
        check_free_space: settings.check_free_space,
        reserve_space: settings.reserve_space,
        correct_links: settings.correct_links,
        property_errors: settings.property_errors,
    }
}

fn items(count: usize) -> String {
    if count == 1 {
        "1 item".to_owned()
    } else {
        format!("{count} items")
    }
}

/// Why the archive `name` cannot be changed: what we see is a copy.
fn nested(name: &str) -> String {
    format!("{name}: an archive inside another one cannot be changed; copy it out first (F5)")
}

/// Why nothing can be changed in a commit.
pub(crate) fn read_only(location: &Location) -> String {
    trf!(
        "This is a version from git, and only to read: {location}",
        location
    )
}

/// An error if `location` is a commit, a copy, or in an archive left to a plugin that cannot do
/// `what`.
fn require(location: &Location, what: PackerCaps) -> Result<(), String> {
    match location {
        Location::Git { .. } => Err(read_only(location)),
        Location::Archive { archive, .. } if copies::origin(archive).is_some() => {
            Err(nested(&location.to_string()))
        }
        Location::Archive { archive, .. }
            if archive.file_name().is_some_and(|n| plugin_cannot(n, what)) =>
        {
            Err(format!(
                "{}: the plugin for these archives cannot {}",
                archive.display(),
                if what == PackerCaps::DELETE {
                    "delete from them"
                } else {
                    "add to them"
                }
            ))
        }
        _ => Ok(()),
    }
}

/// Plans a copy or move of `names` from `from` to `target`.
pub fn plan_transfer(
    transfer: Transfer,
    from: &Location,
    names: &[OsString],
    target: &Target,
    settings: &FileOperations,
) -> Result<Planned, String> {
    if names.is_empty() {
        return Err(tr("Nothing selected").into());
    }
    let (target_dir, new_name) = match target {
        Target::Into(dir) => (dir, None),
        Target::As(dir, name) => {
            if names.len() != 1 {
                return Err(tr("A new name needs exactly one item").into());
            }
            (dir, Some(name.clone()))
        }
    };
    let verb = match transfer {
        Transfer::Copy => "Copy",
        Transfer::Move => "Move",
    };
    let name = format!("{verb} {} to {target_dir}", items(names.len()));
    require(target_dir, PackerCaps::MODIFY)?;
    if from.git().is_some() {
        if transfer == Transfer::Move {
            return Err(read_only(from));
        }
        return via_temp(transfer, from, names, target, settings);
    }
    if transfer == Transfer::Move {
        require(from, PackerCaps::DELETE)?;
    }
    let operation: Box<dyn Operation> = match (from, target_dir) {
        // Seen to above.
        (git @ Location::Git { .. }, _) | (_, git @ Location::Git { .. }) => {
            return Err(read_only(git));
        }
        (
            Location::Plugin {
                name,
                path: from_dir,
            },
            Location::Plugin {
                name: to_name,
                path: to_dir,
            },
        ) if name == to_name => {
            let session = crate::file_systems::session(name)?;
            let mut options = copy_options(settings);
            options.auto_rename_itself = from_dir == to_dir;
            Box::new(WfxCopyMoveOperation::new(
                session,
                from_dir,
                names.to_vec(),
                to_dir,
                new_name,
                transfer == Transfer::Move,
                options,
            ))
        }
        (Location::Plugin { name, path }, Location::Local(dst)) => {
            Box::new(WfxDownloadOperation::new(
                crate::file_systems::session(name)?,
                path,
                names.to_vec(),
                dst.clone(),
                new_name,
                transfer == Transfer::Move,
                copy_options(settings),
            ))
        }
        (Location::Local(src), Location::Plugin { name, path }) => {
            Box::new(WfxUploadOperation::new(
                crate::file_systems::session(name)?,
                src.clone(),
                names.to_vec(),
                path,
                new_name,
                transfer == Transfer::Move,
                copy_options(settings),
            ))
        }
        (Location::Plugin { .. }, _) | (_, Location::Plugin { .. }) => {
            for name in [from, target_dir].into_iter().filter_map(|l| match l {
                Location::Plugin { name, .. } => Some(name),
                _ => None,
            }) {
                crate::file_systems::session(name)?;
            }
            return via_temp(transfer, from, names, target, settings);
        }
        (Location::Archive { .. }, Location::Remote { .. })
        | (Location::Remote { .. }, Location::Archive { .. }) => {
            return via_temp(transfer, from, names, target, settings);
        }
        (Location::Remote { .. }, _) | (_, Location::Remote { .. }) => {
            let (Some(source), Some(dest)) = (place(from), place(target_dir)) else {
                return Err(tr("Nothing to copy between these places").into());
            };
            let mut options = copy_options(settings);
            options.auto_rename_itself = from == target_dir;
            Box::new(TransferOperation::new(
                Network::global().clone(),
                source,
                names.to_vec(),
                dest,
                new_name,
                transfer == Transfer::Move,
                options,
            ))
        }
        (Location::Local(src), Location::Local(dst)) => {
            let sources = names.iter().map(|n| src.join(n)).collect();
            let destination = match new_name {
                Some(new_name) => Destination::As(dst.join(new_name)),
                None => Destination::Into(dst.clone()),
            };
            let mode = match transfer {
                Transfer::Copy => Mode::Copy,
                Transfer::Move => Mode::Move,
            };
            let mut options = copy_options(settings);
            // Upstream `cm_CopySamePanel`: a copy onto itself gets a free name.
            options.auto_rename_itself = src == dst;
            Box::new(CopyOperation::new(mode, sources, destination, options))
        }
        (Location::Archive { archive, inner }, Location::Local(dst)) => {
            let base = inner_path(inner);
            let items: Vec<String> = names.iter().map(|n| inner_path(&inner.join(n))).collect();
            let options = ExtractOptions {
                file_exists: settings.file_exists,
                duplicate_rename: settings.duplicate_rename,
                rename: new_name.map(|to| Rename {
                    from: inner_path(Path::new(&names[0])),
                    to: to.to_string_lossy().into_owned(),
                }),
            };
            let (archive, dst) = (archive.clone(), dst.clone());
            match transfer {
                Transfer::Copy => Box::new(Extract {
                    archive,
                    base,
                    items,
                    dest: dst,
                    options,
                }),
                Transfer::Move => Box::new(WithAccess::new(
                    archive,
                    move |from: ArchiveAccess| -> Box<dyn Operation> {
                        Box::new(MoveOutOperation::with_access(
                            from, &base, items, dst, options,
                        ))
                    },
                )),
            }
        }
        (Location::Local(src), Location::Archive { archive, inner }) => {
            let sources: Vec<PathBuf> = names.iter().map(|n| src.join(n)).collect();
            let dest = inner_path(inner);
            let options = PackOptions {
                file_exists: settings.file_exists,
                rename: new_name.map(|to| to.to_string_lossy().into_owned()),
            };
            pack(
                archive.clone(),
                dest,
                sources,
                options,
                transfer == Transfer::Move,
                false,
            )
        }
        (
            Location::Archive {
                archive: from,
                inner: from_inner,
            },
            Location::Archive {
                archive: to,
                inner: to_inner,
            },
        ) => {
            let base = inner_path(from_inner);
            let items: Vec<String> = names
                .iter()
                .map(|n| inner_path(&from_inner.join(n)))
                .collect();
            let dest = inner_path(to_inner);
            if from == to {
                let renamed = new_name.as_deref().is_some_and(|new| new != names[0]);
                if dest == base && !renamed {
                    return Err(tr("Source and target are the same directory").into());
                }
                if items
                    .iter()
                    .any(|i| dest == *i || dest.starts_with(&format!("{i}/")))
                {
                    return Err(tr("Cannot copy a directory into itself").into());
                }
            }
            let options = PackOptions {
                file_exists: settings.file_exists,
                rename: new_name.map(|to| to.to_string_lossy().into_owned()),
            };
            let to = to.clone();
            Box::new(WithAccess::new(
                from.clone(),
                move |from: ArchiveAccess| -> Box<dyn Operation> {
                    Box::new(WithAccess::new(
                        to,
                        move |to: ArchiveAccess| -> Box<dyn Operation> {
                            Box::new(ArchiveToArchiveOperation::new(
                                from,
                                &base,
                                items,
                                to,
                                &dest,
                                options,
                                transfer == Transfer::Move,
                            ))
                        },
                    ))
                },
            ))
        }
    };
    Ok(Planned { name, operation })
}

/// Packs `sources` into directory `dest` of `archive`; with `move_` they are
/// deleted once they are in it.
fn pack(
    archive: PathBuf,
    dest: String,
    sources: Vec<PathBuf>,
    options: PackOptions,
    move_: bool,
    encrypt: bool,
) -> Box<dyn Operation> {
    Box::new(WithAccess {
        encrypt,
        ..WithAccess::new(archive, move |to: ArchiveAccess| -> Box<dyn Operation> {
            if move_ {
                Box::new(MoveInOperation::with_access(to, &dest, sources, options))
            } else {
                Box::new(PackOperation::with_backend(
                    to.archive, to.writer, &dest, sources, options,
                ))
            }
        })
    })
}

/// Where a typed target `location` that was found (or is on a server,
/// where nobody has looked yet) puts the files: into it, or a single one
/// under its name. Asks the server or plugin; not for the UI thread.
pub fn remote_target(location: Location, is_folder: bool, single: bool) -> Result<Target, String> {
    if !location.is_remote() || is_folder || location.source_path().file_name().is_none() {
        return Ok(Target::Into(location));
    }
    let control = dc_core::Control::new();
    let is_dir = match &location {
        Location::Remote { server, path } => {
            dc_vfs_net::RemoteFileSource::new(Network::global().clone(), server.clone())
                .is_dir(path, &control)
        }
        Location::Plugin { name, path } => {
            WfxFileSource::new(crate::file_systems::session(name)?).is_dir(path, &control)
        }
        _ => return Ok(Target::Into(location)),
    }
    .map_err(|err| err.to_string())?;
    match location.parent() {
        Some((dir, name)) if single && !is_dir => Ok(Target::As(dir, name)),
        _ if is_dir => Ok(Target::Into(location)),
        _ => Err(format!("{location}: no such directory")),
    }
}

/// `location` for the network operations; archives have none.
fn place(location: &Location) -> Option<Place> {
    match location {
        Location::Local(dir) => Some(Place::Local(dir.clone())),
        Location::Remote { server, path } => Some(Place::Remote(server.clone(), path.clone())),
        _ => None,
    }
}

/// Between an archive, a server and a plugin: archives and plugins read and
/// write local files, so the data goes through a temporary directory.
fn via_temp(
    transfer: Transfer,
    from: &Location,
    names: &[OsString],
    target: &Target,
    settings: &FileOperations,
) -> Result<Planned, String> {
    if transfer == Transfer::Move {
        return Err(tr(
            "Between these places files can only be copied, not moved: use F5 and then F8",
        )
        .into());
    }
    let dir = match target {
        Target::Into(dir) | Target::As(dir, _) => dir,
    };
    Ok(Planned {
        name: trf!("Copy {} to {dir}", items(names.len()), dir),
        operation: Box::new(ViaTemp {
            from: from.clone(),
            names: names.to_vec(),
            target: target.clone(),
            settings: settings.clone(),
        }),
    })
}

/// Whether an edited file could go back to `dir`; else why not.
pub fn can_put_back(dir: &Location) -> Result<(), String> {
    match dir {
        // Of our own formats only 7z, unless a plugin writes it.
        Location::Archive { archive, .. }
            if archive.file_name().is_some_and(|name| {
                dc_vfs_archive::Format::from_name(name).is_some() && !can_create(name)
            }) =>
        {
            Err(format!("{}: this format is read-only", archive.display()))
        }
        _ => require(dir, PackerCaps::MODIFY),
    }
}

/// Plans putting an edited copy back in the place of the original.
pub fn plan_put_back(
    change: &copies::Change,
    settings: &FileOperations,
) -> Result<Planned, String> {
    let (Some(folder), Some(name)) = (change.path.parent(), change.path.file_name()) else {
        return Err(tr("Nothing selected").into());
    };
    let mut settings = settings.clone();
    settings.file_exists = dc_core::options::FileExists::Overwrite;
    // A server's file keeps its own; the copy's are only this user's.
    if !matches!(change.dir, Location::Archive { .. }) {
        settings.copy_attributes = false;
        settings.copy_ownership = false;
        settings.copy_xattrs = false;
    }
    let from = Location::Local(folder.to_owned());
    let planned = plan_transfer(
        Transfer::Copy,
        &from,
        &[name.to_owned()],
        &Target::As(change.dir.clone(), change.name.clone()),
        &settings,
    )?;
    Ok(Planned {
        operation: Box::new(PutBack {
            operation: planned.operation,
            change: change.clone(),
        }),
        ..planned
    })
}

struct PutBack {
    operation: Box<dyn Operation>,
    change: copies::Change,
}

impl Operation for PutBack {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        let done = self.operation.run(ctx)?;
        if done.complete {
            copies::put_back(&self.change);
        }
        Ok(done)
    }
}

struct ViaTemp {
    from: Location,
    names: Vec<OsString>,
    target: Target,
    settings: FileOperations,
}

impl Operation for ViaTemp {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        let temp = dc_vfs_archive::transfer::temp_dir().map_err(|source| OpError::Io {
            path: std::env::temp_dir(),
            source,
        })?;
        let quiet = ctx.set_quiet(true);
        let here = Location::Local(temp.path().to_owned());
        let into = Target::Into(here.clone());
        let mut step = |from: &Location, names: &[OsString], target: &Target| {
            if let Location::Git { version, path } = from {
                let control = ctx.control().clone();
                let stopped = || control.is_cancelled();
                return match git_tree::copy_out(version, path, names, temp.path(), &stopped) {
                    Ok(()) => Ok(OpOutcome { complete: true }),
                    Err(_) if stopped() => Err(OpError::Aborted),
                    Err(source) => Err(OpError::Io {
                        path: from.to_string().into(),
                        source,
                    }),
                };
            }
            plan_transfer(Transfer::Copy, from, names, target, &self.settings)
                .map_err(OpError::Invalid)?
                .operation
                .run(ctx)
        };
        let first = step(&self.from, &self.names, &into)?;
        // Flat view names are paths; they land side by side.
        let names: Vec<OsString> = self
            .names
            .iter()
            .filter_map(|n| Path::new(n).file_name().map(OsStr::to_owned))
            .filter(|n| std::fs::symlink_metadata(temp.path().join(n)).is_ok())
            .collect();
        if names.is_empty() {
            return Ok(first);
        }
        let second = step(&here, &names, &self.target)?;
        ctx.set_quiet(quiet);
        if first.complete && second.complete {
            for name in &self.names {
                let from = self.from.child(name).to_string();
                let to = match &self.target {
                    Target::Into(dir) => dir.child(Path::new(name).file_name().unwrap_or(name)),
                    Target::As(dir, name) => dir.child(name),
                };
                let copy = dc_core::journal::Action::Copy;
                ctx.done(copy, Path::new(&from), Some(Path::new(&to.to_string())));
            }
        }
        Ok(OpOutcome {
            complete: first.complete && second.complete,
        })
    }
}

/// The archive name Alt+F5 proposes, without directory (upstream
/// `fpackdlg.pas:130`): one entry gives its name without the extension,
/// several give the directory's name (`archive` at the root); `ext` is the
/// format's extension without the dot.
pub fn archive_name(dir: &Path, names: &[OsString], ext: &str) -> String {
    let stem = match names {
        [one] => Path::new(one)
            .file_stem()
            .unwrap_or(one)
            .to_string_lossy()
            .into_owned(),
        _ => dir.file_name().map_or_else(
            || "archive".to_owned(),
            |n| n.to_string_lossy().into_owned(),
        ),
    };
    format!("{stem}.{ext}")
}

/// The extension of `archive`'s format as typed (`tar.gz`, `zip`), to
/// propose it again next time (upstream `gLastUsedPacker`).
pub fn archive_ext(archive: &Path) -> Option<String> {
    let name = archive.file_name()?.to_str()?;
    if !is_archive(OsStr::new(name)) {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    ["tar.gz", "tar.bz2", "tar.xz", "tar.zst"]
        .into_iter()
        .find(|ext| lower.ends_with(&format!(".{ext}")))
        .map(str::to_owned)
        .or_else(|| Some(Path::new(name).extension()?.to_str()?.to_owned()))
}

/// `name` without its archive suffix (`x.tar.gz` → `x`), for "unpack each
/// archive to a separate subfolder". Upstream strips only the last
/// extension (`x.tar`).
pub fn without_archive_ext(name: &OsStr) -> OsString {
    if let Some(ext) = archive_ext(Path::new(name))
        && let Some(stem) = name
            .to_str()
            .and_then(|n| n.get(..n.len() - ext.len() - 1))
            .filter(|stem| !stem.is_empty())
    {
        return stem.into();
    }
    Path::new(name).file_stem().unwrap_or(name).to_owned()
}

/// Plans Alt+F5 (upstream `cm_PackFiles`): `names` of local directory
/// `dir` into `archive`, created if missing; its format comes from the
/// name. `move_` deletes what went in ("Move to archive",
/// `PK_PACK_MOVE_FILES`).
pub fn plan_pack(
    dir: &Path,
    names: &[OsString],
    archive: &Path,
    move_: bool,
    settings: &FileOperations,
) -> Result<Planned, String> {
    plan_pack_with(dir, names, archive, move_, false, settings)
}

/// [`plan_pack`], encrypting what is packed when `encrypt` (the pack
/// dialog's "Encrypt"; the password is asked when it runs).
pub fn plan_pack_with(
    dir: &Path,
    names: &[OsString],
    archive: &Path,
    move_: bool,
    encrypt: bool,
    settings: &FileOperations,
) -> Result<Planned, String> {
    if names.is_empty() {
        return Err(tr("Nothing selected").into());
    }
    if copies::origin(archive).is_some() {
        return Err(nested(&archive.display().to_string()));
    }
    let file_name = archive.file_name().unwrap_or_default();
    if !can_create(file_name) {
        return Err(if is_archive(file_name) {
            format!("{}: this format is read-only", archive.display())
        } else {
            format!(
                "{}: unknown archive type (zip, tar, tar.gz, tar.bz2, tar.xz, tar.zst, \
                 or that of a plugin)",
                archive.display()
            )
        });
    }
    if encrypt && let Some(reason) = archives::cannot_encrypt(file_name) {
        return Err(reason);
    }
    let sources: Vec<PathBuf> = names.iter().map(|n| dir.join(n)).collect();
    let options = PackOptions {
        file_exists: settings.file_exists,
        rename: None,
    };
    let verb = if move_ { "Move" } else { "Pack" };
    let name = format!("{verb} {} to {}", items(names.len()), archive.display());
    let operation = pack(
        archive.to_owned(),
        String::new(),
        sources,
        options,
        move_,
        encrypt,
    );
    Ok(Planned { name, operation })
}

/// Plans Alt+F9 (upstream `cm_ExtractFiles` on local files): everything in
/// each archive `names` of `dir` into `dest`, or into a subfolder named
/// after the archive when `separate`. One operation per archive.
pub fn plan_extract_archives(
    dir: &Path,
    names: &[OsString],
    dest: &Path,
    separate: bool,
    settings: &FileOperations,
) -> Vec<Planned> {
    let options = ExtractOptions {
        file_exists: settings.file_exists,
        duplicate_rename: settings.duplicate_rename,
        rename: None,
    };
    names
        .iter()
        .map(|name| {
            let archive = dir.join(name);
            let dest = if separate {
                dest.join(without_archive_ext(name))
            } else {
                dest.to_owned()
            };
            Planned {
                name: trf!("Extract {} to {}", name.to_string_lossy(), dest.display()),
                operation: Box::new(Extract {
                    archive,
                    base: String::new(),
                    items: Vec::new(),
                    dest,
                    options: options.clone(),
                }),
            }
        })
        .collect()
}

/// Plans `cm_Wipe` of `names` in local `dir` (upstream
/// `TFileSystemWipeOperation`): read-only and hidden items are confirmed
/// as for a delete.
pub fn plan_wipe(dir: &Path, names: &[OsString], settings: &FileOperations) -> Planned {
    let confirm_read_only_hidden =
        settings.confirmations.delete_read_only || settings.confirmations.delete_hidden_system;
    Planned {
        name: trf!("Wipe {}", items(names.len())),
        operation: Box::new(DeleteOperation::new(
            names.iter().map(|n| dir.join(n)).collect(),
            DeleteOptions {
                confirm_read_only_hidden,
                skip_errors: settings.skip_errors,
                wipe_passes: settings.wipe_passes.max(1),
                process_comments: settings.process_comments,
            },
        )),
    }
}

/// Plans deleting `names` in `dir`; `trash` sends local files to the trash.
pub fn plan_delete(
    dir: &Location,
    names: &[OsString],
    trash: bool,
    settings: &FileOperations,
) -> Result<Planned, String> {
    if names.is_empty() {
        return Err(tr("Nothing selected").into());
    }
    let confirm_read_only_hidden =
        settings.confirmations.delete_read_only || settings.confirmations.delete_hidden_system;
    match dir {
        Location::Git { .. } => Err(read_only(dir)),
        Location::Plugin { name, path } => Ok(Planned {
            name: trf!("Delete {} from {dir}", items(names.len()), dir),
            operation: Box::new(WfxDeleteOperation::new(
                crate::file_systems::session(name)?,
                path,
                names.to_vec(),
            )),
        }),
        Location::Remote { server, path } => Ok(Planned {
            name: trf!("Delete {} from {server}", items(names.len()), server),
            operation: Box::new(DeleteRemoteOperation::new(
                Network::global().clone(),
                server.clone(),
                path.clone(),
                names.to_vec(),
            )),
        }),
        Location::Local(dir) => {
            let paths: Vec<PathBuf> = names.iter().map(|n| dir.join(n)).collect();
            if trash {
                Ok(Planned {
                    name: trf!("Move {} to the trash", items(names.len())),
                    operation: Box::new(TrashOperation::new(
                        paths,
                        TrashOptions {
                            confirm_read_only_hidden,
                            delete_directly: None,
                            process_comments: settings.process_comments,
                        },
                    )),
                })
            } else {
                Ok(Planned {
                    name: trf!("Delete {}", items(names.len())),
                    operation: Box::new(DeleteOperation::new(
                        paths,
                        DeleteOptions {
                            confirm_read_only_hidden,
                            skip_errors: settings.skip_errors,
                            process_comments: settings.process_comments,
                            ..DeleteOptions::default()
                        },
                    )),
                })
            }
        }
        Location::Archive { archive, inner } => {
            require(dir, PackerCaps::DELETE)?;
            let paths: Vec<String> = names.iter().map(|n| inner_path(&inner.join(n))).collect();
            let archive = archive.clone();
            Ok(Planned {
                name: trf!("Delete {} from {}", items(names.len()), archive.display()),
                operation: Box::new(WithAccess::new(
                    archive,
                    move |access: ArchiveAccess| -> Box<dyn Operation> {
                        Box::new(DeleteInArchiveOperation::with_backend(
                            access.archive,
                            access.writer,
                            paths,
                        ))
                    },
                )),
            })
        }
    }
}

/// Plans creating directory `name` (may contain `/`, or be absolute) in
/// `dir`. Returns the first new path component, for the cursor.
pub fn plan_mkdir(dir: &Location, name: &str) -> Result<(Planned, OsString), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(tr("No name given").into());
    }
    if dir.git().is_some() {
        return Err(read_only(dir));
    }
    if dir.is_remote() {
        let path = dir.source_path();
        let new = crate::location::normalize(&path.join(name));
        let first = new
            .strip_prefix(path)
            .ok()
            .and_then(|rel| rel.components().next())
            .map(|c| c.as_os_str().to_owned())
            .unwrap_or_default();
        return Ok((
            Planned {
                name: trf!("Create directory {name}", name),
                operation: match dir {
                    Location::Remote { server, .. } => Box::new(MakeRemoteDirOperation::new(
                        Network::global().clone(),
                        server.clone(),
                        &new,
                    )),
                    _ => Box::new(WfxMakeDirOperation::new(
                        crate::file_systems::session(dir.plugin().unwrap_or_default())?,
                        &new,
                    )),
                },
            },
            first,
        ));
    }
    let dir = match dir {
        Location::Archive { archive, inner } => {
            require(dir, PackerCaps::MODIFY)?;
            let path = crate::location::normalize(&inner.join(name));
            // Absolute names start at the root of the archive.
            let (dest, rel) = match path.strip_prefix(inner) {
                Ok(rel) => (inner_path(inner), rel.to_owned()),
                Err(_) => (
                    String::new(),
                    path.strip_prefix("/").unwrap_or(&path).into(),
                ),
            };
            let first = match rel.components().next() {
                Some(_) if dest != inner_path(inner) => OsString::new(),
                Some(first) => first.as_os_str().to_owned(),
                None => return Err(tr("No name given").into()),
            };
            let archive = archive.clone();
            return Ok((
                Planned {
                    name: trf!("Create directory {name}", name),
                    operation: Box::new(WithAccess::new(
                        archive,
                        move |to: ArchiveAccess| -> Box<dyn Operation> {
                            Box::new(MakeArchiveDirOperation::new(to, &dest, rel))
                        },
                    )),
                },
                first,
            ));
        }
        Location::Local(dir) => dir,
        // Handled above.
        _ => return Err(tr("No name given").into()),
    };
    let path = crate::location::normalize(&dir.join(name));
    let first = path
        .strip_prefix(dir)
        .ok()
        .and_then(|rel| rel.components().next())
        .map(|c| c.as_os_str().to_owned())
        .unwrap_or_default();
    Ok((
        Planned {
            name: trf!("Create directory {}", path.display()),
            operation: Box::new(CreateDirectoryOperation::new(path)),
        },
        first,
    ))
}

/// Splits what the user typed in the copy dialog into a directory to look
/// up and, for a single item, a new name: `dir/` and existing directories
/// are targets as they are; otherwise the last component is the new name.
pub fn split_target(text: &str) -> (String, Option<OsString>) {
    let text = text.trim();
    if text.ends_with('/') || text.is_empty() {
        return (text.to_owned(), None);
    }
    let path = Path::new(text);
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => {
            let parent = parent.to_string_lossy().into_owned();
            (
                if parent.is_empty() {
                    ".".to_owned()
                } else {
                    parent
                },
                Some(name.to_owned()),
            )
        }
        _ => (text.to_owned(), None),
    }
}

/// An archive operation for which what reads and writes the archive is found
/// on the worker thread (it reads the archive's header, which must not happen
/// on the UI thread).
struct WithAccess<F> {
    archive: PathBuf,
    build: Option<F>,
    /// The writer encrypts what it packs.
    encrypt: bool,
}

impl<F> WithAccess<F> {
    fn new(archive: PathBuf, build: F) -> Self {
        Self {
            archive,
            build: Some(build),
            encrypt: false,
        }
    }
}

impl<F: FnOnce(ArchiveAccess) -> Box<dyn Operation> + Send> Operation for WithAccess<F> {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        let access = if self.encrypt {
            archives::access_encrypting(&self.archive, ctx.control())?
        } else {
            archives::access(&self.archive)?
        };
        let build = self
            .build
            .take()
            .ok_or_else(|| OpError::Invalid("operation ran twice".into()))?;
        build(access).run(ctx)
    }
}

#[cfg(test)]
mod tests {
    use dc_core::{Control, OpContext, ask::ChannelAsker};

    use super::*;

    fn run(planned: Planned) -> Result<OpOutcome, OpError> {
        let (asker, _questions) = ChannelAsker::new();
        let mut operation = planned.operation;
        let mut ctx = OpContext::new(Control::new(), Box::new(asker), None);
        operation.run(&mut ctx)
    }

    fn os(names: &[&str]) -> Vec<OsString> {
        names.iter().map(OsString::from).collect()
    }

    #[test]
    fn archive_names_follow_upstream() {
        let dir = Path::new("/home/me/photos");
        assert_eq!(archive_name(dir, &os(&["trip.jpg"]), "zip"), "trip.zip");
        assert_eq!(archive_name(dir, &os(&["album"]), "tar.gz"), "album.tar.gz");
        assert_eq!(archive_name(dir, &os(&["a", "b"]), "zip"), "photos.zip");
        assert_eq!(
            archive_name(Path::new("/"), &os(&["a", "b"]), "7z"),
            "archive.7z"
        );
    }

    #[test]
    fn archive_extensions_and_stems() {
        assert_eq!(
            archive_ext(Path::new("/x/a.TAR.GZ")).as_deref(),
            Some("tar.gz")
        );
        assert_eq!(archive_ext(Path::new("a.zip")).as_deref(), Some("zip"));
        assert_eq!(archive_ext(Path::new("a.tgz")).as_deref(), Some("tgz"));
        assert_eq!(archive_ext(Path::new("a.txt")), None);
        assert_eq!(without_archive_ext(OsStr::new("x.tar.gz")), "x");
        assert_eq!(without_archive_ext(OsStr::new("x.y.zip")), "x.y");
        assert_eq!(without_archive_ext(OsStr::new("noext")), "noext");
        assert_eq!(without_archive_ext(OsStr::new(".tar.gz")), ".tar");
    }

    #[test]
    fn pack_then_extract_into_separate_folders() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.txt"), "aaa").unwrap();
        std::fs::write(root.join("b.txt"), "bb").unwrap();
        let settings = FileOperations::default();
        for archive in ["one.zip", "two.tar.gz"] {
            let planned = plan_pack(
                root,
                &os(&["src", "b.txt"]),
                &root.join(archive),
                false,
                &settings,
            )
            .unwrap();
            run(planned).unwrap();
        }
        let out = root.join("out");
        std::fs::create_dir(&out).unwrap();
        for planned in
            plan_extract_archives(root, &os(&["one.zip", "two.tar.gz"]), &out, true, &settings)
        {
            run(planned).unwrap();
        }
        for sub in ["one", "two"] {
            assert_eq!(
                std::fs::read_to_string(out.join(sub).join("src/a.txt")).unwrap(),
                "aaa"
            );
            assert_eq!(
                std::fs::read_to_string(out.join(sub).join("b.txt")).unwrap(),
                "bb"
            );
        }
    }

    #[test]
    fn pack_refuses_unknown_and_read_only_formats() {
        let settings = FileOperations::default();
        let dir = Path::new("/tmp");
        assert!(plan_pack(dir, &os(&["a"]), Path::new("/tmp/x.rar"), false, &settings).is_err());
        assert!(plan_pack(dir, &os(&["a"]), Path::new("/tmp/x.7z"), false, &settings).is_err());
        assert!(plan_pack(dir, &[], Path::new("/tmp/x.zip"), false, &settings).is_err());
    }

    fn settings() -> FileOperations {
        FileOperations::default()
    }

    #[test]
    fn local_copy_and_rename() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("f.txt"), b"x").unwrap();

        let planned = plan_transfer(
            Transfer::Copy,
            &Location::Local(a.clone()),
            &["f.txt".into()],
            &Target::Into(Location::Local(b.clone())),
            &settings(),
        )
        .unwrap();
        assert!(planned.name.starts_with("Copy 1 item to"));
        run(planned).unwrap();
        assert!(b.join("f.txt").exists());

        let planned = plan_transfer(
            Transfer::Move,
            &Location::Local(a.clone()),
            &["f.txt".into()],
            &Target::As(Location::Local(a.clone()), "g.txt".into()),
            &settings(),
        )
        .unwrap();
        run(planned).unwrap();
        assert!(a.join("g.txt").exists() && !a.join("f.txt").exists());
    }

    #[test]
    fn pack_then_extract_and_delete_inside_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("sub/in.txt"), b"inside").unwrap();
        std::fs::write(src.join("top.txt"), b"top").unwrap();
        let archive = dir.path().join("new.zip");

        let into_archive = Location::archive_root(archive.clone());
        run(plan_transfer(
            Transfer::Copy,
            &Location::Local(src.clone()),
            &["sub".into(), "top.txt".into()],
            &Target::Into(into_archive.clone()),
            &settings(),
        )
        .unwrap())
        .unwrap();
        assert!(archive.exists());

        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        run(plan_transfer(
            Transfer::Copy,
            &into_archive.child(OsStr::new("sub")),
            &["in.txt".into()],
            &Target::Into(Location::Local(out.clone())),
            &settings(),
        )
        .unwrap())
        .unwrap();
        assert_eq!(std::fs::read(out.join("in.txt")).unwrap(), b"inside");

        run(plan_delete(&into_archive, &["top.txt".into()], false, &settings()).unwrap()).unwrap();
        let index = dc_vfs_archive::ArchiveFileSource::open(&archive)
            .unwrap()
            .index()
            .unwrap();
        assert!(index.get("top.txt").is_none());
        assert!(index.get("sub/in.txt").is_some());
    }

    #[test]
    fn moves_through_archives_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("sub/in.txt"), b"inside").unwrap();
        let local = Location::Local(src.clone());
        let zip = Location::archive_root(dir.path().join("a.zip"));
        let tar = Location::archive_root(dir.path().join("b.tar.xz"));
        let step = |from: &Location, to: &Location| {
            let outcome = run(plan_transfer(
                Transfer::Move,
                from,
                &["sub".into()],
                &Target::Into(to.clone()),
                &settings(),
            )
            .unwrap())
            .unwrap();
            assert!(outcome.complete);
        };
        step(&local, &zip);
        assert!(!src.join("sub").exists());
        step(&zip, &tar);
        step(&tar, &local);
        assert_eq!(std::fs::read(src.join("sub/in.txt")).unwrap(), b"inside");
        for archive in [&zip, &tar] {
            let Location::Archive { archive, .. } = archive else {
                unreachable!()
            };
            let index = dc_vfs_archive::ArchiveFileSource::open(archive)
                .unwrap()
                .index()
                .unwrap();
            assert!(index.get("sub").is_none() && index.get("sub/in.txt").is_none());
        }
    }

    #[test]
    fn folders_and_new_names_in_archives() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.txt"), b"a").unwrap();
        let local = Location::Local(src.clone());
        let archive = dir.path().join("a.zip");
        let root = Location::archive_root(archive.clone());
        let as_ = |transfer, from: &Location, name: &str, to: &Location, new: &str| {
            let target = Target::As(to.clone(), new.into());
            let planned = plan_transfer(transfer, from, &[name.into()], &target, &settings());
            assert!(run(planned.unwrap()).unwrap().complete);
        };
        as_(Transfer::Move, &local, "a.txt", &root, "b.txt");
        let (planned, first) = plan_mkdir(&root, "x/y").unwrap();
        assert_eq!(first, "x");
        run(planned).unwrap();
        let inside = root.child("x".as_ref());
        let (planned, first) = plan_mkdir(&inside, "/top").unwrap();
        assert_eq!(first, "");
        run(planned).unwrap();
        assert!(plan_mkdir(&inside, ".").is_err());
        // Shift+F6, then out of a flat view.
        as_(Transfer::Move, &root, "b.txt", &root, "c.txt");
        as_(Transfer::Move, &root, "c.txt", &inside, "d.txt");
        as_(Transfer::Copy, &root, "x/d.txt", &local, "e.txt");
        assert_eq!(std::fs::read(src.join("e.txt")).unwrap(), b"a");
        let source = dc_vfs_archive::ArchiveFileSource::open(&archive).unwrap();
        let index = source.index().unwrap();
        let mut paths: Vec<&str> = index.items().iter().map(|i| i.path.as_str()).collect();
        paths.sort();
        assert_eq!(paths, ["top", "x", "x/d.txt", "x/y"]);
    }

    #[test]
    fn unsupported_pairs_are_refused() {
        let archive = Location::archive_root("/x.zip".into());
        let in_a = Location::Archive {
            archive: "/x.zip".into(),
            inner: "/a/b".into(),
        };
        let local = Location::Local("/tmp".into());
        let names = ["a".into()];
        for transfer in [Transfer::Copy, Transfer::Move] {
            for (from, to) in [
                (&archive, &local),
                (&local, &archive),
                (&archive, &Location::archive_root("/y.zip".into())),
            ] {
                assert!(
                    plan_transfer(
                        transfer,
                        from,
                        &names,
                        &Target::Into(to.clone()),
                        &settings()
                    )
                    .is_ok()
                );
            }
            // Within one archive: not onto itself, not into itself.
            for to in [&archive, &in_a] {
                assert!(
                    plan_transfer(
                        transfer,
                        &archive,
                        &names,
                        &Target::Into(to.clone()),
                        &settings()
                    )
                    .is_err()
                );
            }
        }
        assert!(
            plan_transfer(
                Transfer::Copy,
                &local,
                &[],
                &Target::Into(local.clone()),
                &settings()
            )
            .is_err()
        );
        let two = ["a".into(), "b".into()];
        assert!(
            plan_transfer(
                Transfer::Copy,
                &local,
                &two,
                &Target::As(local.clone(), "c".into()),
                &settings()
            )
            .is_err()
        );
    }

    #[test]
    fn mkdir_returns_the_first_new_component() {
        let dir = tempfile::tempdir().unwrap();
        let (planned, first) =
            plan_mkdir(&Location::Local(dir.path().to_owned()), "x/y/z").unwrap();
        assert_eq!(first, "x");
        run(planned).unwrap();
        assert!(dir.path().join("x/y/z").is_dir());
        assert!(plan_mkdir(&Location::Local(dir.path().to_owned()), "  ").is_err());
    }

    #[test]
    fn delete_directly() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("d/e")).unwrap();
        run(plan_delete(
            &Location::Local(dir.path().to_owned()),
            &["d".into()],
            false,
            &settings(),
        )
        .unwrap())
        .unwrap();
        assert!(!dir.path().join("d").exists());
    }

    #[test]
    fn target_text() {
        assert_eq!(split_target("/tmp/dir/"), ("/tmp/dir/".to_owned(), None));
        assert_eq!(
            split_target("/tmp/new.txt"),
            ("/tmp".to_owned(), Some("new.txt".into()))
        );
        assert_eq!(
            split_target("new.txt"),
            (".".to_owned(), Some("new.txt".into()))
        );
    }
}
