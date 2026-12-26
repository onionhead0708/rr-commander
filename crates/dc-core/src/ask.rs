// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! "Ask the user" as a request/response message (upstream `AskQuestion`,
//! `doublecmd/src/filesources/ufilesourceoperationui.pas`).
//!
//! An operation builds a [`Question`] with the [`Choice`]s it accepts and
//! blocks in [`Asker::ask`] until the answer comes back. The UI shows it and
//! replies; the core never sees UI types.

use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
    time::SystemTime,
};

/// One button of a question (upstream `TFileSourceOperationUIResponse`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Choice {
    /// Yes (follow this symlink).
    Yes,
    /// Yes to this and all later questions of the kind.
    All,
    /// No.
    No,
    /// Stop the whole operation.
    Cancel,
    /// Stop the whole operation (after an error).
    Abort,
    /// Overwrite this target.
    Overwrite,
    /// Overwrite this and all later existing targets.
    OverwriteAll,
    /// From now on overwrite only targets older than the source.
    OverwriteOlder,
    /// From now on overwrite only targets smaller than the source.
    OverwriteSmaller,
    /// From now on overwrite only targets larger than the source.
    OverwriteLarger,
    /// From now on give the source a free "copy" name.
    AutoRenameSource,
    /// From now on rename the existing target out of the way.
    AutoRenameTarget,
    /// Add this source at the end of the target.
    Append,
    /// Add what the target lacks: it is the beginning of this source.
    Resume,
    /// Give this source a name typed by the user ([`Answer::new_name`]).
    RenameSource,
    /// Skip this item.
    Skip,
    /// Skip this and all later items of the kind.
    SkipAll,
    /// Merge into the existing directory.
    CopyInto,
    /// Merge into this and all later existing directories.
    CopyIntoAll,
    /// Try again.
    Retry,
    /// Go on as if it had worked.
    Ignore,
    /// Ignore this and all later errors of the kind.
    IgnoreAll,
}

/// What a file looks like, for the overwrite question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileFacts {
    /// Full path.
    pub path: PathBuf,
    /// Size in bytes.
    pub size: u64,
    /// Last modification time.
    pub modified: Option<SystemTime>,
}

/// What the operation wants to know.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuestionKind {
    /// The target file exists (upstream `FileExistsMessage`).
    FileExists {
        /// The file being copied.
        source: FileFacts,
        /// The existing file.
        target: FileFacts,
    },
    /// The target directory exists (`rsMsgFolderExistsRwrt`), or a
    /// non-directory is about to replace it (`rsMsgCannotOverwriteDirectory`)
    /// when neither merging nor deleting is allowed.
    DirExists {
        /// The existing directory.
        target: PathBuf,
        /// The item being copied.
        source: PathBuf,
        /// Whether merging is possible (the source is a directory).
        can_merge: bool,
    },
    /// Source and target are the same file (`rsMsgCanNotCopyMoveItSelf`).
    SameFile {
        /// The path.
        path: PathBuf,
    },
    /// Follow a symbolic link and copy what it points to (`rsMsgFollowSymlink`)?
    FollowSymlink {
        /// The link.
        link: PathBuf,
    },
    /// A FIFO, socket or device cannot be copied (`rsMsgCannotCopySpecialFile`).
    SpecialFile {
        /// The file.
        path: PathBuf,
    },
    /// The target's disk has less room than the file needs
    /// (`rsMsgNoFreeSpaceCont`): copy it all the same?
    NoFreeSpace {
        /// The file that would be made.
        path: PathBuf,
        /// Its size in bytes.
        needed: u64,
        /// The bytes that are free.
        free: u64,
    },
    /// Delete a read-only or hidden file (`rsMsgFileReadOnly`)?
    DeleteReadOnlyOrHidden {
        /// The file or directory.
        path: PathBuf,
    },
    /// Moving to the trash failed: delete directly instead
    /// (`rsMsgDelToTrashForce`)?
    TrashFailed {
        /// The file or directory.
        path: PathBuf,
        /// Why the trash refused it.
        message: String,
    },
    /// Some properties could not be set on a copied entry
    /// (`rsMsgErrSetAttribute`, `rsMsgErrSetDateTime`, …).
    SetPropertiesFailed {
        /// The target.
        path: PathBuf,
        /// Each property that failed, with the OS error message.
        failed: Vec<(crate::options::Property, String)>,
    },
    /// An operation on `path` failed.
    Error {
        /// The path.
        path: PathBuf,
        /// What was being done, e.g. "copy", "create directory".
        action: &'static str,
        /// The OS error message.
        message: String,
    },
}

/// A question with the choices the operation accepts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    /// What is asked.
    pub kind: QuestionKind,
    /// The accepted choices, in display order.
    pub choices: Vec<Choice>,
    /// The choice for Enter.
    pub default: Choice,
    /// The choice for Esc or closing the dialog.
    pub on_close: Choice,
}

/// The reply to a [`Question`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    /// The chosen button; must be one of [`Question::choices`].
    pub choice: Choice,
    /// The new name for [`Choice::RenameSource`] (a name, not a path).
    pub new_name: Option<String>,
}

impl From<Choice> for Answer {
    fn from(choice: Choice) -> Self {
        Self {
            choice,
            new_name: None,
        }
    }
}

/// Something that answers questions; blocks until it has the answer.
pub trait Asker: Send {
    /// Asks and waits. An answer outside `question.choices` is treated as
    /// `question.on_close` by the caller.
    fn ask(&mut self, question: Question) -> Answer;
}

impl<F: FnMut(&Question) -> Answer + Send> Asker for F {
    fn ask(&mut self, question: Question) -> Answer {
        self(&question)
    }
}

/// A question in flight, as the UI receives it.
#[derive(Debug)]
pub struct PendingQuestion {
    /// The question.
    pub question: Question,
    reply: Sender<Answer>,
}

impl PendingQuestion {
    /// Sends the answer back to the waiting operation.
    pub fn answer(self, answer: impl Into<Answer>) {
        // The operation may be gone (cancelled); nothing to do then.
        let _ = self.reply.send(answer.into());
    }
}

/// An [`Asker`] that hands questions to another thread through a channel.
/// If the receiving side is gone or drops the question, the answer is
/// `on_close`.
pub struct ChannelAsker {
    questions: Sender<PendingQuestion>,
}

impl ChannelAsker {
    /// The asker and the receiving end for the UI.
    pub fn new() -> (Self, Receiver<PendingQuestion>) {
        let (questions, receiver) = mpsc::channel();
        (Self { questions }, receiver)
    }

    /// An asker that sends into an existing channel.
    pub fn with_sender(questions: Sender<PendingQuestion>) -> Self {
        Self { questions }
    }
}

impl Asker for ChannelAsker {
    fn ask(&mut self, question: Question) -> Answer {
        let on_close = question.on_close;
        let (reply, answer) = mpsc::channel();
        if self
            .questions
            .send(PendingQuestion { question, reply })
            .is_err()
        {
            return on_close.into();
        }
        answer.recv().unwrap_or_else(|_| on_close.into())
    }
}

/// Upstream choice lists, so every backend asks the same questions.
impl Question {
    /// The target file exists (`TFileSystemOperationHelper.FileExists`,
    /// `ufilesystemutil.pas:1866`, the no-append list: append and resume are
    /// not offered yet).
    pub fn file_exists(source: FileFacts, target: FileFacts) -> Self {
        use Choice::*;
        Self {
            kind: QuestionKind::FileExists { source, target },
            choices: vec![
                Overwrite,
                Skip,
                RenameSource,
                OverwriteAll,
                SkipAll,
                OverwriteOlder,
                Cancel,
                OverwriteSmaller,
                OverwriteLarger,
                AutoRenameSource,
                AutoRenameTarget,
            ],
            default: Overwrite,
            on_close: Skip,
        }
    }

    /// Offers to append to the target of [`Self::file_exists`], and to
    /// `resume`.
    #[must_use]
    pub fn with_append(mut self, resume: bool) -> Self {
        let mut offer = |choice, after| {
            let at = self.choices.iter().position(|&c| c == after);
            self.choices.insert(at.map_or(0, |at| at + 1), choice);
        };
        offer(Choice::Append, Choice::Cancel);
        if resume {
            offer(Choice::Resume, Choice::SkipAll);
        }
        self
    }

    /// The target directory exists (`DirExists`, `ufilesystemutil.pas:1778`;
    /// upstream never allows deleting it during copy/move).
    pub fn dir_exists(target: PathBuf, source: PathBuf, can_merge: bool) -> Self {
        use Choice::*;
        let mut choices = Vec::new();
        if can_merge {
            choices.extend([CopyInto, CopyIntoAll]);
        }
        choices.push(Skip);
        if can_merge {
            choices.push(SkipAll);
        }
        choices.push(Cancel);
        Self {
            kind: QuestionKind::DirExists {
                target,
                source,
                can_merge,
            },
            choices,
            default: if can_merge { CopyInto } else { Skip },
            on_close: Skip,
        }
    }

    /// Source and target are the same (`ufilesystemutil.pas:1228`).
    pub fn same_file(path: PathBuf) -> Self {
        use Choice::*;
        Self {
            kind: QuestionKind::SameFile { path },
            choices: vec![Abort, Skip, SkipAll],
            default: Abort,
            on_close: Skip,
        }
    }

    /// Follow a symlink? (`TFileSourceTreeBuilder.DecideOnLink`,
    /// `ufilesourcetreebuilder.pas:239`).
    pub fn follow_symlink(link: PathBuf) -> Self {
        use Choice::*;
        Self {
            kind: QuestionKind::FollowSymlink { link },
            choices: vec![Yes, All, No, SkipAll],
            default: Yes,
            on_close: No,
        }
    }

    /// Not enough room (`TFileSystemOperationHelper.CopyFile`,
    /// `ufilesystemutil.pas:713`).
    pub fn no_free_space(path: PathBuf, needed: u64, free: u64) -> Self {
        use Choice::*;
        Self {
            kind: QuestionKind::NoFreeSpace { path, needed, free },
            choices: vec![Yes, All, Skip, SkipAll, Abort],
            // Upstream: Yes.
            default: Skip,
            on_close: Abort,
        }
    }

    /// Special file (`ufilesystemutil.pas:1544`).
    pub fn special_file(path: PathBuf) -> Self {
        use Choice::*;
        Self {
            kind: QuestionKind::SpecialFile { path },
            choices: vec![Skip, SkipAll, Abort],
            default: Skip,
            on_close: Abort,
        }
    }

    /// Confirm deleting a read-only or hidden item
    /// (`TFileSystemDeleteOperation.ProcessFile`, `ufilesystemdeleteoperation.pas`).
    pub fn delete_read_only_or_hidden(path: PathBuf) -> Self {
        use Choice::*;
        Self {
            kind: QuestionKind::DeleteReadOnlyOrHidden { path },
            choices: vec![Yes, Skip, Abort, All, SkipAll],
            default: Yes,
            on_close: Abort,
        }
    }

    /// Moving to the trash failed; `Yes` deletes directly, `All` does so for
    /// every later failure too (`TFileSystemDeleteOperation.ProcessFile`).
    pub fn trash_failed(path: PathBuf, message: String) -> Self {
        use Choice::*;
        Self {
            kind: QuestionKind::TrashFailed { path, message },
            choices: vec![Yes, All, Skip, SkipAll, Abort],
            default: Yes,
            on_close: Abort,
        }
    }

    /// A delete failed: closing the dialog aborts, as upstream.
    pub fn delete_error(path: PathBuf, error: &std::io::Error) -> Self {
        Self {
            on_close: Choice::Abort,
            ..Self::error(path, "delete", error)
        }
    }

    /// Properties failed to be set (`TFileSystemOperationHelper.CopyProperties`):
    /// `Skip` goes on, `SkipAll` stops copying the failed properties,
    /// `IgnoreAll` stops asking, `Abort` ends the operation. Closing the
    /// dialog means `IgnoreAll`, as upstream.
    pub fn set_properties_failed(
        path: PathBuf,
        failed: Vec<(crate::options::Property, String)>,
    ) -> Self {
        use Choice::*;
        Self {
            kind: QuestionKind::SetPropertiesFailed { path, failed },
            choices: vec![Skip, SkipAll, IgnoreAll, Abort],
            default: Skip,
            on_close: IgnoreAll,
        }
    }

    /// An error that can be retried or skipped (upstream read/write/rename
    /// error questions).
    pub fn error(path: PathBuf, action: &'static str, error: &std::io::Error) -> Self {
        use Choice::*;
        Self {
            kind: QuestionKind::Error {
                path,
                action,
                message: error.to_string(),
            },
            choices: vec![Retry, Skip, SkipAll, Abort],
            default: Retry,
            on_close: Skip,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn channel_asker_round_trip() {
        let (mut asker, questions) = ChannelAsker::new();
        let ui = thread::spawn(move || {
            let pending = questions.recv().unwrap();
            assert!(matches!(
                pending.question.kind,
                QuestionKind::SameFile { .. }
            ));
            pending.answer(Choice::SkipAll);
        });
        let answer = asker.ask(Question::same_file("/x".into()));
        assert_eq!(answer.choice, Choice::SkipAll);
        ui.join().unwrap();
    }

    #[test]
    fn channel_asker_without_ui_closes() {
        let (mut asker, questions) = ChannelAsker::new();
        drop(questions);
        assert_eq!(
            asker.ask(Question::same_file("/x".into())).choice,
            Choice::Skip
        );
    }

    #[test]
    fn dir_exists_without_merge_offers_only_skip_and_cancel() {
        let q = Question::dir_exists("/t".into(), "/s".into(), false);
        assert_eq!(q.choices, vec![Choice::Skip, Choice::Cancel]);
        assert_eq!(q.default, Choice::Skip);
    }
}
