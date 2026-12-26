// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Create a directory (upstream `TFileSystemCreateDirectoryOperation`,
//! `ufilesystemcreatedirectoryoperation.pas`): missing parents are created
//! too; an existing path is an error.
//!
//! Upstream shows its errors as an OK-only question; here they are the
//! operation's result, which the UI shows.

use dc_core::journal::Action;
use std::{fs, io, path::PathBuf};

use dc_core::operation::{OpContext, OpError, OpOutcome, Operation};

/// Creates one directory, with its missing parents.
#[derive(Clone, Debug)]
pub struct CreateDirectoryOperation {
    path: PathBuf,
}

impl CreateDirectoryOperation {
    /// Creates `path` (absolute).
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl Operation for CreateDirectoryOperation {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        ctx.check()?;
        let io_error = |source| OpError::Io {
            path: self.path.clone(),
            source,
        };
        if fs::symlink_metadata(&self.path).is_ok() {
            return Err(io_error(io::Error::from(io::ErrorKind::AlreadyExists)));
        }
        fs::create_dir_all(&self.path).map_err(io_error)?;
        ctx.done(Action::MakeDir, &self.path, None);
        Ok(OpOutcome { complete: true })
    }
}

#[cfg(test)]
mod tests {
    use dc_core::{ask::Question, control::Control};

    use super::*;

    fn run(path: PathBuf) -> Result<OpOutcome, OpError> {
        let mut ctx = OpContext::new(
            Control::new(),
            Box::new(|q: &Question| panic!("unexpected question: {q:?}")),
            None,
        );
        CreateDirectoryOperation::new(path).run(&mut ctx)
    }

    #[test]
    fn creates_parents_and_refuses_existing() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a/b/c");
        assert!(run(path.clone()).unwrap().complete);
        assert!(path.is_dir());
        match run(path) {
            Err(OpError::Io { source, .. }) => {
                assert_eq!(source.kind(), io::ErrorKind::AlreadyExists);
            }
            other => panic!("{other:?}"),
        }
    }
}
