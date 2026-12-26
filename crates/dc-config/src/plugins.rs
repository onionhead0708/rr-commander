// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Which plugins are used for which files (upstream `TWCXModuleList`,
//! `doublecmd/src/uwcxmodule.pas`). Nothing here loads a plugin.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

/// The configured plugins.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Plugins {
    /// Archive (WCX) plugins; the first enabled one for an extension counts.
    pub archives: Vec<ArchivePlugin>,
    /// File system (WFX) plugins, each a folder of `wfx://`.
    pub file_systems: Vec<FileSystemPlugin>,
    /// Content (WDX) plugins: more about files, for columns and searches.
    pub content: Vec<ContentPlugin>,
    /// Search (DSX) plugins: find files without a walk.
    pub search: Vec<SearchPlugin>,
}

/// One extension handled by an archive plugin (upstream `WcxPlugin`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct ArchivePlugin {
    /// Whether it is used.
    pub enabled: bool,
    /// The file extension, without a dot.
    pub extension: String,
    /// The `.wcx` file (may hold variables such as `%COMMANDER_PATH%`).
    pub path: String,
    /// What the plugin said it can do when it was added (`PK_CAPS_*`).
    pub flags: i32,
}

impl Default for ArchivePlugin {
    fn default() -> Self {
        Self {
            enabled: true,
            extension: String::new(),
            path: String::new(),
            flags: 0,
        }
    }
}

/// A file system plugin (upstream `WfxPlugin`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct FileSystemPlugin {
    /// Whether it is used.
    pub enabled: bool,
    /// The name it is shown under, the first part of its addresses.
    pub name: String,
    /// The `.wfx` file (may hold variables such as `%COMMANDER_PATH%`).
    pub path: String,
}

impl Default for FileSystemPlugin {
    fn default() -> Self {
        Self {
            enabled: true,
            name: String::new(),
            path: String::new(),
        }
    }
}

/// A content plugin (upstream `WdxPlugin`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct ContentPlugin {
    /// Whether it is used (upstream has no such switch).
    pub enabled: bool,
    /// The name that column functions use: `[Plugin(name).field{}]`.
    pub name: String,
    /// The `.wdx` file or `.lua` script (may hold variables such as
    /// `%COMMANDER_PATH%`).
    pub path: String,
    /// Which files it is for, e.g. `EXT="MP3"`; empty asks the plugin.
    pub detect: String,
}

impl Default for ContentPlugin {
    fn default() -> Self {
        Self {
            enabled: true,
            name: String::new(),
            path: String::new(),
            detect: String::new(),
        }
    }
}

/// A search plugin (upstream `DsxPlugin`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct SearchPlugin {
    /// Whether it is used (upstream has no such switch).
    pub enabled: bool,
    /// Its name in the list and in search templates.
    pub name: String,
    /// The `.dsx` file (may hold variables such as `%COMMANDER_PATH%`).
    pub path: String,
    /// What it does, shown after the name.
    pub description: String,
}

impl Default for SearchPlugin {
    fn default() -> Self {
        Self {
            enabled: true,
            name: String::new(),
            path: String::new(),
            description: String::new(),
        }
    }
}

impl SearchPlugin {
    /// Its name as the list shows it, and upstream's templates keep it
    /// (`TfrmFindDlg.LoadPlugins`).
    pub fn label(&self) -> String {
        match self.description.as_str() {
            "" => self.name.clone(),
            text => format!("{} ({text})", self.name),
        }
    }
}

/// `name` without the characters an address cannot hold
/// (`RepairPluginName`, `uwfxpluginutil.pas`).
pub fn repair_name(name: &str) -> String {
    name.trim().replace(['\\', '/', ':'], "_")
}

impl Plugins {
    /// The enabled file system plugins that can be addressed.
    pub fn enabled_file_systems(&self) -> impl Iterator<Item = &FileSystemPlugin> {
        self.file_systems
            .iter()
            .filter(|p| p.enabled && !p.path.is_empty() && repair_name(&p.name) == p.name)
            .filter(|p| !matches!(p.name.as_str(), "" | "." | ".."))
    }

    /// The first enabled file system plugin called `name`, in any case
    /// (`FindFirstEnabledByName`).
    pub fn file_system(&self, name: &str) -> Option<&FileSystemPlugin> {
        let name = name.to_lowercase();
        self.enabled_file_systems()
            .find(|p| p.name.to_lowercase() == name)
    }

    /// The enabled content plugins; of several with one name, in any case,
    /// the first (`TWDXModuleList.GetWdxModule`).
    pub fn enabled_content(&self) -> Vec<&ContentPlugin> {
        let mut found: Vec<&ContentPlugin> = Vec::new();
        for plugin in &self.content {
            let name = plugin.name.to_lowercase();
            if plugin.enabled
                && !name.is_empty()
                && !plugin.path.is_empty()
                && !found.iter().any(|p| p.name.to_lowercase() == name)
            {
                found.push(plugin);
            }
        }
        found
    }

    /// The enabled search plugins.
    pub fn enabled_search(&self) -> impl Iterator<Item = &SearchPlugin> {
        (self.search.iter()).filter(|p| p.enabled && !p.name.is_empty() && !p.path.is_empty())
    }

    /// The enabled search plugin that a template calls `name`: by its label
    /// or its name, in any case.
    pub fn search_plugin(&self, name: &str) -> Option<&SearchPlugin> {
        let name = name.to_lowercase();
        self.enabled_search()
            .find(|p| p.label().to_lowercase() == name)
            .or_else(|| {
                self.enabled_search()
                    .find(|p| p.name.to_lowercase() == name)
            })
    }

    /// The plugin for a file called `name`: the first enabled one with its
    /// last extension, upper or lower case (`FindFirstEnabledByName`).
    pub fn archive_for(&self, name: &OsStr) -> Option<&ArchivePlugin> {
        let extension = Path::new(name).extension()?.to_str()?;
        self.archives
            .iter()
            .find(|p| p.enabled && p.extension.eq_ignore_ascii_case(extension))
    }
}

/// The kinds of plugins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginKind {
    /// `.wcx`
    Archive,
    /// `.wfx`
    FileSystem,
    /// `.wdx`, `.lua`
    Content,
    /// `.dsx`
    Search,
}

impl PluginKind {
    /// All, in the order of the settings.
    pub const ALL: [Self; 4] = [Self::Archive, Self::FileSystem, Self::Content, Self::Search];

    /// The kind with the file extension `extension`, in any case; a `64`
    /// after it is left out (`cm_AddPlugin`, `umaincommands.pas:5524`).
    pub fn from_extension(extension: &str) -> Option<Self> {
        let extension = extension.trim_start_matches('.').to_lowercase();
        match extension.strip_suffix("64").unwrap_or(&extension) {
            "wcx" => Some(Self::Archive),
            "wfx" => Some(Self::FileSystem),
            "wdx" | "lua" => Some(Self::Content),
            "dsx" => Some(Self::Search),
            _ => None,
        }
    }

    /// The kind of the plugin file `path`, by its name.
    pub fn of(path: &Path) -> Option<Self> {
        Self::from_extension(path.extension()?.to_str()?)
    }
}

/// The file extensions in `text`, each once: `zip, *.TAR .7z`.
pub fn parse_extensions(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for word in text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';')) {
        let word = word.trim_start_matches('*').trim_start_matches('.');
        if !word.is_empty() && !found.iter().any(|f| f.eq_ignore_ascii_case(word)) {
            found.push(word.to_owned());
        }
    }
    found
}

/// `name`, with a number if it is among `taken` in any case.
pub fn free_name<'a>(name: &str, taken: impl Iterator<Item = &'a str>) -> String {
    let taken: Vec<String> = taken.map(str::to_lowercase).collect();
    (1..)
        .map(|n| match n {
            1 => name.to_owned(),
            n => format!("{name} {n}"),
        })
        .find(|name| !taken.contains(&name.to_lowercase()))
        .unwrap_or_default()
}

/// Archive plugins as the settings window shows them: by file, with all
/// extensions of it (upstream `wcvmByPlugin`).
impl Plugins {
    /// The files of the archive plugins, each once, in order.
    pub fn archive_files(&self) -> Vec<&str> {
        let mut files: Vec<&str> = Vec::new();
        for plugin in &self.archives {
            if !files.contains(&plugin.path.as_str()) {
                files.push(&plugin.path);
            }
        }
        files
    }

    /// Adds `extensions` for `file`, without those it has. An entry without
    /// an extension, as a new file has it, goes.
    pub fn add_archive_extensions(&mut self, file: &str, extensions: &[String], flags: i32) {
        let same = |p: &ArchivePlugin| p.path == file;
        // After the last of the file, so that others keep their rank.
        let mut at = (self.archives.iter())
            .rposition(same)
            .map_or(self.archives.len(), |i| i + 1);
        for extension in extensions {
            let known = |p: &ArchivePlugin| same(p) && p.extension.eq_ignore_ascii_case(extension);
            if !self.archives.iter().any(known) {
                let plugin = ArchivePlugin {
                    enabled: true,
                    extension: extension.clone(),
                    path: file.to_owned(),
                    flags,
                };
                self.archives.insert(at, plugin);
                at += 1;
            }
        }
        if (self.archives.iter()).any(|p| same(p) && !p.extension.is_empty()) {
            self.archives
                .retain(|p| !same(p) || !p.extension.is_empty());
        }
    }

    /// Puts all entries of `file` before those of `before`, so that it is
    /// asked first for extensions both have.
    pub fn move_archive_file(&mut self, file: &str, before: &str) {
        let (moved, mut rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.archives)
            .into_iter()
            .partition(|p| p.path == file);
        let at = (rest.iter())
            .position(|p| p.path == before)
            .unwrap_or(rest.len());
        rest.splice(at..at, moved);
        self.archives = rest;
    }
}

/// Where Double Commander is installed (its `%COMMANDER_PATH%`, which holds
/// `plugins/`), if it is found in one of the usual places.
pub fn doublecmd_program_dir() -> Option<PathBuf> {
    // A package puts a link to the real program on the PATH.
    let on_path = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .filter(|dir| dir.is_absolute())
            .filter_map(|dir| dir.join("doublecmd").canonicalize().ok())
            .filter_map(|program| program.parent().map(Path::to_owned))
            .find(|dir| dir.join("plugins").is_dir())
    });
    on_path.or_else(|| {
        [
            "/usr/lib/doublecmd",
            "/usr/lib64/doublecmd",
            "/usr/local/lib/doublecmd",
            "/opt/doublecmd",
        ]
        .into_iter()
        .map(PathBuf::from)
        .find(|dir| dir.join("plugins").is_dir())
    })
}

/// `path` with a leading `%COMMANDER_PATH%` (any case) replaced by
/// `program_dir`: in an imported configuration it means Double Commander's
/// directory, not ours.
pub(crate) fn resolve_commander_path(path: &str, program_dir: &Path) -> String {
    let variable = crate::hotlist::COMMANDER_PATH_VAR;
    match path.get(..variable.len()) {
        Some(start) if start.eq_ignore_ascii_case(variable) => {
            format!("{}{}", program_dir.display(), &path[variable.len()..])
        }
        _ => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin(extension: &str, path: &str, enabled: bool) -> ArchivePlugin {
        ArchivePlugin {
            enabled,
            extension: extension.into(),
            path: path.into(),
            flags: 4,
        }
    }

    #[test]
    fn kinds_extensions_and_names() {
        let kind = |name: &str| PluginKind::of(Path::new(name));
        assert_eq!(kind("/x/a.WCX"), Some(PluginKind::Archive));
        assert_eq!(kind("a.wfx64"), Some(PluginKind::FileSystem));
        assert_eq!(kind("a.lua"), Some(PluginKind::Content));
        assert_eq!(kind("a.dsx"), Some(PluginKind::Search));
        assert_eq!((kind("a.wlx"), kind("wcx")), (None, None));
        assert_eq!(
            parse_extensions(" zip, *.TAR;.7z Zip * ."),
            ["zip", "TAR", "7z"]
        );
        let taken = || ["FTP", "ftp 2"].into_iter();
        assert_eq!(free_name("ftp", taken()), "ftp 3");
        assert_eq!(free_name("x", taken()), "x");
    }

    #[test]
    fn archive_plugins_by_file() {
        let order = |plugins: &Plugins| {
            let show = |p: &ArchivePlugin| format!("{}:{}", p.path, p.extension);
            plugins.archives.iter().map(show).collect::<Vec<_>>()
        };
        let mut plugins = Plugins {
            archives: vec![
                plugin("zip", "a", true),
                plugin("zip", "b", false),
                plugin("tar", "a", true),
                plugin("", "c", true),
            ],
            ..Plugins::default()
        };
        assert_eq!(plugins.archive_files(), ["a", "b", "c"]);
        plugins.add_archive_extensions("a", &["ZIP".into(), "gz".into()], 7);
        // A new file keeps its entry until it has an extension.
        plugins.add_archive_extensions("c", &[], 7);
        assert_eq!(order(&plugins), ["a:zip", "b:zip", "a:tar", "a:gz", "c:"]);
        plugins.add_archive_extensions("c", &["rar".into()], 7);
        plugins.move_archive_file("b", "a");
        assert_eq!(
            order(&plugins),
            ["b:zip", "a:zip", "a:tar", "a:gz", "c:rar"]
        );
        plugins.move_archive_file("c", "a");
        assert_eq!(plugins.archive_files(), ["b", "c", "a"]);
    }

    #[test]
    fn first_enabled_plugin_for_the_extension() {
        let plugins = Plugins {
            archives: vec![
                plugin("deb", "off.wcx", false),
                plugin("deb", "on.wcx", true),
                plugin("deb", "later.wcx", true),
            ],
            ..Plugins::default()
        };
        let path = |name: &str| {
            plugins
                .archive_for(OsStr::new(name))
                .map(|p| p.path.as_str())
        };
        assert_eq!(path("a_1.2.DEB"), Some("on.wcx"));
        assert_eq!(path("a.rpm"), None);
        assert_eq!(path("deb"), None);
        assert_eq!(path(".deb"), None);
    }

    #[test]
    fn file_systems_by_name() {
        let plugin = |name: &str, path: &str, enabled| FileSystemPlugin {
            enabled,
            name: name.into(),
            path: path.into(),
        };
        let plugins = Plugins {
            file_systems: vec![
                plugin("FTP", "off.wfx", false),
                plugin("FTP", "on.wfx", true),
                plugin("a/b", "bad.wfx", true),
                plugin("..", "bad.wfx", true),
                plugin("", "bad.wfx", true),
            ],
            ..Plugins::default()
        };
        let path = |name| plugins.file_system(name).map(|p| p.path.as_str());
        assert_eq!(path("ftp"), Some("on.wfx"));
        assert_eq!(path("a/b"), None);
        assert_eq!(plugins.enabled_file_systems().count(), 1);
        assert_eq!(repair_name(" C:/x\\y"), "C__x_y");
    }

    #[test]
    fn commander_path_in_any_case() {
        let dir = Path::new("/opt/dc");
        assert_eq!(
            resolve_commander_path("%commander_path%/plugins/a.wcx", dir),
            "/opt/dc/plugins/a.wcx"
        );
        assert_eq!(resolve_commander_path("/x/a.wcx", dir), "/x/a.wcx");
        assert_eq!(resolve_commander_path("é", dir), "é");
    }
}
