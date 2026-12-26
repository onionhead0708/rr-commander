// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The user's own actions by file type (ADR-000121; upstream `TExts` of
//! `doublecmd/src/uexts.pas`, kept in `extassoc.xml`).

use serde::{Deserialize, Serialize};

/// For directories.
pub const FOLDER: &str = "folder";
/// Menu entries for every file.
pub const FILE: &str = "file";
/// `open`, `view` and `edit` of what no other type has them for.
pub const DEFAULT: &str = "default";

/// A kind of files and what can be done with them (`TExtAction`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct FileType {
    /// For the user.
    pub name: String,
    /// Without the dot, or one of [`FOLDER`], [`FILE`], [`DEFAULT`].
    pub extensions: Vec<String>,
    /// In the menu's order.
    pub actions: Vec<FileAction>,
}

/// A command for a file (`TExtActionCommand`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct FileAction {
    /// `open` (Enter), `view` (F3), `edit` (F4), or the text of an entry in
    /// the right-click menu.
    pub name: String,
    /// A program, `{!VIEWER}` and the like, or a `cm_` command.
    pub command: String,
    /// With percent variables; `%p` is the file.
    pub params: String,
    /// Empty: the file's folder.
    pub start_path: String,
}

impl FileAction {
    /// Whether a key has it, so that it is no menu entry.
    pub fn is_standard(&self) -> bool {
        ["open", "view", "edit"]
            .iter()
            .any(|name| self.name.eq_ignore_ascii_case(name))
    }
}

impl FileType {
    fn has(&self, word: &str) -> bool {
        self.extensions
            .iter()
            .any(|ext| ext.eq_ignore_ascii_case(word))
    }

    /// Whether it is for this file by its extension, or for directories.
    /// `tar.gz` counts too, which upstream does not know.
    pub fn fits(&self, name: &str, is_dir: bool) -> bool {
        if is_dir {
            return self.has(FOLDER);
        }
        let name = name.to_lowercase();
        self.extensions
            .iter()
            .map(|ext| ext.to_lowercase())
            .filter(|ext| ![FOLDER, FILE, DEFAULT, ""].contains(&ext.as_str()))
            .any(|ext| {
                name.strip_suffix(&ext)
                    .and_then(|rest| rest.strip_suffix('.'))
                    .is_some_and(|stem| !stem.is_empty())
            })
    }
}

/// What `open`, `view` or `edit` does with a file (`GetExtActionCmd`).
pub fn standard_action<'a>(
    types: &'a [FileType],
    name: &str,
    is_dir: bool,
    action: &str,
) -> Option<&'a FileAction> {
    let fitting = types.iter().filter(|t| t.fits(name, is_dir));
    let default = types.iter().filter(|t| t.has(DEFAULT));
    fitting
        .chain(default)
        .flat_map(|t| &t.actions)
        .find(|a| a.name.eq_ignore_ascii_case(action))
}

/// The menu entries for a file (`GetExtActions` with all of them).
pub fn menu_actions<'a>(types: &'a [FileType], name: &str, is_dir: bool) -> Vec<&'a FileAction> {
    types
        .iter()
        .filter(|t| t.fits(name, is_dir))
        .chain(
            types
                .iter()
                .filter(|t| !is_dir && t.has(FILE) && !t.fits(name, false)),
        )
        .flat_map(|t| &t.actions)
        .filter(|a| !a.is_standard())
        .collect()
}

/// Extensions as the user types them: `*.log; .txt, md`.
pub fn parse_type_extensions(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in text.split([';', ',', '|', ' ']) {
        let word = word.trim();
        let word = word.strip_prefix('*').unwrap_or(word);
        let word = word.strip_prefix('.').unwrap_or(word).to_lowercase();
        if !word.is_empty() && !out.contains(&word) {
            out.push(word);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_type(extensions: &str, actions: &[&str]) -> FileType {
        FileType {
            name: extensions.into(),
            extensions: parse_type_extensions(extensions),
            actions: actions
                .iter()
                .map(|name| FileAction {
                    name: (*name).into(),
                    command: format!("{extensions}-{name}"),
                    ..FileAction::default()
                })
                .collect(),
        }
    }

    fn types() -> Vec<FileType> {
        vec![
            file_type("log txt", &["view", "Count lines"]),
            file_type("txt", &["Open", "view"]),
            file_type("tar.gz", &["Test"]),
            file_type("folder", &["Disk usage"]),
            file_type("file", &["Send", "open"]),
            file_type("default", &["edit", "Never shown"]),
        ]
    }

    #[test]
    fn keys_find_the_first_type_that_has_the_action() {
        let types = types();
        let command =
            |name, action| standard_action(&types, name, false, action).map(|a| a.command.as_str());
        assert_eq!(command("a.TXT", "view"), Some("log txt-view"));
        // The first type for `txt` has no `open`; the second one has.
        assert_eq!(command("a.txt", "open"), Some("txt-Open"));
        assert_eq!(command("a.txt", "edit"), Some("default-edit"));
        assert_eq!(command("noext", "edit"), Some("default-edit"));
        // `file` is for the menu only.
        assert_eq!(command("a.png", "open"), None);
        // Names, not extensions.
        assert_eq!(command("txt", "view"), None);
        assert_eq!(command(".txt", "view"), None);
        assert_eq!(command("a.file", "open"), None);
    }

    #[test]
    fn menu_has_the_others() {
        let types = types();
        let names = |name, is_dir| {
            menu_actions(&types, name, is_dir)
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(names("a.txt", false), ["Count lines", "Send"]);
        assert_eq!(names("a.tar.gz", false), ["Test", "Send"]);
        assert_eq!(names("b.gz", false), ["Send"]);
        assert_eq!(names("dir.txt", true), ["Disk usage"]);
    }

    #[test]
    fn extensions_as_typed() {
        assert_eq!(
            parse_type_extensions("*.Log; .txt,md|log  tar.gz"),
            ["log", "txt", "md", "tar.gz"]
        );
        assert!(parse_type_extensions(" ; ").is_empty());
    }
}
