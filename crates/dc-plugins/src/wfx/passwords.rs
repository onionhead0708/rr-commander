// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Passwords that file system plugins want kept (`tCryptProc`; upstream
//! `CryptProc`, `doublecmd/src/filesources/wfxplugin/uwfxpluginfilesource.pas`).

use dc_core::Control;
use serde::{Deserialize, Serialize};

use crate::secret::Secret;

/// Why a password could not be loaded, saved or deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PasswordError {
    /// There is none for this connection, or it can only be had by asking
    /// the user, which was not wanted.
    #[error("no password is stored")]
    NotFound,
    /// There is no place to keep passwords.
    #[error("passwords cannot be stored")]
    NotSupported,
    /// Anything else.
    #[error("the password store failed")]
    Failed,
}

/// Where the passwords of one plugin are kept, by the plugin's names for its
/// connections. Blocking; each method should end soon once `control` is
/// cancelled.
pub trait PluginPasswords: Send + Sync {
    /// The password of `connection`. Without `may_ask` the user must not be
    /// asked anything, also not to unlock the store.
    fn load(
        &self,
        connection: &str,
        may_ask: bool,
        control: &Control,
    ) -> Result<Secret, PasswordError>;

    /// Keeps `password` for `connection`, in place of an older one.
    fn save(
        &self,
        connection: &str,
        password: &Secret,
        control: &Control,
    ) -> Result<(), PasswordError>;

    /// Forgets the password of `connection`.
    fn delete(&self, connection: &str, control: &Control) -> Result<(), PasswordError>;
}

/// What a plugin wants (`FS_CRYPT_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    Save,
    Load,
    LoadNoUi,
    Copy,
    Move,
    Delete,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    pub mode: Mode,
    pub connection: String,
    /// The password to save; for a copy or move the new connection's name.
    pub password: Secret,
}

/// What came of a [`Request`].
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// With the password if one was to be loaded.
    Done(Option<Secret>),
    NotFound,
    NotSupported,
    ReadFailed,
    WriteFailed,
}

impl Outcome {
    fn of(err: PasswordError, failed: Self) -> Self {
        match err {
            PasswordError::NotFound => Self::NotFound,
            PasswordError::NotSupported => Self::NotSupported,
            PasswordError::Failed => failed,
        }
    }
}

/// Has `store` do what the plugin wants.
pub fn answer(
    store: Option<&dyn PluginPasswords>,
    request: &Request,
    control: &Control,
) -> Outcome {
    let Some(store) = store else {
        return Outcome::NotSupported;
    };
    let name = &*request.connection;
    let result = match request.mode {
        Mode::Save => store
            .save(name, &request.password, control)
            .map_err(|err| Outcome::of(err, Outcome::WriteFailed))
            .map(|()| None),
        Mode::Load | Mode::LoadNoUi => store
            .load(name, request.mode == Mode::Load, control)
            .map_err(|err| Outcome::of(err, Outcome::ReadFailed))
            .map(Some),
        Mode::Delete => store
            .delete(name, control)
            .map_err(|err| Outcome::of(err, Outcome::WriteFailed))
            .map(|()| None),
        Mode::Copy | Mode::Move => {
            let new_name = request.password.expose();
            copy(store, name, new_name, request.mode == Mode::Move, control).map(|()| None)
        }
    };
    result.map_or_else(|outcome| outcome, Outcome::Done)
}

fn copy(
    store: &dyn PluginPasswords,
    from: &str,
    to: &str,
    move_: bool,
    control: &Control,
) -> Result<(), Outcome> {
    let password = store
        .load(from, true, control)
        .map_err(|err| Outcome::of(err, Outcome::ReadFailed))?;
    // Moving it onto itself would delete it.
    if from == to {
        return Ok(());
    }
    let write_failed = |err| Outcome::of(err, Outcome::WriteFailed);
    store.save(to, &password, control).map_err(write_failed)?;
    if move_ {
        store.delete(from, control).map_err(write_failed)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, sync::Mutex};

    use super::*;

    #[derive(Default)]
    struct Store {
        passwords: Mutex<HashMap<String, String>>,
        locked: bool,
    }

    impl PluginPasswords for Store {
        fn load(&self, name: &str, may_ask: bool, _: &Control) -> Result<Secret, PasswordError> {
            if self.locked && !may_ask {
                return Err(PasswordError::NotFound);
            }
            let passwords = self.passwords.lock().unwrap();
            passwords
                .get(name)
                .map(Secret::new)
                .ok_or(PasswordError::NotFound)
        }

        fn save(&self, name: &str, password: &Secret, _: &Control) -> Result<(), PasswordError> {
            if name == "full" {
                return Err(PasswordError::Failed);
            }
            let password = password.expose().to_owned();
            self.passwords
                .lock()
                .unwrap()
                .insert(name.to_owned(), password);
            Ok(())
        }

        fn delete(&self, name: &str, _: &Control) -> Result<(), PasswordError> {
            match self.passwords.lock().unwrap().remove(name) {
                Some(_) => Ok(()),
                None => Err(PasswordError::Failed),
            }
        }
    }

    fn ask(store: &Store, mode: Mode, connection: &str, password: &str) -> Outcome {
        let request = Request {
            mode,
            connection: connection.into(),
            password: Secret::new(password),
        };
        assert!(!format!("{request:?}").contains("geheim"));
        answer(Some(store), &request, &Control::new())
    }

    #[test]
    fn copies_and_moves_are_composed() {
        let store = Store::default();
        let names = || {
            let mut names: Vec<_> = store.passwords.lock().unwrap().keys().cloned().collect();
            names.sort();
            names
        };
        assert_eq!(ask(&store, Mode::Save, "a", "geheim"), Outcome::Done(None));
        assert_eq!(ask(&store, Mode::Copy, "a", "b"), Outcome::Done(None));
        assert_eq!(ask(&store, Mode::Move, "a", "c"), Outcome::Done(None));
        assert_eq!(names(), ["b", "c"]);
        // Onto itself, to a place that does not take it, from nowhere.
        assert_eq!(ask(&store, Mode::Move, "c", "c"), Outcome::Done(None));
        assert_eq!(ask(&store, Mode::Move, "c", "full"), Outcome::WriteFailed);
        assert_eq!(ask(&store, Mode::Move, "x", "y"), Outcome::NotFound);
        assert_eq!(names(), ["b", "c"]);
        let pw = Some(Secret::new("geheim"));
        assert_eq!(ask(&store, Mode::Load, "c", ""), Outcome::Done(pw));
        assert_eq!(ask(&store, Mode::Delete, "c", ""), Outcome::Done(None));
        assert_eq!(ask(&store, Mode::Delete, "c", ""), Outcome::WriteFailed);
    }

    #[test]
    fn without_ui_nothing_is_asked() {
        let store = Store {
            locked: true,
            ..Store::default()
        };
        assert_eq!(ask(&store, Mode::LoadNoUi, "asks", ""), Outcome::NotFound);
        let request = Request {
            mode: Mode::Load,
            connection: "a".into(),
            password: Secret::default(),
        };
        assert_eq!(
            answer(None, &request, &Control::new()),
            Outcome::NotSupported
        );
    }
}
