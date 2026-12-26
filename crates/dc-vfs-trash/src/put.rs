// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Moving files to the trash (`TFileSystemDeleteOperation` with `Recycle`,
//! `doublecmd/src/filesources/filesystem/ufilesystemdeleteoperation.pas`).

use dc_core::journal::Action;
use std::{fs, io, path::Path, path::PathBuf};

use dc_core::{
    ask::{Choice, Question},
    operation::{OpContext, OpError, OpOutcome, Operation, Progress},
};
use dc_vfs_local::{DeleteOperation, DeleteOptions, is_read_only_or_hidden, stat_entry};

/// Puts one path in the trash.
pub trait Trasher: Send {
    /// Moves `path` (file or whole directory) to the trash.
    fn trash(&self, path: &Path) -> Result<(), String>;
}

/// The system trash, through the `trash` crate.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemTrash;

impl Trasher for SystemTrash {
    fn trash(&self, path: &Path) -> Result<(), String> {
        // Explorer deletes there at once; here the user is asked first.
        #[cfg(windows)]
        if dc_vfs_local::is_network(path) {
            return Err("network drives have no Recycle Bin".into());
        }
        trash::delete(path).map_err(|err| crate::message(&err))
    }
}

/// Options of [`TrashOperation`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrashOptions {
    /// Ask before trashing read-only or hidden items (upstream
    /// `focDeleteReadOnly`, `focDeleteHiddenSystem`; default on).
    pub confirm_read_only_hidden: bool,
    /// When the trash refuses an item: `None` asks, `Some(true)` deletes it
    /// directly, `Some(false)` skips it (upstream `FDeleteDirectly`).
    pub delete_directly: Option<bool>,
    /// Remove the comments of trashed items from `descript.ion`
    /// (`gProcessComments`).
    pub process_comments: bool,
}

impl Default for TrashOptions {
    fn default() -> Self {
        Self {
            confirm_read_only_hidden: true,
            delete_directly: None,
            process_comments: false,
        }
    }
}

/// Moves files and directories to the trash. Only the given paths are
/// trashed, each as a whole, as upstream; their contents are not visited
/// unless an item has to be deleted directly.
pub struct TrashOperation {
    paths: Vec<PathBuf>,
    options: TrashOptions,
    trasher: Box<dyn Trasher>,
}

impl TrashOperation {
    /// Trashes `paths` (absolute) in the system trash.
    pub fn new(paths: Vec<PathBuf>, options: TrashOptions) -> Self {
        Self::with_trasher(paths, options, Box::new(SystemTrash))
    }

    /// Trashes `paths` with another trash (tests, sandboxed builds).
    pub fn with_trasher(
        paths: Vec<PathBuf>,
        options: TrashOptions,
        trasher: Box<dyn Trasher>,
    ) -> Self {
        Self {
            paths,
            options,
            trasher,
        }
    }
}

impl Operation for TrashOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        let mut progress = Progress {
            total_files: self.paths.len() as u64,
            ..Progress::default()
        };
        let mut confirm = (!self.options.confirm_read_only_hidden).then_some(true);
        let mut comments = self
            .options
            .process_comments
            .then(dc_vfs_local::descript::Comments::new);
        let result: Result<bool, OpError> = (|| {
            let mut complete = true;
            for path in self.paths.clone() {
                ctx.check()?;
                progress.current_from = path.clone();
                ctx.progress(&progress);
                let done = self.trash_one(ctx, &path, &mut confirm)?;
                complete &= done;
                if done
                    && fs::symlink_metadata(&path).is_err()
                    && let Some(comments) = &mut comments
                {
                    let is_descript = path
                        .file_name()
                        .is_some_and(|n| n == dc_vfs_local::descript::DESCRIPT_ION);
                    match path.parent() {
                        Some(dir) if is_descript => comments.forget(dir),
                        _ => comments.remove(&path),
                    }
                }
                progress.done_files += 1;
                ctx.progress(&progress);
            }
            Ok(complete)
        })();
        if let Some(comments) = comments {
            comments.save();
        }
        let complete = result?;
        ctx.progress_now(&progress);
        Ok(OpOutcome { complete })
    }
}

impl TrashOperation {
    /// `ProcessFile` with `FRecycle`: confirm, trash, and on failure offer to
    /// delete directly.
    fn trash_one(
        &mut self,
        ctx: &mut OpContext,
        path: &Path,
        confirm: &mut Option<bool>,
    ) -> Result<bool, OpError> {
        let entry = match stat_entry(path) {
            Ok(entry) => entry,
            // Already gone: nothing to do.
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(source) => {
                return Err(OpError::Io {
                    path: path.to_owned(),
                    source,
                });
            }
        };
        if is_read_only_or_hidden(&entry) {
            let go = match *confirm {
                Some(all) => all,
                None => {
                    let answer = ctx.ask(Question::delete_read_only_or_hidden(path.to_owned()));
                    ctx.check()?;
                    match answer.choice {
                        Choice::Yes => true,
                        Choice::All => {
                            *confirm = Some(true);
                            true
                        }
                        Choice::Skip => false,
                        Choice::SkipAll => {
                            *confirm = Some(false);
                            false
                        }
                        _ => return Err(OpError::Aborted),
                    }
                }
            };
            if !go {
                return Ok(false);
            }
        }
        let message = match self.trasher.trash(path) {
            Ok(()) => {
                ctx.done(Action::Trash, path, None);
                return Ok(true);
            }
            // Some trashes report an error after all; what counts is that
            // the item is gone (`not mbFileSystemEntryExists`).
            Err(_) if path.symlink_metadata().is_err() => {
                ctx.done(Action::Trash, path, None);
                return Ok(true);
            }
            Err(message) => message,
        };
        tracing::debug!(path = %path.display(), "trash: {message}");
        ctx.failed("trash", path, &message);
        let directly = match self.options.delete_directly {
            Some(directly) => directly,
            None => {
                let answer = ctx.ask(Question::trash_failed(path.to_owned(), message));
                ctx.check()?;
                match answer.choice {
                    Choice::Yes => true,
                    Choice::All => {
                        self.options.delete_directly = Some(true);
                        true
                    }
                    Choice::Skip => false,
                    Choice::SkipAll => {
                        self.options.delete_directly = Some(false);
                        false
                    }
                    _ => return Err(OpError::Aborted),
                }
            }
        };
        if !directly {
            return Ok(false);
        }
        // `DeleteSubDirectory`: the item was confirmed already.
        let outcome = DeleteOperation::new(
            vec![path.to_owned()],
            DeleteOptions {
                confirm_read_only_hidden: false,
                ..DeleteOptions::default()
            },
        )
        .run(ctx)?;
        Ok(outcome.complete)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dc_core::{
        ask::{Answer, Asker, QuestionKind},
        control::Control,
    };
    use std::{
        fs,
        sync::{Arc, Mutex},
    };

    /// Moves items into a directory, or refuses paths containing "refuse".
    struct FakeTrash(PathBuf);

    impl Trasher for FakeTrash {
        fn trash(&self, path: &Path) -> Result<(), String> {
            if path.to_string_lossy().contains("refuse") {
                return Err("no trash on this file system".into());
            }
            fs::rename(path, self.0.join(path.file_name().unwrap())).map_err(|e| e.to_string())
        }
    }

    type Log = Arc<Mutex<Vec<QuestionKind>>>;

    fn asker(answers: Vec<Choice>, log: Log) -> Box<dyn Asker> {
        let answers = Mutex::new(answers.into_iter());
        Box::new(move |q: &Question| {
            log.lock().unwrap().push(q.kind.clone());
            Answer::from(answers.lock().unwrap().next().expect("unexpected question"))
        })
    }

    fn run(op: &mut TrashOperation, answers: Vec<Choice>) -> (OpOutcome, Vec<QuestionKind>) {
        let log = Log::default();
        let mut ctx = OpContext::new(Control::new(), asker(answers, log.clone()), None);
        let outcome = op.run(&mut ctx).unwrap();
        let asked = log.lock().unwrap().clone();
        (outcome, asked)
    }

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        let work = tmp.path().join("work");
        fs::create_dir(&bin).unwrap();
        fs::create_dir(&work).unwrap();
        (tmp, bin, work)
    }

    #[test]
    fn items_go_to_the_trash_whole() {
        let (_tmp, bin, work) = setup();
        fs::create_dir_all(work.join("dir/sub")).unwrap();
        fs::write(work.join("dir/sub/f"), b"x").unwrap();
        fs::write(work.join("file"), b"y").unwrap();
        let mut op = TrashOperation::with_trasher(
            vec![work.join("dir"), work.join("file"), work.join("missing")],
            TrashOptions::default(),
            Box::new(FakeTrash(bin.clone())),
        );
        let (outcome, asked) = run(&mut op, vec![]);
        assert!(outcome.complete);
        assert!(asked.is_empty());
        assert!(bin.join("dir/sub/f").exists());
        assert!(bin.join("file").exists());
        assert_eq!(fs::read_dir(&work).unwrap().count(), 0);
    }

    #[test]
    fn trashing_removes_comments_when_asked() {
        use dc_vfs_local::descript::{read_comment, write_comment};
        let (_tmp, bin, work) = setup();
        fs::write(work.join("file"), b"y").unwrap();
        fs::write(work.join("keep"), b"k").unwrap();
        write_comment(&work, "file", "gone").unwrap();
        write_comment(&work, "keep", "stays").unwrap();
        let mut op = TrashOperation::with_trasher(
            vec![work.join("file")],
            TrashOptions {
                process_comments: true,
                ..TrashOptions::default()
            },
            Box::new(FakeTrash(bin)),
        );
        assert!(run(&mut op, vec![]).0.complete);
        assert_eq!(read_comment(&work, "file").unwrap(), None);
        assert_eq!(
            read_comment(&work, "keep").unwrap().as_deref(),
            Some("stays")
        );
    }

    #[test]
    fn refused_items_can_be_deleted_directly() {
        let (_tmp, bin, work) = setup();
        fs::create_dir_all(work.join("refuse-a/sub")).unwrap();
        fs::write(work.join("refuse-a/sub/f"), b"x").unwrap();
        fs::write(work.join("refuse-b"), b"y").unwrap();
        fs::write(work.join("refuse-c"), b"z").unwrap();
        let mut op = TrashOperation::with_trasher(
            vec![
                work.join("refuse-a"),
                work.join("refuse-b"),
                work.join("refuse-c"),
            ],
            TrashOptions::default(),
            Box::new(FakeTrash(bin)),
        );
        // a: delete directly; b: skip; c: delete, and all later ones too.
        let (outcome, asked) = run(&mut op, vec![Choice::Yes, Choice::Skip, Choice::All]);
        assert!(!outcome.complete);
        assert_eq!(asked.len(), 3);
        assert!(
            matches!(&asked[0], QuestionKind::TrashFailed { message, .. } if message.contains("no trash"))
        );
        assert!(!work.join("refuse-a").exists());
        assert!(work.join("refuse-b").exists());
        assert!(!work.join("refuse-c").exists());
    }

    #[test]
    fn skip_all_refused_items_and_abort() {
        let (_tmp, bin, work) = setup();
        for name in ["refuse-1", "refuse-2", "ok"] {
            fs::write(work.join(name), b"").unwrap();
        }
        let mut op = TrashOperation::with_trasher(
            vec![
                work.join("refuse-1"),
                work.join("refuse-2"),
                work.join("ok"),
            ],
            TrashOptions::default(),
            Box::new(FakeTrash(bin.clone())),
        );
        let (outcome, asked) = run(&mut op, vec![Choice::SkipAll]);
        assert!(!outcome.complete);
        assert_eq!(asked.len(), 1);
        assert!(work.join("refuse-2").exists());
        assert!(bin.join("ok").exists());

        fs::write(work.join("refuse-3"), b"").unwrap();
        let mut op = TrashOperation::with_trasher(
            vec![work.join("refuse-3")],
            TrashOptions::default(),
            Box::new(FakeTrash(bin)),
        );
        let log = Log::default();
        let mut ctx = OpContext::new(Control::new(), asker(vec![Choice::Abort], log), None);
        assert!(matches!(op.run(&mut ctx), Err(OpError::Aborted)));
    }

    // By its name.
    #[cfg(unix)]
    #[test]
    fn hidden_items_are_confirmed_first() {
        let (_tmp, bin, work) = setup();
        fs::write(work.join(".hidden"), b"").unwrap();
        let mut op = TrashOperation::with_trasher(
            vec![work.join(".hidden")],
            TrashOptions::default(),
            Box::new(FakeTrash(bin.clone())),
        );
        let (outcome, asked) = run(&mut op, vec![Choice::Skip]);
        assert!(!outcome.complete);
        assert!(matches!(
            asked[..],
            [QuestionKind::DeleteReadOnlyOrHidden { .. }]
        ));
        assert!(work.join(".hidden").exists());
    }
}
