// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The directory hotlist (`cm_DirHotList`, upstream
//! `doublecmd/src/uhotdir.pas`, `TDirectoryHotlist`).
//!
//! Upstream keeps a flat list with start-menu / end-menu markers; we keep a
//! tree ([`HotlistItem::Menu`] holds its items) and convert on import.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The hotlist and its options (upstream `gHotDir*`, `gShowPathInPopup`,
/// `gWhereToAddNewHotDir`, `gShowOnlyValidEnv`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Hotlist {
    /// "Add current dir" also stores the other panel's directory as the
    /// target (`gHotDirAddTargetOrNot`).
    pub add_target: bool,
    /// Show each entry's path in the popup (`gShowPathInPopup`).
    pub show_path: bool,
    /// Where new entries go (`gWhereToAddNewHotDir`).
    pub where_to_add: WhereToAdd,
    /// Special-dir menus list only environment variables whose value is
    /// an absolute path (`gShowOnlyValidEnv`).
    pub show_only_valid_env: bool,
    /// How added paths are written (`gHotDirFilenameStyle`).
    pub filename_style: FilenameStyle,
    /// The base of [`FilenameStyle::RelativeTo`]
    /// (`gHotDirPathToBeRelativeTo`).
    pub relative_to: String,
    /// [`Self::filename_style`] applies to paths (`hdpmSource`).
    pub relative_paths: bool,
    /// … and to targets (`hdpmTarget`).
    pub relative_targets: bool,
    /// The entries, in menu order.
    pub items: Vec<HotlistItem>,
}

impl Default for Hotlist {
    fn default() -> Self {
        Self {
            add_target: false,
            show_path: false,
            where_to_add: WhereToAdd::default(),
            show_only_valid_env: true,
            filename_style: FilenameStyle::default(),
            relative_to: COMMANDER_PATH_VAR.to_owned(),
            relative_paths: false,
            relative_targets: false,
            items: Vec::new(),
        }
    }
}

/// `%COMMANDER_PATH%` (upstream `EnvVarCommanderPath`; `%` on every
/// system for backward compatibility).
pub const COMMANDER_PATH_VAR: &str = "%COMMANDER_PATH%";

/// How a path added to the hotlist is written (upstream
/// `TConfigFilenameStyle`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FilenameStyle {
    /// `pfsAbsolutePath`.
    #[default]
    Absolute,
    /// `pfsRelativeToDC`: relative to `%COMMANDER_PATH%`.
    RelativeToCommander,
    /// `pfsRelativeToFollowingPath`: relative to
    /// [`Hotlist::relative_to`].
    RelativeTo,
}

impl FilenameStyle {
    /// From upstream's ordinal.
    pub fn from_upstream(value: u32) -> Self {
        match value {
            1 => Self::RelativeToCommander,
            2 => Self::RelativeTo,
            _ => Self::Absolute,
        }
    }
}

/// Where an added directory goes (upstream `TPositionWhereToAddHotDir`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WhereToAdd {
    /// `ahdFirst`.
    First,
    /// `ahdLast`.
    Last,
    /// `ahdSmart`: next to the entry whose path is closest
    /// (`TfrmOptionsDirectoryHotlist.TryToGetCloserHotDir`).
    #[default]
    Smart,
}

impl WhereToAdd {
    /// From upstream's ordinal.
    pub fn from_upstream(value: u32) -> Self {
        match value {
            0 => Self::First,
            1 => Self::Last,
            _ => Self::Smart,
        }
    }
}

/// One hotlist entry (upstream `TKindOfHotDirEntry`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum HotlistItem {
    /// `hd_CHANGEPATH`.
    Dir(HotDir),
    /// `hd_COMMAND`: runs `command` (`cm_Name param…`).
    Command {
        /// Menu caption.
        name: String,
        /// The command and its parameters, space-separated.
        command: String,
    },
    /// `hd_SEPARATOR`.
    Separator,
    /// `hd_STARTMENU` … `hd_ENDMENU`.
    Menu {
        /// Menu caption.
        name: String,
        /// Its entries.
        #[serde(default)]
        items: Vec<HotlistItem>,
    },
}

/// A directory entry.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct HotDir {
    /// Menu caption.
    pub name: String,
    /// The directory for the active panel; may hold variables
    /// ([`expand_path`]).
    pub path: String,
    /// The directory for the other panel, if any.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub target: String,
    /// Sort to apply in the active panel (upstream `HotDirPathSort`).
    #[serde(skip_serializing_if = "is_unsorted")]
    pub path_sort: HotSort,
    /// Sort to apply in the other panel (upstream `HotDirTargetSort`).
    #[serde(skip_serializing_if = "is_unsorted")]
    pub target_sort: HotSort,
}

fn is_unsorted(sort: &HotSort) -> bool {
    *sort == HotSort::Keep
}

/// The sort a hotlist entry asks for (upstream `HotDirPathSort` values,
/// `doublecmd/src/fmain.pas`, `HotDirActualSwitchToDir`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HotSort {
    /// 0: leave the sort as it is.
    #[default]
    Keep,
    /// 1.
    NameAscending,
    /// 2.
    NameDescending,
    /// 3.
    ExtAscending,
    /// 4.
    ExtDescending,
    /// 5: largest first.
    SizeDescending,
    /// 6.
    SizeAscending,
    /// 7: newest first.
    DateDescending,
    /// 8.
    DateAscending,
}

impl HotSort {
    /// From upstream's number; unknown values keep the sort.
    pub fn from_upstream(value: u32) -> Self {
        match value {
            1 => Self::NameAscending,
            2 => Self::NameDescending,
            3 => Self::ExtAscending,
            4 => Self::ExtDescending,
            5 => Self::SizeDescending,
            6 => Self::SizeAscending,
            7 => Self::DateDescending,
            8 => Self::DateAscending,
            _ => Self::Keep,
        }
    }

    /// Upstream's number.
    pub fn to_upstream(self) -> u32 {
        match self {
            Self::Keep => 0,
            Self::NameAscending => 1,
            Self::NameDescending => 2,
            Self::ExtAscending => 3,
            Self::ExtDescending => 4,
            Self::SizeDescending => 5,
            Self::SizeAscending => 6,
            Self::DateDescending => 7,
            Self::DateAscending => 8,
        }
    }
}

/// One `<HotDir Name=… Path=… Target=… PathSort=… TargetSort=…/>` of
/// upstream's `DirectoryHotList` section.
#[derive(Clone, Debug, Default)]
pub struct UpstreamHotDir {
    /// `Name`.
    pub name: String,
    /// `Path`.
    pub path: String,
    /// `Target`.
    pub target: String,
    /// `PathSort`.
    pub path_sort: u32,
    /// `TargetSort`.
    pub target_sort: u32,
}

/// Builds the tree from upstream's flat list, with the rules of
/// `TDirectoryHotlist.LoadFromXml`: `-` is a separator, `-name` opens a
/// sub-menu, `--` closes one (a stray close is dropped, unclosed menus are
/// closed at the end), a path starting with `cm_` is a command.
pub fn from_upstream(entries: impl IntoIterator<Item = UpstreamHotDir>) -> Vec<HotlistItem> {
    // Stack of open menus: (name, items); the bottom one is the top level.
    let mut stack: Vec<(String, Vec<HotlistItem>)> = vec![(String::new(), Vec::new())];
    for e in entries {
        let item = if e.name == "-" {
            HotlistItem::Separator
        } else if e.name == "--" {
            if stack.len() > 1 {
                let (name, items) = stack.pop().expect("more than one level");
                push(&mut stack, HotlistItem::Menu { name, items });
            }
            continue;
        } else if let Some(name) = e.name.strip_prefix('-')
            && !name.is_empty()
            && !name.starts_with('-')
        {
            stack.push((name.to_owned(), Vec::new()));
            continue;
        } else if e.path.to_lowercase().starts_with("cm_") {
            HotlistItem::Command {
                name: e.name,
                command: e.path,
            }
        } else {
            HotlistItem::Dir(HotDir {
                name: e.name,
                path: exclude_trailing_delimiter(&e.path),
                target: exclude_trailing_delimiter(&e.target),
                path_sort: HotSort::from_upstream(e.path_sort),
                target_sort: HotSort::from_upstream(e.target_sort),
            })
        };
        push(&mut stack, item);
    }
    while stack.len() > 1 {
        let (name, items) = stack.pop().expect("more than one level");
        push(&mut stack, HotlistItem::Menu { name, items });
    }
    stack.pop().map(|(_, items)| items).unwrap_or_default()
}

fn push(stack: &mut [(String, Vec<HotlistItem>)], item: HotlistItem) {
    stack.last_mut().expect("top level").1.push(item);
}

/// The flat list upstream saves (`TDirectoryHotlist.SaveToXml`): the
/// reverse of [`from_upstream`].
pub fn to_upstream(items: &[HotlistItem]) -> Vec<UpstreamHotDir> {
    fn walk(items: &[HotlistItem], out: &mut Vec<UpstreamHotDir>) {
        let marker = |name: String| UpstreamHotDir {
            name,
            ..UpstreamHotDir::default()
        };
        for item in items {
            match item {
                HotlistItem::Dir(d) => out.push(UpstreamHotDir {
                    name: d.name.clone(),
                    path: d.path.clone(),
                    target: d.target.clone(),
                    path_sort: d.path_sort.to_upstream(),
                    target_sort: d.target_sort.to_upstream(),
                }),
                HotlistItem::Command { name, command } => out.push(UpstreamHotDir {
                    name: name.clone(),
                    path: command.clone(),
                    ..UpstreamHotDir::default()
                }),
                HotlistItem::Separator => out.push(marker("-".into())),
                HotlistItem::Menu { name, items } => {
                    out.push(marker(format!("-{name}")));
                    walk(items, out);
                    out.push(marker("--".into()));
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(items, &mut out);
    out
}

/// A `.hotlist` file (upstream `ExportDoubleCommander`): a `doublecmd`
/// document with the `DirectoryHotList` section only; default values are
/// left out as upstream does.
pub fn to_hotlist_file(items: &[HotlistItem]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<doublecmd>\n  <DirectoryHotList>\n",
    );
    for e in to_upstream(items) {
        out.push_str(&format!(
            "    <HotDir Name=\"{}\" Path=\"{}\"",
            xml_attr(&e.name),
            xml_attr(&e.path)
        ));
        if !e.target.is_empty() {
            out.push_str(&format!(" Target=\"{}\"", xml_attr(&e.target)));
        }
        if e.path_sort != 0 {
            out.push_str(&format!(" PathSort=\"{}\"", e.path_sort));
        }
        if e.target_sort != 0 {
            out.push_str(&format!(" TargetSort=\"{}\"", e.target_sort));
        }
        out.push_str("/>\n");
    }
    out.push_str("  </DirectoryHotList>\n</doublecmd>\n");
    out
}

pub(crate) fn xml_attr(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            '\t' => out.push_str("&#9;"),
            c => out.push(c),
        }
    }
    out
}

/// What a special directory is (upstream `TKindOfSpecialDir`; the Windows
/// shell folders do not exist here).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SpecialKind {
    /// `sd_DOUBLECOMMANDER`: `$COMMANDER_PATH`, `$DC_CONFIG_PATH`, …
    Commander,
    /// `sd_ENVIRONMENTVARIABLE`.
    Environment,
}

/// One special directory (upstream `TSpecialDir`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpecialDir {
    /// Its group.
    pub kind: SpecialKind,
    /// The variable as written in a path, `$NAME`.
    pub name: String,
    /// Its value, without a trailing `/`.
    pub path: String,
}

impl SpecialDir {
    /// Shown in menus: upstream lists a Double Commander variable only
    /// when its value is an absolute path (so not `$DC_TODAYSDATE` or
    /// `$CURRENTUSER`).
    pub fn in_menus(&self) -> bool {
        self.kind != SpecialKind::Commander || self.path.starts_with('/')
    }
}

/// Upstream `TSpecialDirList.PopulateSpecialDir` on Unix: the Double
/// Commander variables, then the environment (only absolute values with
/// `only_valid`), sorted by group and then by name, ignoring case.
pub fn special_dirs(
    vars: &PathVars,
    env: impl IntoIterator<Item = (String, String)>,
    only_valid: bool,
) -> Vec<SpecialDir> {
    let commander = |name: &str, path: String| SpecialDir {
        kind: SpecialKind::Commander,
        name: format!("${name}"),
        path,
    };
    let shown = |p: Option<&Path>| {
        p.map(|p| exclude_trailing_delimiter(&p.display().to_string()))
            .unwrap_or_default()
    };
    let mut list = vec![
        commander("COMMANDER_PATH", shown(vars.commander_path)),
        commander("DC_CONFIG_PATH", shown(vars.config_path)),
        commander(
            "DC_TODAYSDATE",
            vars.today.unwrap_or("1980-01-01").to_owned(),
        ),
        commander("CURRENTUSER", vars.user.unwrap_or("").to_owned()),
    ];
    for (name, value) in env {
        if name.is_empty() || (only_valid && !value.starts_with('/')) {
            continue;
        }
        list.push(SpecialDir {
            kind: SpecialKind::Environment,
            name: format!("${name}"),
            path: exclude_trailing_delimiter(&value),
        });
    }
    list.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    list
}

fn include_trailing_delimiter(path: &str) -> String {
    if path.ends_with('/') {
        path.to_owned()
    } else {
        format!("{path}/")
    }
}

/// Free Pascal's `ExtractRelativePath` on Unix: `dest` relative to the
/// directory part of `base`, with `../` for every directory of `base`
/// that `dest` does not share. Names compare with case.
pub fn extract_relative_path(base: &str, dest: &str) -> String {
    let dirs = |path: &str| -> Vec<String> {
        let dir = match path.rfind('/') {
            Some(at) => &path[..at],
            None => "",
        };
        dir.split('/')
            .filter(|d| !d.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let (source, target) = (dirs(base), dirs(dest));
    let common = source
        .iter()
        .zip(&target)
        .take_while(|(a, b)| a == b)
        .count();
    let mut out = "../".repeat(source.len() - common);
    for dir in &target[common..] {
        out.push_str(dir);
        out.push('/');
    }
    out.push_str(dest.rsplit('/').next().unwrap_or(dest));
    out
}

/// Upstream's "make relative" (`GetCorrectPathForHotDirFromHints`):
/// `path`, expanded, as `var` followed by the rest of the way from
/// `base`; `path` itself when that gives nothing.
pub fn make_relative(path: &str, var: &str, base: &str, vars: &PathVars) -> String {
    let working = include_trailing_delimiter(&expand_path(path, vars));
    let relative = extract_relative_path(
        &include_trailing_delimiter(&expand_path(base, vars)),
        &working,
    );
    if relative == working {
        return path.to_owned();
    }
    exclude_trailing_delimiter(&format!("{}{relative}", include_trailing_delimiter(var)))
}

/// Upstream `ExcludeBackPathDelimiter`, skipped for URLs (`://`); `/`
/// itself stays.
fn exclude_trailing_delimiter(path: &str) -> String {
    if path.contains("://") || path.len() <= 1 {
        return path.to_owned();
    }
    path.strip_suffix(['/', '\\']).unwrap_or(path).to_owned()
}

/// What [`expand_path`] substitutes.
pub struct PathVars<'a> {
    /// The home directory, for a leading `~`.
    pub home: Option<&'a Path>,
    /// `%COMMANDER_PATH%`: the program's directory.
    pub commander_path: Option<&'a Path>,
    /// `%DC_CONFIG_PATH%`: our configuration directory.
    pub config_path: Option<&'a Path>,
    /// `$DC_TODAYSDATE`, as `YYYY-MM-DD`.
    pub today: Option<&'a str>,
    /// `$CURRENTUSER`.
    pub user: Option<&'a str>,
    /// Environment variables, for `$NAME`.
    pub env: &'a dyn Fn(&str) -> Option<String>,
}

/// Expands a hotlist path as upstream `mbExpandFileName` does on Unix
/// (`doublecmd/src/udcutils.pas`, `ReplaceEnvVars`): `%COMMANDER_PATH%`
/// and `%DC_CONFIG_PATH%` (any case), `$DC_TODAYSDATE`, `$NAME` for
/// environment variables (the longest name that is set wins, as
/// upstream's substring replace finds it), and a leading `~`. URLs are
/// left alone.
pub fn expand_path(path: &str, vars: &PathVars) -> String {
    if path.find("://").is_some_and(|at| at > 1) {
        return path.to_owned();
    }
    let mut out = path.to_owned();
    for (var, value) in [
        ("%COMMANDER_PATH%", vars.commander_path),
        ("%DC_CONFIG_PATH%", vars.config_path),
    ] {
        if let Some(value) = value {
            out = replace_ignore_case(&out, var, &value.display().to_string());
        }
    }
    if out.contains('$') {
        out = expand_dollar(&out, vars);
    }
    if let Some(home) = vars.home
        && (out == "~" || out.starts_with("~/"))
    {
        out = format!("{}{}", home.display(), &out[1..]);
    }
    out
}

fn replace_ignore_case(text: &str, var: &str, value: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let needle = var.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut rest = 0;
    while let Some(at) = lower[rest..].find(&needle) {
        out.push_str(&text[rest..rest + at]);
        out.push_str(value.trim_end_matches('/'));
        rest += at + needle.len();
    }
    out.push_str(&text[rest..]);
    out
}

fn expand_dollar(text: &str, vars: &PathVars) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let ident_len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        let ident = &after[..ident_len];
        // The longest prefix of the name that has a value.
        let found = (1..=ident.len()).rev().find_map(|len| {
            let name = &ident[..len];
            // Upstream replaces its own variables before the environment.
            let dir = |p: Option<&Path>| {
                p.map(|p| p.display().to_string().trim_end_matches('/').to_owned())
            };
            let value = match name {
                "DC_TODAYSDATE" => vars.today.map(str::to_owned),
                "COMMANDER_PATH" => dir(vars.commander_path),
                "DC_CONFIG_PATH" => dir(vars.config_path),
                "CURRENTUSER" => vars.user.map(str::to_owned),
                _ => None,
            }
            .or_else(|| (vars.env)(name));
            value.map(|v| (len, v))
        });
        match found {
            Some((len, value)) => {
                out.push_str(&value);
                rest = &after[len..];
            }
            None => {
                out.push('$');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Where an item sits in the tree: the index in each menu down to it.
pub type ItemPath = Vec<usize>;

impl Hotlist {
    /// The item at `path`.
    pub fn get(&self, path: &[usize]) -> Option<&HotlistItem> {
        let (last, menus) = path.split_last()?;
        items_at(&self.items, menus)?.get(*last)
    }

    /// The item at `path`, mutable.
    pub fn get_mut(&mut self, path: &[usize]) -> Option<&mut HotlistItem> {
        let (last, menus) = path.split_last()?;
        items_at_mut(&mut self.items, menus)?.get_mut(*last)
    }

    /// The list holding the item at `path` (the top level for a one-step
    /// path).
    pub fn siblings_mut(&mut self, path: &[usize]) -> Option<&mut Vec<HotlistItem>> {
        let (_, menus) = path.split_last()?;
        items_at_mut(&mut self.items, menus)
    }

    /// Every item in menu order, depth first, with its path.
    pub fn flatten(&self) -> Vec<(ItemPath, &HotlistItem)> {
        fn walk<'a>(
            items: &'a [HotlistItem],
            prefix: &mut ItemPath,
            out: &mut Vec<(ItemPath, &'a HotlistItem)>,
        ) {
            for (index, item) in items.iter().enumerate() {
                prefix.push(index);
                out.push((prefix.clone(), item));
                if let HotlistItem::Menu { items, .. } = item {
                    walk(items, prefix, out);
                }
                prefix.pop();
            }
        }
        let mut out = Vec::new();
        walk(&self.items, &mut Vec::new(), &mut out);
        out
    }

    /// Whether a directory entry's expanded path is `dir` (upstream
    /// compares upper-cased expanded paths).
    pub fn contains_dir(&self, dir: &Path, vars: &PathVars) -> bool {
        let wanted = normalized(&dir.display().to_string());
        self.flatten().into_iter().any(|(_, item)| {
            matches!(item, HotlistItem::Dir(d)
                if normalized(&expand_path(&d.path, vars)) == wanted)
        })
    }

    /// Adds a directory entry named after its last component (upstream
    /// `AddThisSubmittedDirectory`), placed by [`Self::where_to_add`];
    /// returns where it went.
    pub fn add_dir(&mut self, dir: &Path, target: Option<&Path>, vars: &PathVars) -> ItemPath {
        let path = dir.display().to_string();
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        let item = HotlistItem::Dir(HotDir {
            name,
            path: self.path_to_save(false, &path, vars),
            target: target
                .map(|t| self.path_to_save(true, &t.display().to_string(), vars))
                .unwrap_or_default(),
            ..HotDir::default()
        });
        let at = match self.where_to_add {
            WhereToAdd::First => vec![0],
            WhereToAdd::Last => vec![self.items.len()],
            WhereToAdd::Smart => self.smart_position(dir, vars),
        };
        self.insert(&at, item);
        at
    }

    /// Upstream `GetHotDirFilenameToSave`: `path` expanded and, when the
    /// options ask for it for this kind of path, made relative to
    /// `%COMMANDER_PATH%` or [`Self::relative_to`].
    pub fn path_to_save(&self, target: bool, path: &str, vars: &PathVars) -> String {
        let expanded = expand_path(path, vars);
        let wanted = if target {
            self.relative_targets
        } else {
            self.relative_paths
        };
        let base = match self.filename_style {
            _ if !wanted => return exclude_trailing_delimiter(&expanded),
            FilenameStyle::Absolute => return exclude_trailing_delimiter(&expanded),
            FilenameStyle::RelativeToCommander => COMMANDER_PATH_VAR,
            FilenameStyle::RelativeTo => self.relative_to.as_str(),
        };
        // Upstream relativises the path without its trailing `/`, which
        // turns the base directory itself into `base/../name`; with the
        // `/` it becomes `base`.
        make_relative(&expanded, base, base, vars)
    }

    /// Upstream `ScanHotDirForFilenameAndPath` ("apply to all"): every
    /// directory entry's path and target rewritten by
    /// [`Self::path_to_save`].
    pub fn apply_path_style(&mut self, vars: &PathVars) {
        fn walk(list: &Hotlist, items: &mut [HotlistItem], vars: &PathVars) {
            for item in items {
                match item {
                    HotlistItem::Dir(d) => {
                        d.path = list.path_to_save(false, &d.path, vars);
                        if !d.target.is_empty() {
                            d.target = list.path_to_save(true, &d.target, vars);
                        }
                    }
                    HotlistItem::Menu { items, .. } => walk(list, items, vars),
                    _ => {}
                }
            }
        }
        let mut items = std::mem::take(&mut self.items);
        walk(self, &mut items, vars);
        self.items = items;
    }

    /// Inserts `item` so that it ends up at `at`.
    pub fn insert(&mut self, at: &[usize], item: HotlistItem) {
        let Some((index, menus)) = at.split_last() else {
            return;
        };
        if let Some(list) = items_at_mut(&mut self.items, menus) {
            let index = (*index).min(list.len());
            list.insert(index, item);
        }
    }

    /// Removes the item at `path`.
    pub fn remove(&mut self, path: &[usize]) -> Option<HotlistItem> {
        let (index, _) = path.split_last()?;
        let list = self.siblings_mut(path)?;
        (*index < list.len()).then(|| list.remove(*index))
    }

    /// Moves the item at `path` one step up or down in menu order and
    /// returns its new path: past a sibling, into a neighbouring sub-menu
    /// (its end going up, its start going down), or out of its menu at the
    /// menu's first or last place. `None` at the very top or bottom.
    pub fn move_item(&mut self, path: &[usize], up: bool) -> Option<ItemPath> {
        let (&index, menus) = path.split_last()?;
        let len = items_at(&self.items, menus)?.len();
        if index >= len {
            return None;
        }
        let neighbour = if up {
            index.checked_sub(1)
        } else {
            Some(index + 1).filter(|&i| i < len)
        };
        let target: ItemPath = match neighbour {
            Some(n) => {
                let mut sibling = menus.to_vec();
                sibling.push(n);
                match self.get(&sibling) {
                    Some(HotlistItem::Menu { items, .. }) => {
                        // Into the menu; going down, the item's own removal
                        // shifts the menu up by one.
                        let mut into = menus.to_vec();
                        if up {
                            into.push(n);
                            into.push(items.len());
                        } else {
                            into.push(n - 1);
                            into.push(0);
                        }
                        into
                    }
                    _ => sibling,
                }
            }
            None => {
                // Out of the enclosing menu, before or after it.
                let (&menu, outer) = menus.split_last()?;
                let mut out = outer.to_vec();
                out.push(if up { menu } else { menu + 1 });
                out
            }
        };
        let item = self.remove(path)?;
        self.insert(&target, item);
        Some(target)
    }

    /// Upstream `TryToGetCloserHotDir`: after an entry with the same
    /// directory; else next to the neighbour (in sorted order of paths)
    /// sharing the longer start with `dir`, before it when `dir` sorts
    /// first; else at the end.
    fn smart_position(&self, dir: &Path, vars: &PathVars) -> ItemPath {
        let wanted = normalized(&dir.display().to_string());
        let dirs: Vec<(ItemPath, String)> = self
            .flatten()
            .into_iter()
            .filter_map(|(path, item)| match item {
                HotlistItem::Dir(d) => Some((path, normalized(&expand_path(&d.path, vars)))),
                _ => None,
            })
            .collect();
        let after = |mut path: ItemPath| {
            *path.last_mut().expect("non-empty") += 1;
            path
        };
        if let Some((path, _)) = dirs.iter().find(|(_, p)| *p == wanted) {
            return after(path.clone());
        }
        let mut sorted: Vec<&(ItemPath, String)> = dirs.iter().collect();
        sorted.sort_by(|a, b| a.1.cmp(&b.1));
        let place = sorted.partition_point(|(_, p)| *p < wanted);
        let under = place.checked_sub(1).map(|i| sorted[i]);
        let over = sorted.get(place).copied();
        let common =
            |p: Option<&(ItemPath, String)>| p.map_or(0, |(_, p)| common_start(p, &wanted));
        let (lu, lo) = (common(under), common(over));
        let best = match (lu, lo) {
            (0, 0) => None,
            (u, o) if u > o => under,
            _ => over,
        };
        match best {
            Some((path, p)) if wanted < *p => path.clone(),
            Some((path, _)) => after(path.clone()),
            None => vec![self.items.len()],
        }
    }
}

fn items_at<'a>(items: &'a [HotlistItem], menus: &[usize]) -> Option<&'a [HotlistItem]> {
    let mut list = items;
    for &index in menus {
        match list.get(index)? {
            HotlistItem::Menu { items, .. } => list = items,
            _ => return None,
        }
    }
    Some(list)
}

fn items_at_mut<'a>(
    items: &'a mut Vec<HotlistItem>,
    menus: &[usize],
) -> Option<&'a mut Vec<HotlistItem>> {
    let mut list = items;
    for &index in menus {
        match list.get_mut(index)? {
            HotlistItem::Menu { items, .. } => list = items,
            _ => return None,
        }
    }
    Some(list)
}

/// Lower case with one trailing `/`, as upstream compares
/// (`UTF8LowerCase(IncludeTrailingPathDelimiter(…))`).
fn normalized(path: &str) -> String {
    let mut p = path.to_lowercase();
    if !p.ends_with('/') {
        p.push('/');
    }
    p
}

/// Upstream `GetNumberOfIdenticalStartChars` (which never counts the last
/// character of either string).
fn common_start(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let limit = a.len().min(b.len()).saturating_sub(1);
    a.iter()
        .zip(&b)
        .take(limit)
        .take_while(|(x, y)| x == y)
        .count()
}

/// The menu caption with upstream's path suffix when
/// [`Hotlist::show_path`] is on (`GetMenuCaptionAccordingToOptions`).
pub fn caption_with_path(name: &str, path: &str) -> String {
    let path = if path.chars().count() < 100 {
        path.to_owned()
    } else {
        let tail: String = {
            let chars: Vec<char> = path.chars().collect();
            chars[chars.len() - 100..].iter().collect()
        };
        format!("...{tail}")
    };
    let slash = if path.ends_with('/') { "" } else { "/" };
    format!("{name} - [{path}{slash}]")
}

/// A path as a `PathBuf` after expansion; relative results stay relative.
pub fn expanded(path: &str, vars: &PathVars) -> PathBuf {
    PathBuf::from(expand_path(path, vars))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn up(name: &str, path: &str) -> UpstreamHotDir {
        UpstreamHotDir {
            name: name.into(),
            path: path.into(),
            ..Default::default()
        }
    }

    fn dir(name: &str, path: &str) -> HotlistItem {
        HotlistItem::Dir(HotDir {
            name: name.into(),
            path: path.into(),
            ..Default::default()
        })
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn vars<'a>(env: &'a dyn Fn(&str) -> Option<String>) -> PathVars<'a> {
        PathVars {
            home: Some(Path::new("/home/u")),
            commander_path: Some(Path::new("/opt/dc")),
            config_path: Some(Path::new("/cfg/dblcmdr/")),
            today: Some("2026-12-10"),
            user: Some("u"),
            env,
        }
    }

    #[test]
    fn upstream_flat_list_becomes_a_tree() {
        let items = from_upstream([
            up("Home", "/home/u/"),
            up("-", ""),
            up("-Work", ""),
            up("Src", "/src"),
            up("-Deep", ""),
            up("Etc", "/etc"),
            up("--", ""),
            up("--", ""),
            up("Run", "cm_Search"),
            up("Root", "/"),
        ]);
        assert_eq!(
            items,
            vec![
                dir("Home", "/home/u"),
                HotlistItem::Separator,
                HotlistItem::Menu {
                    name: "Work".into(),
                    items: vec![
                        dir("Src", "/src"),
                        HotlistItem::Menu {
                            name: "Deep".into(),
                            items: vec![dir("Etc", "/etc")],
                        },
                    ],
                },
                HotlistItem::Command {
                    name: "Run".into(),
                    command: "cm_Search".into(),
                },
                dir("Root", "/"),
            ]
        );
    }

    #[test]
    fn stray_menu_ends_are_dropped_and_open_menus_closed() {
        let items = from_upstream([up("--", ""), up("-Open", ""), up("A", "/a")]);
        assert_eq!(
            items,
            vec![HotlistItem::Menu {
                name: "Open".into(),
                items: vec![dir("A", "/a")],
            }]
        );
    }

    #[test]
    fn sorts_targets_and_commands_case_are_kept() {
        let items = from_upstream([
            UpstreamHotDir {
                name: "T".into(),
                path: "/a/".into(),
                target: "/b/".into(),
                path_sort: 2,
                target_sort: 7,
            },
            up("Cmd", "CM_Foo x"),
            up("Url", "sftp://host/dir/"),
        ]);
        assert_eq!(
            items[0],
            HotlistItem::Dir(HotDir {
                name: "T".into(),
                path: "/a".into(),
                target: "/b".into(),
                path_sort: HotSort::NameDescending,
                target_sort: HotSort::DateDescending,
            })
        );
        assert!(matches!(&items[1], HotlistItem::Command { command, .. } if command == "CM_Foo x"));
        assert_eq!(items[2], dir("Url", "sftp://host/dir/"));
    }

    #[test]
    fn paths_expand_like_upstream() {
        let env = |name: &str| match name {
            "HOME" => Some("/home/u".to_owned()),
            "XDG_DATA" => Some("/data".to_owned()),
            _ => None,
        };
        let v = vars(&env);
        assert_eq!(expand_path("~/doc", &v), "/home/u/doc");
        assert_eq!(expand_path("~", &v), "/home/u");
        assert_eq!(expand_path("~user", &v), "~user");
        assert_eq!(expand_path("$HOME/x", &v), "/home/u/x");
        // Upstream's substring replace: `$HOMEx` is `$HOME` + `x`.
        assert_eq!(expand_path("$HOMEx", &v), "/home/ux");
        assert_eq!(expand_path("$XDG_DATA/a", &v), "/data/a");
        assert_eq!(expand_path("$NOPE/a", &v), "$NOPE/a");
        assert_eq!(
            expand_path("%commander_path%/plugins", &v),
            "/opt/dc/plugins"
        );
        assert_eq!(expand_path("%DC_CONFIG_PATH%/x", &v), "/cfg/dblcmdr/x");
        assert_eq!(expand_path("/log/$DC_TODAYSDATE", &v), "/log/2026-12-10");
        assert_eq!(expand_path("sftp://h/$HOME", &v), "sftp://h/$HOME");
    }

    #[test]
    fn smart_add_goes_next_to_the_closest_path() {
        let env = no_env;
        let v = vars(&env);
        let mut list = Hotlist {
            items: vec![
                dir("etc", "/etc"),
                HotlistItem::Menu {
                    name: "Src".into(),
                    items: vec![dir("a", "/src/a"), dir("c", "/src/c")],
                },
                dir("usr", "/usr"),
            ],
            ..Default::default()
        };
        // Between /src/a and /src/c; both share "/src/"; the one above wins
        // only when longer, so it goes before /src/c.
        assert_eq!(list.add_dir(Path::new("/src/b"), None, &v), vec![1, 1]);
        // Same path as an entry: right after it.
        assert_eq!(list.add_dir(Path::new("/usr"), None, &v), vec![3]);
        // Closest is /usr (shares "/u"): sorts after it.
        assert_eq!(list.add_dir(Path::new("/uz"), None, &v), vec![4]);
        let names: Vec<_> = list
            .flatten()
            .into_iter()
            .filter_map(|(_, i)| match i {
                HotlistItem::Dir(d) => Some(d.path.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            names,
            ["/etc", "/src/a", "/src/b", "/src/c", "/usr", "/usr", "/uz"]
        );
    }

    #[test]
    fn add_first_last_and_target() {
        let env = no_env;
        let v = vars(&env);
        let mut list = Hotlist {
            items: vec![dir("a", "/a")],
            where_to_add: WhereToAdd::First,
            ..Default::default()
        };
        assert_eq!(
            list.add_dir(Path::new("/z/y"), Some(Path::new("/t")), &v),
            vec![0]
        );
        assert_eq!(
            list.items[0],
            HotlistItem::Dir(HotDir {
                name: "y".into(),
                path: "/z/y".into(),
                target: "/t".into(),
                ..Default::default()
            })
        );
        list.where_to_add = WhereToAdd::Last;
        assert_eq!(list.add_dir(Path::new("/"), None, &v), vec![2]);
        assert!(matches!(&list.items[2], HotlistItem::Dir(d) if d.name == "/"));
        assert!(list.contains_dir(Path::new("/Z/Y/"), &v));
        assert!(!list.contains_dir(Path::new("/q"), &v));
    }

    #[test]
    fn tree_edits() {
        let mut list = Hotlist {
            items: vec![HotlistItem::Menu {
                name: "M".into(),
                items: vec![dir("a", "/a")],
            }],
            ..Default::default()
        };
        list.insert(&[0, 1], dir("b", "/b"));
        assert_eq!(list.get(&[0, 1]), Some(&dir("b", "/b")));
        assert_eq!(list.remove(&[0, 0]), Some(dir("a", "/a")));
        assert_eq!(list.get(&[0, 0]), Some(&dir("b", "/b")));
        assert_eq!(list.get(&[0, 0, 0]), None);
        assert_eq!(list.remove(&[5]), None);
    }

    #[test]
    fn moves_go_through_menus() {
        let mut list = Hotlist {
            items: vec![
                dir("a", "/a"),
                HotlistItem::Menu {
                    name: "M".into(),
                    items: vec![dir("m", "/m")],
                },
                dir("b", "/b"),
            ],
            ..Default::default()
        };
        // Down from the top: into M at its start.
        assert_eq!(list.move_item(&[0], false), Some(vec![0, 0]));
        assert_eq!(list.get(&[0, 0]), Some(&dir("a", "/a")));
        // Up at the menu's start: out, before M.
        assert_eq!(list.move_item(&[0, 0], true), Some(vec![0]));
        assert_eq!(list.move_item(&[0], true), None);
        // b up: into M at its end.
        assert_eq!(list.move_item(&[2], true), Some(vec![1, 1]));
        assert_eq!(list.get(&[1, 1]), Some(&dir("b", "/b")));
        // Down at the menu's end: out, after M.
        assert_eq!(list.move_item(&[1, 1], false), Some(vec![2]));
        assert_eq!(list.move_item(&[2], false), None);
        // Plain swap.
        list.items.push(dir("c", "/c"));
        assert_eq!(list.move_item(&[2], false), Some(vec![3]));
        assert_eq!(list.get(&[3]), Some(&dir("b", "/b")));
    }

    #[test]
    fn captions_with_path() {
        assert_eq!(caption_with_path("Home", "/home/u"), "Home - [/home/u/]");
        let long = format!("/{}", "x".repeat(120));
        let caption = caption_with_path("L", &long);
        assert!(caption.starts_with("L - [...xxx"), "{caption}");
        assert_eq!(caption.chars().count(), "L - [...".len() + 100 + 2);
    }

    #[test]
    fn toml_round_trip() {
        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct Wrap {
            hotlist: Hotlist,
        }
        let w = Wrap {
            hotlist: Hotlist {
                add_target: true,
                show_path: false,
                where_to_add: WhereToAdd::Last,
                items: from_upstream([
                    UpstreamHotDir {
                        name: "T".into(),
                        path: "/a".into(),
                        target: "/b".into(),
                        path_sort: 3,
                        target_sort: 0,
                    },
                    up("-", ""),
                    up("-Sub", ""),
                    up("x", "/x"),
                    up("c", "cm_Search"),
                ]),
                filename_style: FilenameStyle::RelativeTo,
                relative_targets: true,
                ..Hotlist::default()
            },
        };
        let text = toml::to_string_pretty(&w).unwrap();
        let back: Wrap = toml::from_str(&text).unwrap();
        assert_eq!(back, w, "{text}");
    }

    #[test]
    fn relative_path_follows_free_pascal() {
        // Inside, beside and above the base; the base itself.
        assert_eq!(extract_relative_path("/opt/dc/", "/opt/dc/x/y/"), "x/y/");
        assert_eq!(
            extract_relative_path("/opt/dc/", "/opt/other/"),
            "../other/"
        );
        assert_eq!(
            extract_relative_path("/opt/dc/", "/home/u/"),
            "../../home/u/"
        );
        assert_eq!(extract_relative_path("/opt/dc/", "/opt/dc/"), "");
        // Only the directory part of the base counts; case matters.
        assert_eq!(extract_relative_path("/opt/dc/file", "/opt/dc/a"), "a");
        assert_eq!(extract_relative_path("/opt/DC/", "/opt/dc/a/"), "../dc/a/");
    }

    #[test]
    fn make_relative_writes_the_variable() {
        let env = |name: &str| (name == "DATA").then(|| "/srv/data".to_owned());
        let v = vars(&env);
        assert_eq!(
            make_relative("/srv/data/www", "$DATA", "/srv/data", &v),
            "$DATA/www"
        );
        // The path may hold variables itself.
        assert_eq!(
            make_relative("~/src", "%COMMANDER_PATH%", "%COMMANDER_PATH%", &v),
            "%COMMANDER_PATH%/../../home/u/src"
        );
        assert_eq!(
            make_relative("/srv/data", "$DATA", "/srv/data", &v),
            "$DATA"
        );
    }

    #[test]
    fn added_paths_follow_the_filename_style() {
        let v = vars(&no_env);
        let mut list = Hotlist {
            filename_style: FilenameStyle::RelativeToCommander,
            relative_paths: true,
            ..Hotlist::default()
        };
        assert_eq!(
            list.path_to_save(false, "/opt/dc/plugins/", &v),
            "%COMMANDER_PATH%/plugins"
        );
        // Targets are not asked for: expanded, absolute.
        assert_eq!(list.path_to_save(true, "~/x", &v), "/home/u/x");
        list.filename_style = FilenameStyle::RelativeTo;
        list.relative_to = "~".into();
        assert_eq!(list.path_to_save(false, "/home/u/a/b", &v), "~/a/b");
        list.filename_style = FilenameStyle::Absolute;
        assert_eq!(
            list.path_to_save(false, "$DC_CONFIG_PATH/x", &v),
            "/cfg/dblcmdr/x"
        );

        list.filename_style = FilenameStyle::RelativeTo;
        list.relative_targets = true;
        list.items = vec![HotlistItem::Menu {
            name: "m".into(),
            items: vec![HotlistItem::Dir(HotDir {
                name: "a".into(),
                path: "/home/u/a".into(),
                target: "/home/u/b".into(),
                ..HotDir::default()
            })],
        }];
        list.apply_path_style(&v);
        let Some(HotlistItem::Dir(d)) = list.get(&[0, 0]) else {
            panic!("entry expected");
        };
        assert_eq!((d.path.as_str(), d.target.as_str()), ("~/a", "~/b"));
    }

    #[test]
    fn own_variables_expand_before_the_environment() {
        let env = |name: &str| (name == "COMMANDER_PATH").then(|| "/env".to_owned());
        let v = vars(&env);
        assert_eq!(expand_path("$COMMANDER_PATH/x", &v), "/opt/dc/x");
        assert_eq!(expand_path("$DC_CONFIG_PATH", &v), "/cfg/dblcmdr");
        assert_eq!(expand_path("/home/$CURRENTUSER", &v), "/home/u");
    }

    #[test]
    fn special_dirs_are_grouped_and_sorted() {
        let v = vars(&no_env);
        let env = [
            ("ZED", "/z/"),
            ("alpha", "/a"),
            ("LANG", "C.UTF-8"),
            ("", "/nameless"),
        ]
        .map(|(n, p)| (n.to_owned(), p.to_owned()));
        let names = |only_valid| -> Vec<String> {
            special_dirs(&v, env.clone(), only_valid)
                .into_iter()
                .map(|d| d.name)
                .collect()
        };
        assert_eq!(
            names(true),
            [
                "$COMMANDER_PATH",
                "$CURRENTUSER",
                "$DC_CONFIG_PATH",
                "$DC_TODAYSDATE",
                "$alpha",
                "$ZED"
            ]
        );
        assert!(names(false).contains(&"$LANG".to_owned()));
        let dirs = special_dirs(&v, env.clone(), true);
        assert_eq!(dirs[5].path, "/z");
        let shown: Vec<&str> = dirs
            .iter()
            .filter(|d| d.in_menus())
            .map(|d| d.name.as_str())
            .collect();
        assert_eq!(
            shown,
            ["$COMMANDER_PATH", "$DC_CONFIG_PATH", "$alpha", "$ZED"]
        );
    }

    #[test]
    fn hotlist_file_round_trips_through_upstream_markers() {
        let items = vec![
            HotlistItem::Dir(HotDir {
                name: "A & \"B\"".into(),
                path: "/a<b>".into(),
                target: "/t".into(),
                path_sort: HotSort::SizeDescending,
                target_sort: HotSort::Keep,
            }),
            HotlistItem::Separator,
            HotlistItem::Menu {
                name: "m".into(),
                items: vec![
                    HotlistItem::Command {
                        name: "Find".into(),
                        command: "cm_Search".into(),
                    },
                    HotlistItem::Menu {
                        name: "inner".into(),
                        items: vec![dir("x", "/x")],
                    },
                ],
            },
        ];
        let flat: Vec<String> = to_upstream(&items).into_iter().map(|e| e.name).collect();
        assert_eq!(
            flat,
            ["A & \"B\"", "-", "-m", "Find", "-inner", "x", "--", "--"]
        );
        assert_eq!(from_upstream(to_upstream(&items)), items);
        let xml = to_hotlist_file(&items);
        assert!(xml.contains(
            r#"<HotDir Name="A &amp; &quot;B&quot;" Path="/a&lt;b&gt;" Target="/t" PathSort="5"/>"#
        ));
        assert!(xml.contains(r#"<HotDir Name="--" Path=""/>"#));
    }
}
