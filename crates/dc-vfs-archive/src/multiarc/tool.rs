// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! An addon with its program found: runs its commands, and reads an
//! archive's listing into an [`Index`] (upstream `TOutputParser.Execute`,
//! `TMultiArchiveFileSource.ReadArchive` and `OnGetArchiveItem`).

use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use dc_core::{
    Control,
    entry::{EntryKind, FileEntry},
};

use super::{
    MultiArcError,
    command::{
        CommandVars, ListName, bytes_os, extract_error_level, format_command, strip_output_encoding,
    },
    ini::MultiArcAddon,
    parse::{ArchiveItem, AttrKind, OutputParser},
    password::PasswordPrompt,
    process::{self, Job, Stream},
};
use crate::index::{Index, Item, name, normalize};

/// An addon ready to run.
pub(crate) struct Tool<'a> {
    pub addon: &'a MultiArcAddon,
    program: PathBuf,
    /// For `%W`: given, known from before, or answered during a run.
    password: Mutex<Option<String>>,
    asker: Option<Asker>,
}

/// The [`Asker`] of `prompt` for `archive`, if there is a prompt.
pub(crate) fn asker(
    prompt: &Option<Arc<dyn PasswordPrompt>>,
    control: &Control,
    archive: &Path,
) -> Option<Asker> {
    Some(Asker {
        prompt: prompt.clone()?,
        control: control.clone(),
        archive: archive.to_owned(),
    })
}

/// Who answers when the program asks for a password.
pub(crate) struct Asker {
    pub prompt: Arc<dyn PasswordPrompt>,
    pub control: Control,
    /// The archive the user knows (packing works on a copy).
    pub archive: PathBuf,
}

/// What a command is run on.
#[derive(Default)]
pub(crate) struct Target<'a> {
    /// The names for `%L`.
    pub files: Option<&'a [ListName]>,
    /// `%F`.
    pub file_name: Option<&'a [u8]>,
}

/// An archive's entries, with the names the archiver gave them.
#[derive(Debug, Default)]
pub(crate) struct Listed {
    pub index: Index,
    /// The name of every entry the archiver listed (not those only implied
    /// by others), by index path.
    pub names: HashMap<String, Vec<u8>>,
}

impl Listed {
    /// The names of `paths` the archiver listed, in index order.
    pub fn list_names(&self, paths: &HashSet<String>) -> Vec<ListName> {
        self.index
            .items()
            .iter()
            .filter(|item| paths.contains(&item.path))
            .filter_map(|item| {
                self.names.get(&item.path).map(|name| ListName {
                    name: name.clone(),
                    is_dir: item.entry.kind == EntryKind::Dir,
                })
            })
            .collect()
    }
}

/// The command for the log, without the password.
fn shown(args: &[OsString], password: Option<&str>) -> Vec<String> {
    let secret = password.filter(|password| !password.is_empty());
    args.iter()
        .map(|arg| {
            let arg = arg.to_string_lossy();
            match secret {
                Some(secret) => arg.replace(secret, "***"),
                None => arg.into_owned(),
            }
        })
        .collect()
}

impl<'a> Tool<'a> {
    /// Finds the addon's program.
    pub fn new(addon: &'a MultiArcAddon, password: Option<&str>) -> Result<Self, MultiArcError> {
        Ok(Self {
            addon,
            program: addon.resolve_archiver()?,
            password: Mutex::new(password.map(str::to_owned)),
            asker: None,
        })
    }

    /// Asks `asker` when the program wants a password; without a given
    /// one, the one it knows for the archive goes into `%W`.
    pub fn with_asker(mut self, asker: Option<Asker>) -> Self {
        if let Some(asker) = &asker {
            let password = self.password.get_mut().unwrap_or_else(|e| e.into_inner());
            // A new archive must not get the password of one that had its
            // name.
            if password.is_none() && asker.archive.exists() {
                *password = asker.prompt.known(&asker.archive);
            }
        }
        self.asker = asker;
        self
    }

    fn password(&self) -> Option<String> {
        self.password
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// An error unless `template` is set.
    pub fn require(&self, template: &str, what: &str) -> Result<(), MultiArcError> {
        if template.trim().is_empty() {
            return Err(MultiArcError::NoCommand {
                addon: self.addon.name.clone(),
                what: what.into(),
            });
        }
        Ok(())
    }

    /// Runs `template` on `archive` in `cwd`, handing output lines to
    /// `on_line`. An error if the exit code is above the `%E` level.
    pub fn run(
        &self,
        template: &str,
        archive: &Path,
        cwd: &Path,
        target: Target<'_>,
        cancelled: &dyn Fn() -> bool,
        on_line: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<(), MultiArcError> {
        let (template, level) = extract_error_level(&strip_output_encoding(template));
        let lists = crate::transfer::temp_dir()?;
        let list_file = lists.path().join("list.lst");
        let archive = std::path::absolute(archive)?;
        let password = self.password();
        let vars = CommandVars {
            archiver: Some(&self.program),
            archive: Some(&archive),
            files: target.files,
            list_file: Some(&list_file),
            file_name: target.file_name,
            password: password.as_deref(),
            ..CommandVars::default()
        };
        let args = format_command(&template, &vars)?;
        let shown = shown(&args, password.as_deref());
        if self.addon.debug {
            tracing::info!(addon = self.addon.name, cwd = %cwd.display(), "command {shown:?}");
        } else {
            tracing::debug!(addon = self.addon.name, cwd = %cwd.display(), "run {shown:?}");
        }
        let job = Job {
            addon: &self.addon.name,
            args: &args,
            cwd,
            password_query: &self.addon.password_query,
            log_output: self.addon.output || self.addon.debug,
            answer: None,
        };
        let answered: Mutex<Option<String>> = Mutex::new(None);
        let answer = || {
            let asker = self.asker.as_ref()?;
            let password = asker
                .prompt
                .ask(self.addon, &asker.archive, &asker.control)?;
            *answered.lock().unwrap_or_else(|e| e.into_inner()) = Some(password.clone());
            Some(password)
        };
        let job = Job {
            answer: self
                .asker
                .as_ref()
                .map(|_| &answer as &dyn Fn() -> Option<String>),
            ..job
        };
        let result = process::run(&job, cancelled, on_line);
        let answered = answered.into_inner().unwrap_or_else(|e| e.into_inner());
        let worked = matches!(&result, Ok(f) if f.code.is_some_and(|c| c <= level && c >= 0));
        if let Some(asker) = &self.asker {
            match (&answered, worked) {
                (Some(new), true) => {
                    asker.prompt.remember(&asker.archive, Some(new));
                    *self.password.lock().unwrap_or_else(|e| e.into_inner()) = Some(new.clone());
                }
                // The password given or known did not do.
                (_, false)
                    if (password.is_some() || answered.is_some())
                        && !matches!(result, Err(MultiArcError::Cancelled)) =>
                {
                    asker.prompt.remember(&asker.archive, None);
                }
                _ => {}
            }
        }
        if self.addon.debug && list_file.exists() {
            // Upstream keeps the list files of addons with `Debug`.
            let kept = lists.keep();
            tracing::info!(addon = self.addon.name, list = %kept.display(), "list file kept");
        }
        let finished = result?;
        match finished.code {
            Some(code) if code <= level && code >= 0 => Ok(()),
            code => Err(MultiArcError::Failed {
                addon: self.addon.name.clone(),
                code,
                message: finished.errors,
            }),
        }
    }

    /// Lists `archive` (upstream `ReadArchive`).
    pub fn list(
        &self,
        archive: &Path,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Listed, MultiArcError> {
        let addon = self.addon;
        let attrs = AttrKind::of(addon);
        if addon.flags.file_name_list {
            return Ok(single_file(archive));
        }
        self.require(&addon.list, "list archives")?;
        let mut parser = OutputParser::new(addon);
        let cwd = archive_dir(archive);
        let result = self.run(
            &addon.list,
            archive,
            &cwd,
            Target::default(),
            cancelled,
            &mut |stream, line| {
                if stream == Stream::Out {
                    parser.line(line);
                }
            },
        );
        let items = parser.finish();
        match result {
            Ok(()) => {}
            // Upstream: a failure counts only if nothing was listed.
            Err(MultiArcError::Failed { .. }) if !items.is_empty() => {
                tracing::warn!(addon = addon.name, archive = %archive.display(), "listing ended with an error");
            }
            Err(err) => return Err(err),
        }
        Ok(listed(addon, attrs, items))
    }
}

/// The directory a program runs in for `archive` (upstream
/// `ExtractFileDir`).
pub(crate) fn archive_dir(archive: &Path) -> PathBuf {
    let absolute = std::path::absolute(archive).unwrap_or_else(|_| archive.to_owned());
    absolute
        .parent()
        .map(Path::to_owned)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// `mafFileNameList`: the archive's name without its extension, sized and
/// timed as the archive.
fn single_file(archive: &Path) -> Listed {
    let stem = archive.file_stem().unwrap_or_default();
    let metadata = fs::metadata(archive).ok();
    let raw = super::command::os_bytes(stem);
    let path = normalize(&stem.to_string_lossy()).unwrap_or_default();
    let mut listed = Listed::default();
    if path.is_empty() {
        return listed;
    }
    let entry = FileEntry {
        name: stem.to_owned(),
        kind: EntryKind::File,
        size: 0,
        modified: metadata.and_then(|m| m.modified().ok()),
        accessed: None,
        created: None,
        mode: None,
        uid: None,
        gid: None,
        attributes: None,
    };
    listed.names.insert(path.clone(), raw);
    listed.index = Index::from_items([Item {
        path,
        entry,
        hard_link: None,
    }]);
    listed
}

/// The index of what an archiver listed: names ending in `/` are
/// directories; with `mafFixDirAttr` an entry without attributes that
/// others are in, too. Names that climb out (`..`) are left out.
fn listed(addon: &MultiArcAddon, attrs: AttrKind, mut items: Vec<ArchiveItem>) -> Listed {
    for item in &mut items {
        if item.name.len() > 1 && item.name.last() == Some(&b'/') {
            item.name.pop();
            item.attributes |= attrs.directory();
        }
    }
    if addon.flags.fix_dir_attr {
        let mut parents: HashSet<Vec<u8>> = HashSet::new();
        for item in &items {
            let mut name = item.name.as_slice();
            while let Some(at) = name.iter().rposition(|b| *b == b'/') {
                name = &name[..at];
                if !parents.insert(name.to_vec()) {
                    break;
                }
            }
        }
        for item in &mut items {
            if item.attributes == 0 && parents.contains(&item.name) {
                item.attributes = attrs.directory();
            }
        }
    }
    let mut out = Listed::default();
    let mut index_items = Vec::with_capacity(items.len());
    for item in items {
        let text = String::from_utf8_lossy(&item.name);
        let Some(path) = normalize(&text) else {
            tracing::debug!(addon = addon.name, name = %text, "entry name not used");
            continue;
        };
        let kind = if attrs.is_dir(item.attributes) {
            EntryKind::Dir
        } else if attrs.is_link(item.attributes) {
            EntryKind::Symlink {
                target: bytes_os(item.link.clone()).into(),
                target_is_dir: None,
            }
        } else if attrs.is_special(item.attributes) {
            EntryKind::Special
        } else {
            EntryKind::File
        };
        let entry_name = match std::str::from_utf8(&item.name) {
            Ok(_) => name(&path).into(),
            Err(_) => {
                let raw = item.name.as_slice();
                let last = raw
                    .iter()
                    .rposition(|b| *b == b'/')
                    .map_or(raw, |at| &raw[at + 1..]);
                bytes_os(last.to_vec())
            }
        };
        let mode = match attrs {
            AttrKind::Unix if item.attributes != 0 => Some(item.attributes),
            _ => None,
        };
        let entry = FileEntry {
            name: entry_name,
            kind,
            size: u64::try_from(item.size).unwrap_or(0),
            modified: item.modified(),
            accessed: None,
            created: None,
            mode,
            uid: None,
            gid: None,
            attributes: None,
        };
        out.names.insert(path.clone(), item.name);
        index_items.push(Item {
            path,
            entry,
            hard_link: None,
        });
    }
    out.index = Index::from_items(index_items);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_password_in_the_log() {
        let args = ["7z", "a", "-psecret", "x.7z"].map(OsString::from);
        assert_eq!(shown(&args, Some("secret")), ["7z", "a", "-p***", "x.7z"]);
        assert_eq!(shown(&args[..2], Some("")), ["7z", "a"]);
        assert_eq!(shown(&args[..2], None), ["7z", "a"]);
    }
}
