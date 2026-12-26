// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The copy and move operations of file system plugins.

use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use dc_core::{
    Control,
    ask::{Choice, Question, QuestionKind},
    operation::{OpContext, OpError, OpOutcome, Operation},
    options::Symlinks,
};
use dc_vfs_local::CopyOptions;

use crate::{
    meter::op_error,
    plugin::PluginError,
    wfx::{
        abi::*,
        engine::{self, Engine},
        entry::normalize,
        session::WfxSession,
        transfer::{Direction, Item, Job, Sent},
    },
};

/// Copies or moves entries of a plugin to local files.
pub struct WfxDownloadOperation(Transfer);

/// Copies or moves local files into a plugin.
pub struct WfxUploadOperation(Transfer);

/// Copies, moves or renames entries within one plugin.
pub struct WfxCopyMoveOperation(Transfer);

struct Transfer {
    session: WfxSession,
    job: Job,
    options: CopyOptions,
}

impl WfxDownloadOperation {
    /// Copies (or, with `move_`, moves) the entries `names` of the folder
    /// `from` of the plugin into the local directory `to`. `names` may be
    /// relative paths (flat view); what they name lands directly in `to`.
    /// `new_name` renames a single one.
    ///
    /// A move deletes only files that arrived with the size they are listed
    /// with. What stays makes the outcome incomplete.
    pub fn new(
        session: WfxSession,
        from: &Path,
        names: Vec<OsString>,
        to: PathBuf,
        new_name: Option<OsString>,
        move_: bool,
        options: CopyOptions,
    ) -> Self {
        Self(Transfer {
            session,
            job: Job {
                direction: Direction::Download,
                from: normalize(from),
                names,
                to,
                new_name,
                move_,
            },
            options,
        })
    }
}

impl WfxUploadOperation {
    /// Copies (or, with `move_`, moves) the entries `names` of the local
    /// directory `from` into the folder `to` of the plugin; `names` and
    /// `new_name` as for [`WfxDownloadOperation::new`].
    ///
    /// A move deletes the local files at the end, those that did not change
    /// and that a new listing shows with the same size.
    pub fn new(
        session: WfxSession,
        from: PathBuf,
        names: Vec<OsString>,
        to: &Path,
        new_name: Option<OsString>,
        move_: bool,
        options: CopyOptions,
    ) -> Self {
        Self(Transfer {
            session,
            job: Job {
                direction: Direction::Upload,
                from,
                names,
                to: normalize(to),
                new_name,
                move_,
            },
            options,
        })
    }
}

impl WfxCopyMoveOperation {
    /// Copies (or, with `move_`, moves) the entries `names` of the folder
    /// `from` into the folder `to` of the same plugin; `names` and
    /// `new_name` as for [`WfxDownloadOperation::new`]. A rename is a move
    /// with a new name and `to` the same as `from`.
    pub fn new(
        session: WfxSession,
        from: &Path,
        names: Vec<OsString>,
        to: &Path,
        new_name: Option<OsString>,
        move_: bool,
        options: CopyOptions,
    ) -> Self {
        Self(Transfer {
            session,
            job: Job {
                direction: Direction::Within,
                from: normalize(from),
                names,
                to: normalize(to),
                new_name,
                move_,
            },
            options,
        })
    }
}

impl Operation for WfxDownloadOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        self.0.run(ctx)
    }
}

impl Operation for WfxUploadOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        self.0.run(ctx)
    }
}

impl Operation for WfxCopyMoveOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        self.0.run(ctx)
    }
}

impl Transfer {
    fn run(&self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        let job = &self.job;
        job.check()?;
        let several = job.names.len() > 1;
        let (dir, single, multi) = match job.direction {
            Direction::Download => (&job.from, FS_STATUS_OP_GET_SINGLE, FS_STATUS_OP_GET_MULTI),
            Direction::Upload => (&job.to, FS_STATUS_OP_PUT_SINGLE, FS_STATUS_OP_PUT_MULTI),
            Direction::Within => (
                &job.from,
                FS_STATUS_OP_RENMOV_SINGLE,
                FS_STATUS_OP_RENMOV_MULTI,
            ),
        };
        let operation = if several { multi } else { single };
        engine::run(&self.session, ctx, dir, operation, &self.options, |e| {
            let (offered, what) = match job.direction {
                Direction::Download => (e.info.get, "copy files out"),
                Direction::Upload => (e.info.put, "copy files in"),
                Direction::Within => (e.info.rename_move, "copy or move files"),
            };
            if !offered {
                return Err(op_error(&e.show(dir), self.session.missing(what)));
            }
            if is_whole(job, e) {
                return rename_all(e, job);
            }
            e.transfer(job)
        })
    }
}

/// Whether folders are moved with one call: to rename them, as upstream
/// (`WfxRenameFile`), or if the plugin cannot make or remove folders.
fn is_whole(job: &Job, e: &Engine) -> bool {
    let rename = job.new_name.is_some() && {
        let source = job.from.join(&job.names[0]);
        source.parent() == Some(&job.to)
    };
    job.direction == Direction::Within
        && job.move_
        && (rename || !e.info.make_dir || !e.info.remove_dir)
}

/// Moves each selected entry with one call.
fn rename_all(e: &mut Engine, job: &Job) -> Result<(), OpError> {
    for _ in &job.names {
        e.caller.meter.add(0);
    }
    for (top, name) in job.names.iter().enumerate() {
        let source = job.from.join(name);
        let show = e.show(&source);
        e.caller.meter.begin(0);
        e.caller.meter.progress.current_from = show.clone();
        e.caller.report();
        let remote = e.attempt(&show, "read", |e| {
            e.look(&source)?
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound).into())
        })?;
        if let Some(remote) = remote {
            let rel = PathBuf::from(name);
            let item = Item { rel, remote, top };
            let sent = e.copy_move(job, &item, &source, job.target(top))?;
            e.complete &= sent != Sent::Skipped;
        }
        e.caller.meter.end();
    }
    Ok(())
}

/// Copies `remote` of the plugin, a file or a folder with its contents, to
/// exactly `target`, which must not exist yet: for opening and viewing, and
/// for file promises. Links are followed. No questions of ours; the first
/// error ends it. Cancelled, it ends with an `Interrupted` error. A file is
/// there completely or not at all; of a folder a part may stay.
pub fn download_file(
    session: &WfxSession,
    remote: &Path,
    target: &Path,
    control: &Control,
) -> io::Result<()> {
    let remote = normalize(remote);
    let (Some(from), Some(name)) = (remote.parent(), remote.file_name()) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let target = std::path::absolute(target)?;
    let (Some(to), Some(new_name)) = (target.parent(), target.file_name()) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    if target.symlink_metadata().is_ok() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    // The first error ends it and is the result.
    let failure = Arc::new(Mutex::new(None));
    let asker = {
        let failure = failure.clone();
        move |question: &Question| {
            let message = match &question.kind {
                QuestionKind::Error { message, .. } => message.clone(),
                _ => "there is something with this name".to_owned(),
            };
            *failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(message);
            Choice::Abort.into()
        }
    };
    let mut ctx = OpContext::new(control.clone(), Box::new(asker), None);
    let options = CopyOptions {
        symlinks: Symlinks::Follow,
        ..CopyOptions::default()
    };
    let result = WfxDownloadOperation::new(
        session.clone(),
        from,
        vec![name.to_owned()],
        to.to_owned(),
        Some(new_name.to_owned()),
        false,
        options,
    )
    .run(&mut ctx);
    let failure = failure.lock().unwrap_or_else(|e| e.into_inner()).take();
    match (result, failure) {
        (_, Some(message)) => Err(io::Error::other(message)),
        (Ok(_), None) => Ok(()),
        (Err(OpError::Io { source, .. }), None) => Err(source),
        (Err(_), None) => Err(PluginError::Cancelled.into()),
    }
}
