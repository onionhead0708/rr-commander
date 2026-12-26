// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Passwords for archivers (upstream `ShowInputQuery` on `PasswordQuery` in
//! `doublecmd/src/filesources/multiarchive/umultiarchivecopyoutoperation.pas`
//! and the file source's remembered `Password`): who knows them, asks for
//! them and keeps the ones that worked.

use std::path::Path;

use dc_core::Control;

use super::MultiArcAddon;

/// Answers an archiver that asks for a password. Implemented by the UI.
pub trait PasswordPrompt: Send + Sync + std::fmt::Debug {
    /// The password that worked for `archive` before, for `%W`.
    fn known(&self, archive: &Path) -> Option<String> {
        let _ = archive;
        None
    }

    /// Asks the user for the password of `archive`, which `addon`'s program
    /// wants; `None` cancels. Blocks until answered; `control` is the
    /// operation's, which may be cancelled meanwhile.
    fn ask(&self, addon: &MultiArcAddon, archive: &Path, control: &Control) -> Option<String>;

    /// `password` worked for `archive`; `None`: the one known did not.
    fn remember(&self, archive: &Path, password: Option<&str>) {
        let _ = (archive, password);
    }
}
