// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Comparing in the workspace: `cm_CompareContents` (external diff tool),
//! `cm_CompareDirectories` (mark what differs) and `cm_SyncChangeDir`
//! (both panels follow each other into subfolders and back). Upstream
//! `doublecmd/src/umaincommands.pas` and `fmain.pas`
//! (`FileViewAfterChangePath`).

use std::{
    collections::HashSet,
    ffi::OsStr,
    path::{Path, PathBuf},
};

use dc_core::{
    Control, FileEntry, SourceError,
    compare::{self, CompareEntry, DIFFERS, INSTALL_HINT, KnownDiffer},
};
use gpui::{Context, Entity};

use crate::{
    actions::param,
    config::Config,
    i18n::{tr, trf},
    location::Location,
    panel::FilePanel,
    workspace::Workspace,
};

/// The diff tool to start: the configured one, or one we find.
pub(crate) fn differ(cx: &gpui::App) -> Option<(PathBuf, Option<&'static KnownDiffer>)> {
    let config = Config::get(cx);
    let d = &config.settings.differ;
    if d.enabled && !d.path.trim().is_empty() {
        let path = program_path(config, &d.path);
        let known = compare::known_differ(&path);
        return Some((path, known));
    }
    installed_differ().map(|(path, known)| (path, Some(known)))
}

/// The first tool we know that is installed.
pub(crate) fn installed_differ() -> Option<(PathBuf, &'static KnownDiffer)> {
    DIFFERS.iter().find_map(|known| {
        dc_platform::launch::find_program(known.programs, known.mac_app).map(|p| (p, known))
    })
}

/// A program as it is written in the settings.
pub(crate) fn program_path(config: &Config, path: &str) -> PathBuf {
    let path = config.with_path_vars(|vars| dc_config::hotlist::expand_path(path.trim(), vars));
    if path.contains('/') {
        PathBuf::from(path)
    } else {
        dc_platform::launch::which(&path).unwrap_or_else(|| PathBuf::from(path))
    }
}

/// A panel's entries with their index in its model.
type Rows = Vec<(usize, FileEntry)>;

/// Better modification times for the files of `rows` that `others` has too.
fn exact_times(place: &Location, rows: &mut Rows, others: &Rows) -> Result<(), SourceError> {
    if place.server().is_none() {
        return Ok(());
    }
    let source = place.open_source()?;
    let names: HashSet<&OsStr> = others.iter().map(|(_, e)| e.name.as_os_str()).collect();
    for (_, entry) in rows {
        if !entry.is_dir_like() && names.contains(entry.name.as_os_str()) {
            let path = place.source_path().join(&entry.name);
            if let Some(time) = source.exact_time(&path, &Control::new())? {
                entry.modified = Some(time);
            }
        }
    }
    Ok(())
}

/// Selects in both panels what is missing or newer there.
fn mark_differences(
    panels: [(&Entity<FilePanel>, &Rows); 2],
    files: bool,
    dirs: bool,
    cx: &mut Context<Workspace>,
) {
    let entries = panels.map(|(_, rows)| {
        rows.iter()
            .map(|(_, e)| CompareEntry {
                name: e.name.as_os_str(),
                is_dir: e.is_dir_like(),
                modified: e.modified,
            })
            .collect::<Vec<_>>()
    });
    let (mark_a, mark_b) = compare::compare_dirs(&entries[0], &entries[1], files, dirs);
    for ((panel, rows), marks) in panels.into_iter().zip([mark_a, mark_b]) {
        panel.update(cx, |panel, cx| {
            panel.update_model(cx, |model| {
                for ((index, _), mark) in rows.iter().zip(marks) {
                    if let Some(on) = mark {
                        model.set_selected(*index, on);
                    }
                }
            })
        });
    }
}

/// The files of `panel`'s selection (or cursor entry), and which are
/// folders.
fn targets(panel: &FilePanel) -> Result<Vec<(Location, bool)>, String> {
    let dir = panel.location();
    if dir.local_dir().is_none() && dir.git().is_none() {
        return Err(tr("Files inside archives cannot be compared; extract them first").into());
    }
    Ok(panel
        .model()
        .targets()
        .iter()
        .map(|row| (dir.child(&row.entry.name), row.entry.is_dir_like()))
        .collect())
}

impl Workspace {
    /// `cm_CompareContents`: the selected files or folders in the
    /// external diff tool. With `dir`, the two panels' folders.
    pub(crate) fn compare_contents(&mut self, params: &[String], cx: &mut Context<Self>) {
        match self.compare_list(params, cx) {
            Ok((places, folders)) => {
                let local = |place: &Location| place.local_dir().map(Path::to_owned);
                if let Some(paths) = places.iter().map(local).collect::<Option<Vec<_>>>() {
                    return self.run_differ(&paths, folders, cx);
                }
                let work = crate::location::file_task(move || {
                    let paths = places.iter().map(Location::file_to_compare);
                    paths.collect::<Result<Vec<_>, _>>()
                });
                cx.spawn(async move |this, cx| {
                    let paths = work.await;
                    this.update(cx, |this, cx| match paths {
                        Ok(paths) => this.run_differ(&paths, folders, cx),
                        Err(err) => this.show_message(err, cx),
                    })
                    .ok();
                })
                .detach();
            }
            Err(message) => self.show_message(message, cx),
        }
    }

    /// What to compare (upstream's selection rules), and whether they are
    /// folders.
    fn compare_list(
        &self,
        params: &[String],
        cx: &mut Context<Self>,
    ) -> Result<(Vec<Location>, bool), String> {
        let (active, other) = (self.active_panel().read(cx), self.other_panel().read(cx));
        if params.iter().any(|p| p == "dir") {
            let (Some(a), Some(b)) = (active.location().local_dir(), other.location().local_dir())
            else {
                return Err(tr("Folders inside archives cannot be compared").into());
            };
            let folders = [a, b].map(|dir| Location::Local(dir.to_owned()));
            return Ok((folders.into(), true));
        }
        let mut list = targets(active)?;
        if list.len() == 1 {
            let name = list[0].0.source_path().file_name().map(|n| n.to_owned());
            // Nothing selected on the other side and another folder there:
            // the file of the same name.
            let same_dir = active.location() == other.location();
            let same_name = (other.model().selected_count() == 0 && !same_dir)
                .then(|| {
                    let dir = other.location();
                    other
                        .model()
                        .entries()
                        .iter()
                        .find(|row| !row.gone && Some(&row.entry.name) == name.as_ref())
                        .map(|row| (dir.child(&row.entry.name), row.entry.is_dir_like()))
                })
                .flatten();
            let second = match same_name {
                Some(found) => vec![found],
                None => targets(other)?,
            };
            if second.len() != 1 {
                return Err(tr("Invalid selection: choose one file in each panel").into());
            }
            list.extend(second);
        }
        let dirs = list.iter().filter(|(_, is_dir)| *is_dir).count();
        let files = list.len() - dirs;
        if list.is_empty() {
            return Err(tr("No files selected").into());
        }
        if (files > 0 && dirs > 0) || files == 1 || dirs == 1 {
            return Err(tr("Invalid selection: compare two or three files, or two folders").into());
        }
        Ok((list.into_iter().map(|(p, _)| p).collect(), dirs > 0))
    }

    pub(crate) fn run_differ(&mut self, paths: &[PathBuf], folders: bool, cx: &mut Context<Self>) {
        let Some((program, known)) = differ(cx) else {
            return self.show_message(INSTALL_HINT.into(), cx);
        };
        let d = Config::get(cx).settings.differ.clone();
        let parameters = if d.enabled {
            match dc_core::params::split_args(&d.parameters) {
                Some(args) => args,
                None => {
                    return self
                        .show_message(tr("Differ parameters: a quote is not closed").into(), cx);
                }
            }
        } else {
            Vec::new()
        };
        let paths: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
        let args = compare::differ_args(known, &parameters, folders, &paths);
        let dir = Path::new(&paths[0])
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/"));
        let program_text = program.display().to_string();
        tracing::debug!(program = %program_text, ?args, "differ");
        let name = known.map_or(program_text.as_str(), |k| k.name);
        let what = trf!("Cannot start {name}", name);
        if d.enabled && d.run_in_terminal {
            let line = std::iter::once(program_text.as_str())
                .chain(args.iter().map(String::as_str))
                .map(dc_core::params::quote)
                .collect::<Vec<_>>()
                .join(" ");
            let terminals = crate::toolbar::Tools::get(cx).terminals().clone();
            let start = move || {
                dc_platform::launch::run_in_terminal(&line, &dir, d.keep_terminal_open, &terminals)
            };
            self.start_program(what, start, cx);
        } else {
            let start = move || dc_platform::launch::run(&program_text, &args, &dir);
            self.start_program(what, start, cx);
        }
    }

    /// `cm_CompareDirectories`: marks what is missing or newer on each
    /// side (`files`/`directories` parameters; files by default).
    pub(crate) fn compare_directories(&mut self, params: &[String], cx: &mut Context<Self>) {
        let flag = |key| param(params, key).map(|v| v.eq_ignore_ascii_case("true") || v == "1");
        let (mut files, dirs) = (
            flag("files").unwrap_or(true),
            flag("directories").unwrap_or(false),
        );
        if !files && !dirs {
            files = true;
        }
        let (active, other) = (self.active_panel().clone(), self.other_panel().clone());
        let rows = |panel: &Entity<FilePanel>, cx: &Context<Self>| {
            let model = panel.read(cx).model();
            (0..model.len())
                .filter_map(|i| Some((i, model.entry_row(i).filter(|row| !row.gone)?)))
                .map(|(i, row)| (i, row.entry.clone()))
                .collect::<Vec<_>>()
        };
        let (mut a, mut b) = (rows(&active, cx), rows(&other, cx));
        let places = [&active, &other].map(|panel| panel.read(cx).location().clone());
        if places.iter().all(|place| place.server().is_none()) {
            return mark_differences([(&active, &a), (&other, &b)], files, dirs, cx);
        }
        // Servers may have listed the times only roughly; asking for better
        // ones takes a while.
        let at = [&active, &other].map(|panel| panel.read(cx).generation());
        let exact = crate::location::off_ui(move || {
            let [place_a, place_b] = &places;
            exact_times(place_a, &mut a, &b)?;
            exact_times(place_b, &mut b, &a)?;
            Ok::<_, SourceError>((a, b))
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = exact.await else { return };
            this.update(cx, |this, cx| match result {
                // Listed again meanwhile: the rows are others.
                Ok(_) if [&active, &other].map(|p| p.read(cx).generation()) != at => {}
                Ok((a, b)) => mark_differences([(&active, &a), (&other, &b)], files, dirs, cx),
                Err(err) => this.show_message(err.to_string(), cx),
            })
            .ok();
        })
        .detach();
    }

    /// `cm_SyncChangeDir`: switches synchronous navigation on or off.
    pub(crate) fn toggle_sync_change_dir(&mut self, cx: &mut Context<Self>) {
        self.sync_dir = match self.sync_dir.take() {
            Some(_) => None,
            None => self
                .active_panel()
                .read(cx)
                .location()
                .local_dir()
                .map(Path::to_owned),
        };
        let text = if self.sync_dir.is_some() {
            tr("Synchronous navigation on")
        } else {
            tr("Synchronous navigation off")
        };
        self.show_message(text.into(), cx);
    }

    /// Upstream `FileViewAfterChangePath`: the active panel went into a
    /// subfolder or up one level; the other panel does the same. Anything
    /// else, or a missing folder there, switches it off.
    pub(crate) fn follow_sync_dir(&mut self, panel: &Entity<FilePanel>, cx: &mut Context<Self>) {
        let Some(previous) = self.sync_dir.clone() else {
            return;
        };
        if panel != self.active_panel() {
            return;
        }
        let Some(now) = panel.read(cx).location().local_dir().map(Path::to_owned) else {
            return self.stop_sync_dir("the panel left the file system", cx);
        };
        if now == previous {
            return;
        }
        let other = self.other_panel().clone();
        let Some(other_dir) = other.read(cx).location().local_dir().map(Path::to_owned) else {
            return self.stop_sync_dir("the other panel is not a folder", cx);
        };
        if now.parent() == Some(previous.as_path()) {
            // Into a subfolder: the other panel's listing must have it.
            let name = now.file_name().map(|n| n.to_owned());
            let has_it = other.read(cx).model().entries().iter().any(|row| {
                Some(&row.entry.name) == name.as_ref() && row.entry.is_dir_like() && !row.gone
            });
            match name.filter(|_| has_it) {
                Some(name) => {
                    let target = other_dir.join(name);
                    other.update(cx, |p, cx| p.navigate(Location::Local(target), None, cx));
                    self.sync_dir = Some(now);
                }
                None => self.stop_sync_dir("the other panel has no such folder", cx),
            }
        } else if previous.parent() == Some(now.as_path()) {
            // Up one level, with the cursor on the folder we came from.
            match other_dir.parent() {
                Some(parent) => {
                    let focus = other_dir.file_name().map(|n| n.to_owned());
                    let target = Location::Local(parent.to_owned());
                    other.update(cx, |p, cx| p.navigate(target, focus, cx));
                    self.sync_dir = Some(now);
                }
                None => self.stop_sync_dir("the other panel is at the root", cx),
            }
        } else {
            self.stop_sync_dir("the panel went elsewhere", cx);
        }
    }

    fn stop_sync_dir(&mut self, why: &str, cx: &mut Context<Self>) {
        self.sync_dir = None;
        self.show_message(trf!("Synchronous navigation off: {why}", why), cx);
    }
}
