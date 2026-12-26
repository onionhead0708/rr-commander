// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Settings as the UI uses them, kept as a GPUI global.

use std::path::{Path, PathBuf};

use dc_config::Settings;
use gpui::{App, Global};

use crate::{colors::FileColors, columns::Layouts};

/// The loaded settings and what is derived from them.
pub struct Config {
    /// Our settings file's contents.
    pub settings: Settings,
    /// Where they are stored.
    pub path: Option<PathBuf>,
    /// Parsed file colours.
    pub file_colors: FileColors,
    /// Show hidden files (`cm_ShowSysFiles`, upstream `gShowSystemFiles`).
    pub show_hidden: bool,
    /// The column sets, compiled.
    pub layouts: Layouts,
    /// The ignore list, compiled; `None` when off or empty.
    pub ignore: Option<std::sync::Arc<dc_core::IgnoreList>>,
}

impl Global for Config {}

/// Settings written before there were plugins of a kind get Double
/// Commander's list of them, once: whether `settings` (read from `path`)
/// changed. Nothing else is taken over.
fn take_plugins(settings: &mut Settings, path: &Path, doublecmd: &Path) -> bool {
    let Some(table) = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok())
    else {
        return false;
    };
    let missing = |kind: &str| table.get("plugins").is_none_or(|p| p.get(kind).is_none());
    let (archives, file_systems) = (missing("archives"), missing("file-systems"));
    let (content, search) = (missing("content"), missing("search"));
    if !(archives || file_systems || content || search)
        || !doublecmd.join("doublecmd.xml").is_file()
    {
        return false;
    }
    match dc_config::import_doublecmd(doublecmd) {
        Ok(imported) => {
            let theirs = imported.settings.plugins;
            if archives {
                settings.plugins.archives = theirs.archives;
            }
            if file_systems {
                settings.plugins.file_systems = theirs.file_systems;
            }
            if content {
                settings.plugins.content = theirs.content;
            }
            if search {
                settings.plugins.search = theirs.search;
            }
            tracing::info!(
                archives,
                file_systems,
                content,
                search,
                "plugins taken over from Double Commander"
            );
            true
        }
        Err(err) => {
            tracing::warn!("plugins not taken over: {err}");
            false
        }
    }
}

impl Config {
    /// Where plugins keep their settings.
    pub fn plugin_dir(&self) -> PathBuf {
        self.path
            .as_deref()
            .and_then(Path::parent)
            .map_or_else(std::env::temp_dir, |dir| dir.join("plugins"))
    }

    /// Loads our settings file; problems are logged and give defaults.
    ///
    /// Double Commander's configuration is imported (and saved as ours)
    /// when `import_from` names its directory, or on the first start when
    /// we have no settings yet and Double Commander's exist. The second
    /// value says what happened, for the user.
    pub fn load(import_from: Option<PathBuf>) -> (Self, Option<String>) {
        let path = dc_config::config_file();
        let first_start = path.as_ref().is_some_and(|p| !p.exists());
        let import_dir = import_from.or_else(|| {
            dc_config::doublecmd_config_dir()
                .filter(|dir| first_start && dir.join("doublecmd.xml").is_file())
        });
        if let Some(dir) = import_dir {
            match dc_config::import_doublecmd(&dir) {
                Ok(imported) => {
                    for warning in &imported.warnings {
                        tracing::warn!("import: {warning}");
                    }
                    let mut note = format!(
                        "Imported Double Commander settings from {} ({} hotkeys",
                        dir.display(),
                        imported.settings.hotkeys.len()
                    );
                    if !imported.warnings.is_empty() {
                        note.push_str(&format!(
                            ", {} warnings in the log",
                            imported.warnings.len()
                        ));
                    }
                    note.push(')');
                    if let Some(path) = &path
                        && let Err(err) = imported.settings.save(path)
                    {
                        note.push_str(&format!("; not saved: {err}"));
                    }
                    if let Some(path) = &path {
                        let lists = dc_config::history_file(path);
                        if !lists.exists()
                            && let Err(err) = imported.histories.save(&lists)
                        {
                            tracing::warn!("import: {err}");
                        }
                    }
                    return (Self::new(imported.settings, path), Some(note));
                }
                Err(err) => {
                    tracing::warn!("import from {}: {err}", dir.display());
                    let note = format!("Could not import {}: {err}", dir.display());
                    let (config, _) = Self::load_file(path);
                    return (config, Some(note));
                }
            }
        }
        let (mut config, note) = Self::load_file(path);
        if note.is_none()
            && let Some(path) = &config.path
            && let Some(dir) = dc_config::doublecmd_config_dir()
            && take_plugins(&mut config.settings, path, &dir)
            && let Err(err) = config.save()
        {
            tracing::warn!("settings not saved: {err}");
        }
        (config, note)
    }

    fn load_file(path: Option<PathBuf>) -> (Self, Option<String>) {
        let mut note = None;
        let settings = match &path {
            Some(path) => Settings::load(path).unwrap_or_else(|err| {
                tracing::warn!("settings: {err}; using defaults");
                note = Some(format!("Settings not loaded: {err}"));
                Settings::default()
            }),
            None => Settings::default(),
        };
        (Self::new(settings, path), note)
    }

    /// From `settings`.
    pub fn new(settings: Settings, path: Option<PathBuf>) -> Self {
        Self {
            file_colors: FileColors::new(&settings.file_colors),
            layouts: Layouts::new(&settings.column_sets),
            ignore: compile_ignore(&settings.ignore_list),
            settings,
            path,
            show_hidden: false,
        }
    }

    /// Recompiles the ignore list after `settings.ignore_list` changed.
    pub fn update_ignore(&mut self) {
        self.ignore = compile_ignore(&self.settings.ignore_list);
    }

    /// The global.
    pub fn get(cx: &App) -> &Self {
        cx.global::<Self>()
    }

    /// Replaces the column sets and recompiles them (not saved).
    pub fn set_column_sets(&mut self, sets: Vec<dc_config::ColumnSet>) {
        self.layouts = Layouts::new(&sets);
        self.settings.column_sets = sets;
    }

    /// Writes the settings to our file (nothing without one).
    pub fn save(&self) -> Result<(), dc_config::ConfigError> {
        match &self.path {
            Some(path) => self.settings.save(path),
            None => Ok(()),
        }
    }

    /// Calls `f` with the values hotlist paths expand to
    /// ([`dc_config::hotlist::expand_path`]).
    pub fn with_path_vars<R>(&self, f: impl FnOnce(&dc_config::PathVars) -> R) -> R {
        let home = crate::location::home_dir();
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf));
        let config_dir = self
            .path
            .as_deref()
            .and_then(std::path::Path::parent)
            .map(std::path::Path::to_path_buf);
        let today = jiff::Zoned::now().date().to_string();
        let env = |name: &str| std::env::var(name).ok();
        let user = current_user();
        f(&dc_config::PathVars {
            home: home.as_deref(),
            commander_path: exe_dir.as_deref(),
            config_path: config_dir.as_deref(),
            today: Some(&today),
            user: user.as_deref(),
            env: &env,
        })
    }

    /// The special directories for the hotlist menus (upstream
    /// `gSpecialDirList`).
    pub fn special_dirs(&self) -> Vec<dc_config::hotlist::SpecialDir> {
        let only_valid = self.settings.hotlist.show_only_valid_env;
        self.with_path_vars(|vars| {
            dc_config::hotlist::special_dirs(vars, std::env::vars(), only_valid)
        })
    }
}

fn compile_ignore(list: &dc_config::IgnoreList) -> Option<std::sync::Arc<dc_core::IgnoreList>> {
    let compiled = dc_core::IgnoreList::new(&list.masks);
    (list.enabled && !compiled.is_empty()).then(|| std::sync::Arc::new(compiled))
}

/// Upstream `GetCurrentUserName`: the login name.
fn current_user() -> Option<String> {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .ok()
        .filter(|u| !u.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugins_are_taken_over_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        std::fs::write(
            dir.path().join("doublecmd.xml"),
            "<doublecmd><Plugins><WcxPlugins><WcxPlugin Enabled=\"True\">\
             <ArchiveExt>deb</ArchiveExt><Path>/p/deb.wcx</Path><Flags>4</Flags>\
             </WcxPlugin></WcxPlugins><WfxPlugins><WfxPlugin>\
             <Name>X</Name><Path>/p/x.wfx</Path></WfxPlugin></WfxPlugins><WdxPlugins><WdxPlugin>\
             <Name>Y</Name><Path>/p/y.wdx</Path></WdxPlugin></WdxPlugins>\
             <DsxPlugins><DsxPlugin><Name>Z</Name><Path>/p/z.dsx</Path></DsxPlugin></DsxPlugins>\
             </Plugins></doublecmd>",
        )
        .unwrap();
        std::fs::write(&path, "flat-path-width = 123\n").unwrap();

        let mut settings = Settings::load(&path).unwrap();
        assert!(take_plugins(&mut settings, &path, dir.path()));
        assert_eq!(settings.plugins.archives.len(), 1);
        assert_eq!(settings.flat_path_width, 123);

        // Written when there were only archive plugins.
        let before = "[[plugins.archives]]\nextension = \"a\"\npath = \"/p/a.wcx\"\n";
        std::fs::write(&path, before).unwrap();
        let mut settings = Settings::load(&path).unwrap();
        assert!(take_plugins(&mut settings, &path, dir.path()));
        assert_eq!(settings.plugins.archives[0].extension, "a");
        assert_eq!(settings.plugins.file_systems[0].name, "X");
        assert_eq!(settings.plugins.content[0].name, "Y");
        assert_eq!(settings.plugins.search[0].name, "Z");

        // Emptied by the user: it stays empty.
        settings.plugins.archives.clear();
        settings.plugins.file_systems.clear();
        settings.plugins.content.clear();
        settings.plugins.search.clear();
        settings.save(&path).unwrap();
        let mut settings = Settings::load(&path).unwrap();
        assert!(!take_plugins(&mut settings, &path, dir.path()));
        assert_eq!(settings.plugins, dc_config::Plugins::default());
    }
}
