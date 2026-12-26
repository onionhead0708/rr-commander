// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What was typed before, kept between runs (upstream `history.xml`,
//! `LoadHistoryConfig` / `SaveHistoryConfig` in `doublecmd/src/uglobs.pas`).

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{ConfigError, settings::Session};

/// Upstream `gMaxStringItems`: entries kept of each list.
pub const KEPT: usize = 50;

/// The lists, newest first, in a file of their own beside the settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Histories {
    /// Folders visited, in either panel (`Navigation`).
    pub folders: Vec<String>,
    /// Commands run in the command line (`CommandLine`).
    pub commands: Vec<String>,
    /// Masks files were selected by (`FileMask`).
    pub masks: Vec<String>,
    /// The fields of Find Files.
    pub search: SearchHistory,
}

/// What was typed in Find Files, newest first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct SearchHistory {
    /// Where to search (`SearchTextPath`).
    pub start: Vec<String>,
    /// File masks; upstream shares `FileMask` with the selection.
    pub masks: Vec<String>,
    /// Files left out (`SearchExcludeFiles`).
    pub exclude_files: Vec<String>,
    /// Folders left out (`SearchExcludeDirectories`).
    pub exclude_dirs: Vec<String>,
    /// Text to find (`SearchText`).
    pub text: Vec<String>,
    /// What to put in its place (`ReplaceText`).
    pub replace: Vec<String>,
}

impl Histories {
    /// Reads `path`; empty when there is no such file.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => {
                return Err(ConfigError::Io {
                    path: path.to_owned(),
                    source,
                });
            }
        };
        toml::from_str(&text).map_err(|e| ConfigError::Parse {
            path: path.to_owned(),
            message: e.to_string(),
        })
    }

    /// Writes `path`, readable by the user only: commands may hold secrets.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        crate::settings::write_private_toml(self, path)
    }

    /// Only what `session` allows to be kept, at most [`KEPT`] of each.
    pub fn kept(mut self, session: &Session) -> Self {
        if !session.history {
            self.folders.clear();
        }
        if !session.commands {
            self.commands.clear();
        }
        if !session.masks {
            self.masks.clear();
            self.search.masks.clear();
        }
        if !session.search {
            self.search = SearchHistory {
                masks: self.search.masks,
                ..SearchHistory::default()
            };
        }
        let search = &mut self.search;
        for list in [
            &mut self.folders,
            &mut self.commands,
            &mut self.masks,
            &mut search.start,
            &mut search.masks,
            &mut search.exclude_files,
            &mut search.exclude_dirs,
            &mut search.text,
            &mut search.replace,
        ] {
            list.truncate(KEPT);
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_as_the_switches_say_and_private() {
        let list = |name: &str| (0..60).map(|n| format!("{name}{n}")).collect::<Vec<_>>();
        let all = Histories {
            folders: list("/f"),
            commands: list("c"),
            masks: list("m"),
            search: SearchHistory {
                masks: list("s"),
                text: list("t"),
                ..SearchHistory::default()
            },
        };
        let kept = all.clone().kept(&Session::default());
        assert_eq!((kept.commands.len(), &*kept.commands[0]), (KEPT, "c0"));
        let some = all.kept(&Session {
            commands: false,
            search: false,
            ..Session::default()
        });
        assert!(some.commands.is_empty() && some.search.text.is_empty());
        assert!(!some.search.masks.is_empty() && !some.folders.is_empty());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.toml");
        assert_eq!(Histories::load(&path).unwrap(), Histories::default());
        some.save(&path).unwrap();
        assert_eq!(Histories::load(&path).unwrap(), some);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}
