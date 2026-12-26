// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Reading a Double Commander configuration (read-only): `doublecmd.xml`
//! (`doublecmd/src/uglobs.pas`, `LoadXmlConfig`), the shortcut file
//! (`doublecmd/src/uhotkeymanager.pas`) and `colors.json`
//! (`doublecmd/src/uColorExt.pas`). Upstream files are never written.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use dc_core::options::{DirExists, DuplicateRename, FileExists, PropertyErrors, Symlinks};
use roxmltree::{Document, Node};
use serde::Deserialize;

use crate::{
    Histories, SearchHistory,
    color::Color,
    settings::{
        Align, Column, ColumnSet, ConfigError, Confirmations, ExternalTool, FileColor,
        FileOperations, Font, Fonts, Hotkey, ProgressKind, Settings, Terminal, TerminalCommand,
    },
};

/// The result of an import.
#[derive(Clone, Debug, Default)]
pub struct Imported {
    /// The settings, upstream values where present, our defaults elsewhere.
    pub settings: Settings,
    /// What was typed there (`history.xml`).
    pub histories: Histories,
    /// What could not be taken over, for the user to see.
    pub warnings: Vec<String>,
}

fn read(path: &Path) -> Result<Option<String>, ConfigError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(ConfigError::Io {
            path: path.to_owned(),
            source,
        }),
    }
}

fn parse_err(path: &Path, err: impl std::fmt::Display) -> ConfigError {
    ConfigError::Parse {
        path: path.to_owned(),
        message: err.to_string(),
    }
}

/// The lists of `history.xml` that we keep too.
fn histories(xml: &str) -> Result<Histories, roxmltree::Error> {
    let doc = Document::parse(xml)?;
    let list = |name: &str| -> Vec<String> {
        let Some(node) = child(doc.root_element(), "History").and_then(|n| child(n, name)) else {
            return Vec::new();
        };
        node.children()
            .filter(|n| n.has_tag_name("Item"))
            // Older versions have the text inside.
            .filter_map(|n| n.attribute("Value").or_else(|| n.text()))
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let masks = list("FileMask");
    Ok(Histories {
        folders: list("Navigation"),
        commands: list("CommandLine"),
        search: SearchHistory {
            start: list("SearchTextPath"),
            masks: masks.clone(),
            exclude_files: list("SearchExcludeFiles"),
            exclude_dirs: list("SearchExcludeDirectories"),
            text: list("SearchText"),
            replace: list("ReplaceText"),
        },
        masks,
    })
}

/// Imports the Double Commander configuration in `dir` (the directory
/// holding `doublecmd.xml`). `doublecmd.xml` must exist; the shortcut file
/// and `colors.json` are taken when present.
pub fn import_doublecmd(dir: &Path) -> Result<Imported, ConfigError> {
    let xml_path = dir.join("doublecmd.xml");
    let Some(xml) = read(&xml_path)? else {
        return Err(ConfigError::Io {
            path: xml_path,
            source: io::ErrorKind::NotFound.into(),
        });
    };
    let doc = Document::parse(&xml).map_err(|e| parse_err(&xml_path, e))?;
    let root = doc.root_element();
    let mut out = Imported::default();
    let version: u32 = root
        .attribute("ConfigVersion")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    if let Some(node) = child(root, "FileOperations") {
        out.settings.file_operations = file_operations(node, version, &mut out.warnings);
    }
    if let Some(node) = child(root, "Log") {
        out.settings.log = log(node);
    }
    if let Some(node) = child(root, "ColumnsSets") {
        out.settings.column_sets = column_sets(node);
    }
    brief_view(root, version, &mut out.settings.brief_view);
    if let Some(node) = child(root, "Tabs") {
        out.settings.folder_tabs = crate::tabs::FolderTabs::from_upstream(
            get_int(node, "Options"),
            get_int(node, "CharacterLimit"),
            get_int(node, "ActionOnDoubleClick"),
        );
    }
    if let Some(node) = child(root, "QuickSearch") {
        let q = &mut out.settings.quick_search;
        get_bool(node, "MatchBeginning", &mut q.match_beginning);
        get_bool(node, "MatchEnding", &mut q.match_ending);
        if let Some(case) = get_int(node, "Case") {
            q.case_sensitive = case == 0;
        }
        q.items = match get_int(node, "Items") {
            Some(0) => crate::QuickItems::Files,
            Some(1) => crate::QuickItems::Folders,
            _ => crate::QuickItems::Both,
        };
    }
    if let Some(node) = child(root, "QuickFilter") {
        get_bool(
            node,
            "AutoHide",
            &mut out.settings.quick_search.filter_auto_hide,
        );
    }
    if let Some(node) = child(root, "AutoRefresh") {
        out.settings.auto_refresh =
            crate::AutoRefresh::from_upstream(get_int(node, "Options"), text(node, "ExcludeDirs"));
    }
    if let Some(node) = child(root, "IgnoreList") {
        ignore_list(node, dir, &mut out);
    }
    if let Some(node) = child(root, "Thumbnails") {
        let t = &mut out.settings.thumbnails;
        if let Some(save) = node.attribute("Save") {
            t.save = save.eq_ignore_ascii_case("true");
        }
        let size = |name| get_int(node, name).and_then(|n| u32::try_from(n).ok());
        t.width = size("Width").unwrap_or(t.width);
        t.height = size("Height").unwrap_or(t.height);
    }

    let save_attr = |path: &[&str], value: &mut bool| {
        let node = path.iter().try_fold(root, |node, name| child(node, name));
        if let Some(save) = node.and_then(|n| n.attribute("Save")) {
            *value = save.eq_ignore_ascii_case("true");
        }
    };
    let session = &mut out.settings.session;
    save_attr(&["Configuration", "FolderTabs"], &mut session.tabs);
    save_attr(&["MainWindow", "Position"], &mut session.window);
    save_attr(&["History", "DirHistory"], &mut session.history);
    save_attr(&["History", "CmdLineHistory"], &mut session.commands);
    save_attr(&["History", "FileMaskHistory"], &mut session.masks);
    save_attr(&["History", "SearchReplaceHistory"], &mut session.search);
    let history = dir.join("history.xml");
    match read(&history)
        .map(|xml| xml.map(|xml| histories(&xml).map_err(|e| parse_err(&history, e))))
    {
        Ok(Some(Ok(found))) => out.histories = found,
        Ok(None) => {}
        Ok(Some(Err(err))) | Err(err) => out.warnings.push(err.to_string()),
    }
    if let Some(node) = child(root, "Behaviours") {
        get_bool(node, "GoToRoot", &mut out.settings.misc.go_to_root);
        if let Some(list) = text(node, "DriveBlackList") {
            out.settings.behavior.hidden_drives = list.trim().to_owned();
        }
        get_bool(
            node,
            "ShowCurDirTitleBar",
            &mut out.settings.misc.path_in_title,
        );
    }
    files_view(root, &mut out.settings.files_view);
    if let Some(file) = child(root, "Language").and_then(|node| child(node, "POFileName"))
        && let Some(code) = language_code(file.text().unwrap_or_default().trim())
    {
        out.settings.language = code.to_owned();
    }
    if let Some(node) = child(root, "ToolTips") {
        get_bool(node, "ShowToolTipMode", &mut out.settings.tooltips.files);
    }
    if let Some(node) = child(root, "Layout") {
        let l = &mut out.settings.layout;
        get_bool(node, "HorizontalFilePanels", &mut l.horizontal_panels);
        get_bool(node, "SeparateTree", &mut l.folder_tree);
        get_bool(node, "MainMenu", &mut l.main_menu);
        get_bool(node, "DriveBar1", &mut l.drive_bar);
        get_bool(node, "DriveBar2", &mut l.two_drive_bars);
        if version < 3 {
            get_bool(node, "DriveMenuButton", &mut l.drive_button);
        } else if let Some(enabled) =
            child(node, "DrivesListButton").and_then(|n| n.attribute("Enabled"))
        {
            l.drive_button = enabled.eq_ignore_ascii_case("true");
        }
        get_bool(node, "DriveFreeSpace", &mut l.free_space);
        get_bool(node, "ShortFormatDriveInfo", &mut l.short_free_space);
        get_bool(node, "DriveIndicator", &mut l.free_space_bar);
        get_bool(node, "DirectoryTabs", &mut l.tabs);
        get_bool(node, "CurrentDirectory", &mut l.path_bar);
        get_bool(node, "TabHeader", &mut l.column_header);
        get_bool(node, "StatusBar", &mut l.status_bar);
        get_bool(node, "CmdLine", &mut l.command_line);
        get_bool(node, "KeyButtons", &mut l.function_keys);
        get_bool(
            node,
            "PanelOfOperationsInBackground",
            &mut l.operations_panel,
        );
    }
    if let Some(node) = child(root, "Layout").and_then(|n| child(n, "ButtonBar")) {
        let t = &mut out.settings.toolbar;
        if let Some(enabled) = node.attribute("Enabled") {
            t.enabled = enabled.eq_ignore_ascii_case("true");
        }
        get_bool(node, "FlatIcons", &mut t.flat);
        get_bool(node, "ShowCaptions", &mut t.show_captions);
        get_bool(node, "ReportErrorWithCommands", &mut t.report_errors);
        let size = |name| get_int(node, name).and_then(|n| u32::try_from(n).ok());
        if let Some(n) = size("ButtonHeight") {
            t.button_size = n;
        }
        // `SmallIconSize` up to config version 1.
        if let Some(n) = size(if version <= 1 {
            "SmallIconSize"
        } else {
            "IconSize"
        }) {
            t.icon_size = n;
        }
    }
    // Upstream creates its default bar only when the node is missing; an
    // empty `Row` is an empty bar.
    if let Some(row) = child(root, "Toolbars")
        .and_then(|n| child(n, "MainToolbar"))
        .and_then(|n| child(n, "Row"))
    {
        out.settings.toolbar.items = tool_items(row);
    }

    // Not worth failing for; it may also be in an old character set.
    if let Ok(bytes) = fs::read(dir.join("wfx.ini")) {
        let text = String::from_utf8_lossy(&bytes);
        let (sites, warnings) = crate::network::import_wfx_ini(&text);
        out.settings.network.sites = sites;
        out.warnings.extend(warnings);
    }

    if let Some(node) = child(root, "SearchTemplates") {
        out.settings.search_templates = search_templates(node, &mut out.warnings);
    }
    if let Some(node) = child(root, "FileOperations").and_then(|n| child(n, "MultiRename")) {
        multi_rename_options(node, &mut out.settings.multi_rename);
    }
    if let Some(tools) = child(root, "Tools") {
        let s = &mut out.settings;
        for (name, tool) in [
            ("Viewer", &mut s.viewer),
            ("Editor", &mut s.editor),
            ("Differ", &mut s.differ),
        ] {
            if let Some(node) = child(tools, name) {
                external_tool(node, tool);
            }
        }
    }
    if let Some(node) = child(root, "Behaviours") {
        out.settings.terminal = terminal(node);
    }
    if let Some(node) = child(root, "Fonts") {
        fonts(node, version, &mut out.settings.fonts);
    }
    if let Some(node) = child(root, "Plugins") {
        let mut paths = PluginPaths {
            program_dir: crate::plugins::doublecmd_program_dir(),
            unresolved: false,
        };
        if let Some(node) = child(node, "WcxPlugins") {
            out.settings.plugins.archives = archive_plugins(node, &mut paths);
        }
        if let Some(node) = child(node, "WfxPlugins") {
            out.settings.plugins.file_systems = file_system_plugins(node, &mut paths);
        }
        if let Some(node) = child(node, "WdxPlugins") {
            out.settings.plugins.content = content_plugins(node, &mut paths);
        }
        if let Some(node) = child(node, "DsxPlugins") {
            out.settings.plugins.search = search_plugins(node, &mut paths);
        }
        if paths.unresolved {
            out.warnings.push(
                "Plugins: Double Commander's program directory was not found, \
                 so plugins that came with it will not load"
                    .into(),
            );
        }
    }
    if let Some(node) = child(root, "MultiRenamePresets") {
        multi_rename_presets(node, &mut out.settings.multi_rename);
    }

    if let Some(node) = child(root, "FavoriteTabsOptions") {
        let f = &mut out.settings.favorite_tabs;
        get_bool(
            node,
            "FavoriteTabsUseRestoreExtraOptions",
            &mut f.use_restore_options,
        );
        get_bool(node, "GotoConfigAftSav", &mut f.config_after_save);
        get_bool(node, "GotoConfigAftReSav", &mut f.config_after_resave);
        get_bool(node, "DfltSaveDirHistory", &mut f.default_save_history);
        if let Some(n) = get_int(node, "WhereToAdd") {
            f.where_to_add = crate::tabs::FavoriteWhere::from_upstream(n);
        }
        let target = |name| get_int(node, name).and_then(crate::tabs::TabsTarget::from_upstream);
        if let Some(t) = target("DfltLeftGoTo") {
            f.default_left_to = t;
        }
        if let Some(t) = target("DfltRightGoTo") {
            f.default_right_to = t;
        }
        if let Some(t) = target("DfltKeep") {
            f.default_keep = t;
        }
        if let Some(id) = text(node, "FavTabsLastUniqueID") {
            f.last_loaded = id.to_owned();
        }
    }
    let fav_path = dir.join("favoritetabs.xml");
    if let Some(text) = read(&fav_path)? {
        let doc = Document::parse(&text).map_err(|e| parse_err(&fav_path, e))?;
        out.settings.favorite_tabs.items = favorite_tabs(doc.root_element());
    }

    if let Some(node) = child(root, "Miscellaneous") {
        let h = &mut out.settings.hotlist;
        get_bool(node, "HotDirAddTargetOrNot", &mut h.add_target);
        get_bool(node, "ShowPathInPopup", &mut h.show_path);
        if let Some(n) = get_int(node, "WhereToAddNewHotDir").and_then(|n| u32::try_from(n).ok()) {
            h.where_to_add = crate::hotlist::WhereToAdd::from_upstream(n);
        }
        get_bool(node, "ShowOnlyValidEnv", &mut h.show_only_valid_env);
        if let Some(n) = get_int(node, "FilenameStyle").and_then(|n| u32::try_from(n).ok()) {
            h.filename_style = crate::hotlist::FilenameStyle::from_upstream(n);
        }
        if let Some(base) = text(node, "PathToBeRelativeTo") {
            h.relative_to = base.to_owned();
        }
        // A Pascal set: bit 0 `hdpmSource`, bit 1 `hdpmTarget`.
        if let Some(bits) = get_int(node, "PathModifierElements") {
            h.relative_paths = bits & 1 != 0;
            h.relative_targets = bits & 2 != 0;
        }
    }
    // Since config version 16 the hotlist lives in `localconfig.xml`
    // (`LoadLocalConfig`); older configs keep it in `doublecmd.xml`.
    let local_path = dir.join("localconfig.xml");
    let local_text = read(&local_path)?;
    let local_doc = match &local_text {
        Some(text) => Some(Document::parse(text).map_err(|e| parse_err(&local_path, e))?),
        None => None,
    };
    if let Some(node) = local_doc
        .as_ref()
        .and_then(|d| child(d.root_element(), "DirectoryHotList"))
        .or_else(|| child(root, "DirectoryHotList"))
    {
        out.settings.hotlist.items = hotlist(node);
    }

    let shortcut_name = child(root, "NameShortcutFile")
        .and_then(|n| n.text())
        .filter(|t| !t.is_empty())
        .unwrap_or("shortcuts.scf");
    let scf_path = dir.join(shortcut_name);
    match read(&scf_path)? {
        Some(text) => {
            let doc = Document::parse(&text).map_err(|e| parse_err(&scf_path, e))?;
            out.settings.hotkeys = hotkeys(doc.root_element());
        }
        None => out.warnings.push(format!(
            "{}: not found, default keys kept",
            scf_path.display()
        )),
    }

    let types_path = dir.join("extassoc.xml");
    if let Some(text) = read(&types_path)? {
        match Document::parse(&text) {
            Ok(doc) => out.settings.file_types = file_types(doc.root_element()),
            Err(e) => out.warnings.push(format!(
                "{}: file associations not read: {e}",
                types_path.display()
            )),
        }
    }

    let colors_path = dir.join("colors.json");
    if let Some(text) = read(&colors_path)? {
        match json5::from_str::<ColorsFile>(&text) {
            Ok(colors) => {
                out.settings.panel_colors = panel_colors(root, &colors.styles);
                out.settings.file_colors = file_colors(colors);
            }
            Err(e) => out.warnings.push(format!(
                "{}: file colours not read: {e}",
                colors_path.display()
            )),
        }
    }
    Ok(out)
}

/// Where Double Commander keeps its configuration for this user
/// (`gpCfgDir` when not portable).
pub fn doublecmd_config_dir() -> Option<PathBuf> {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("doublecmd"))
    } else if cfg!(target_os = "macos") {
        home().map(|h| h.join("Library/Preferences/doublecmd"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| home().map(|h| h.join(".config")))
            .map(|d| d.join("doublecmd"))
    }
}

// --- XML helpers ------------------------------------------------------------

/// Upstream `GetExtTool` (`doublecmd/src/uglobs.pas`, `LoadXmlConfig`).
fn external_tool(node: Node, tool: &mut ExternalTool) {
    tool.enabled = node
        .attribute("Enabled")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"));
    tool.path = text(node, "Path").unwrap_or("").to_owned();
    tool.parameters = text(node, "Parameters").unwrap_or("").to_owned();
    get_bool(node, "RunInTerminal", &mut tool.run_in_terminal);
    get_bool(node, "KeepTerminalOpen", &mut tool.keep_terminal_open);
}

/// Upstream's default terminal commands of every system
/// (`doublecmd/src/platform/uOSUtils.pas`, `RunTermCmd` … for Unix, macOS,
/// Haiku and Windows) as (just run, run and close, run and stay open).
/// A command equal to one of these was never chosen by the user: it imports
/// as empty, so the terminal found on this system is used (an `xterm` may
/// not be installed, and macOS's `terminal.sh` is not ours).
const DEFAULT_TERMINALS: [[(&str, &str); 3]; 4] = [
    [
        ("xterm", ""),
        ("xterm", "-e sh -c '{command}'"),
        (
            "xterm",
            "-e sh -c '\"{command}\"; echo -n Press ENTER to exit... ; read a'",
        ),
    ],
    [
        ("/Applications/Utilities/Terminal.app", "%d0"),
        ("", ""),
        ("%COMMANDER_PATH%/scripts/terminal.sh", "'{command}'"),
    ],
    [("Terminal", "-w %D"), ("", ""), ("", "")],
    [
        ("cmd.exe", ""),
        ("cmd.exe", "/C {command}"),
        ("cmd.exe", "/K {command}"),
    ],
];

/// The terminal commands of the `Behaviours` node (upstream
/// `JustRunTerminal` …, `doublecmd/src/uglobs.pas`, `LoadXmlConfig`). A
/// missing value is upstream's default, and a default imports as empty
/// ([`DEFAULT_TERMINALS`]).
fn terminal(node: Node) -> Terminal {
    let names = [
        ("JustRunTerminal", "JustRunTermParams"),
        ("RunInTerminalCloseCmd", "RunInTerminalCloseParams"),
        ("RunInTerminalStayOpenCmd", "RunInTerminalStayOpenParams"),
    ];
    let [just_run, run_and_close, run_and_stay_open] =
        std::array::from_fn(|slot| -> TerminalCommand {
            let (command, parameters) = names[slot];
            let (command, parameters) = (text(node, command), text(node, parameters));
            if command.is_none() && parameters.is_none() {
                return TerminalCommand::default();
            }
            // One of the two missing: upstream's default of this system.
            let own = DEFAULT_TERMINALS[if cfg!(target_os = "macos") {
                1
            } else if cfg!(windows) {
                3
            } else {
                0
            }][slot];
            let pair = (command.unwrap_or(own.0), parameters.unwrap_or(own.1));
            if DEFAULT_TERMINALS.iter().any(|system| system[slot] == pair) {
                TerminalCommand::default()
            } else {
                TerminalCommand {
                    command: pair.0.to_owned(),
                    parameters: pair.1.to_owned(),
                }
            }
        });
    Terminal {
        just_run,
        run_and_close,
        run_and_stay_open,
    }
}

/// The fonts (upstream `GetDCFont` with `TXmlConfig.GetFont`,
/// `doublecmd/components/doublecmd/dcxmlconfig.pas`): `Name`, `Size` in
/// points and `Style` as a set of bits (`fsBold` = 1, `fsItalic` = 2). The
/// name `default` is the system font. A font still at upstream's default
/// (`SetDefaultConfigGlobs`: `default`, 10 pt, the main one bold, the status
/// bar at size 0) imports as our default, so dblcmdr's own sizes stay.
/// Upstream reads `SearchResults` from config version 11 on only.
fn fonts(node: Node, version: u32, fonts: &mut Fonts) {
    let places = [
        ("Main", &mut fonts.main, 10, 1),
        ("PathEdit", &mut fonts.path_edit, 10, 0),
        ("FunctionButtons", &mut fonts.function_buttons, 10, 0),
        ("StatusBar", &mut fonts.status_bar, 0, 0),
        ("SearchResults", &mut fonts.search_results, 10, 0),
        ("TreeViewMenu", &mut fonts.tree_view_menu, 10, 0),
    ];
    for (name, font, default_size, default_style) in places {
        if name == "SearchResults" && version < 11 {
            continue;
        }
        let Some(node) = child(node, name) else {
            continue;
        };
        let font_name = text(node, "Name").unwrap_or("default").trim();
        let size = get_int(node, "Size").unwrap_or(default_size);
        let style = get_int(node, "Style").unwrap_or(default_style);
        let at_default = font_name.eq_ignore_ascii_case("default")
            && size == default_size
            && style == default_style;
        *font = if at_default {
            Font::default()
        } else {
            Font {
                name: if font_name.eq_ignore_ascii_case("default") {
                    String::new()
                } else {
                    font_name.to_owned()
                },
                size: size.max(0) as f32,
                bold: style & 1 != 0,
                italic: style & 2 != 0,
            }
        };
    }
}

/// `IgnoreList`: the switch, and the masks from the file it names
/// (upstream reads that file whether or not the list is on,
/// `doublecmd/src/uglobs.pas:2591`).
fn ignore_list(node: Node, dir: &Path, out: &mut Imported) {
    let list = &mut out.settings.ignore_list;
    if let Some(enabled) = node.attribute("Enabled") {
        list.enabled = enabled.eq_ignore_ascii_case("true");
    }
    let file = text(node, "IgnoreListFile")
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .unwrap_or("%DC_CONFIG_PATH%/ignorelist.txt");
    let home = std::env::home_dir();
    let env = |name: &str| std::env::var(name).ok();
    let path = crate::hotlist::expand_path(
        file,
        &crate::hotlist::PathVars {
            home: home.as_deref(),
            commander_path: None,
            config_path: Some(dir),
            today: None,
            user: None,
            env: &env,
        },
    );
    match fs::read_to_string(&path) {
        Ok(text) => {
            list.masks = text
                .lines()
                .map(str::trim_end)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect();
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound && !list.enabled => {}
        Err(e) => out
            .warnings
            .push(format!("Ignore list: {path} not read: {e}")),
    }
}

fn child<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|n| n.has_tag_name(name))
}

fn children<'a, 'i>(node: Node<'a, 'i>, name: &'a str) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children().filter(move |n| n.has_tag_name(name))
}

fn text<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    child(node, name).map(|n| n.text().unwrap_or(""))
}

fn get_bool(node: Node, name: &str, value: &mut bool) {
    if let Some(t) = text(node, name) {
        // Lazarus writes True/False.
        *value = t.eq_ignore_ascii_case("true");
    }
}

fn get_int(node: Node, name: &str) -> Option<i64> {
    text(node, name).and_then(|t| t.trim().parse().ok())
}

/// Where the configured plugins are.
struct PluginPaths {
    /// What `%COMMANDER_PATH%` meant there.
    program_dir: Option<PathBuf>,
    /// A path needed it, but it was not found.
    unresolved: bool,
}

impl PluginPaths {
    /// The plugin file of `node`.
    fn of(&mut self, node: Node) -> Option<String> {
        let path = text(node, "Path")?.trim();
        if path.is_empty() {
            return None;
        }
        Some(match &self.program_dir {
            Some(dir) => crate::plugins::resolve_commander_path(path, dir),
            None => {
                self.unresolved |= path.starts_with('%');
                path.to_owned()
            }
        })
    }
}

/// Plugins are on unless it says otherwise.
fn plugin_enabled(node: Node) -> bool {
    node.attribute("Enabled")
        .is_none_or(|v| v.eq_ignore_ascii_case("true"))
}

/// `TWFXModuleList.Load` (`doublecmd/src/uwfxmodule.pas`).
fn file_system_plugins(node: Node, paths: &mut PluginPaths) -> Vec<crate::FileSystemPlugin> {
    children(node, "WfxPlugin")
        .filter_map(|n| {
            let name = crate::plugins::repair_name(text(n, "Name")?);
            if name.is_empty() {
                return None;
            }
            Some(crate::FileSystemPlugin {
                enabled: plugin_enabled(n),
                name,
                path: paths.of(n)?,
            })
        })
        .collect()
}

/// `TWDXModuleList.Load` (`doublecmd/src/uwdxmodule.pas`).
fn content_plugins(node: Node, paths: &mut PluginPaths) -> Vec<crate::ContentPlugin> {
    children(node, "WdxPlugin")
        .filter_map(|n| {
            let name = text(n, "Name")?.trim();
            if name.is_empty() {
                return None;
            }
            Some(crate::ContentPlugin {
                enabled: plugin_enabled(n),
                name: name.to_owned(),
                path: paths.of(n)?,
                detect: text(n, "DetectString")
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
            })
        })
        .collect()
}

/// `TDSXModuleList.Load` (`doublecmd/src/udsxmodule.pas`).
fn search_plugins(node: Node, paths: &mut PluginPaths) -> Vec<crate::SearchPlugin> {
    children(node, "DsxPlugin")
        .filter_map(|n| {
            let name = text(n, "Name")?.trim();
            if name.is_empty() {
                return None;
            }
            Some(crate::SearchPlugin {
                enabled: plugin_enabled(n),
                name: name.to_owned(),
                path: paths.of(n)?,
                description: text(n, "Description").unwrap_or_default().trim().to_owned(),
            })
        })
        .collect()
}

/// `TWCXModuleList.Load` (`doublecmd/src/uwcxmodule.pas`).
fn archive_plugins(node: Node, paths: &mut PluginPaths) -> Vec<crate::ArchivePlugin> {
    children(node, "WcxPlugin")
        .filter_map(|n| {
            let extension = text(n, "ArchiveExt")?.trim();
            if extension.is_empty() {
                return None;
            }
            Some(crate::ArchivePlugin {
                enabled: plugin_enabled(n),
                extension: extension.to_owned(),
                path: paths.of(n)?,
                flags: get_int(n, "Flags")
                    .and_then(|f| i32::try_from(f).ok())
                    .unwrap_or(0),
            })
        })
        .collect()
}

/// `gBriefView*` (`LoadXmlConfig`, `FilesViews/BriefView`; up to config
/// version 7 the alignment was in `Behaviours`).
fn brief_view(root: Node, version: u32, brief: &mut crate::BriefView) {
    if version < 8
        && let Some(node) = child(root, "Behaviours")
    {
        get_bool(node, "BriefViewFileExtAligned", &mut brief.align_extensions);
    }
    let Some(node) = child(root, "FilesViews").and_then(|n| child(n, "BriefView")) else {
        return;
    };
    get_bool(node, "FileExtAligned", &mut brief.align_extensions);
    let Some(node) = child(node, "Columns") else {
        return;
    };
    let size = |name| get_int(node, name).and_then(|n| u32::try_from(n).ok());
    brief.fixed_width = size("FixedWidth").unwrap_or(brief.fixed_width);
    brief.fixed_count = size("FixedCount").unwrap_or(brief.fixed_count);
    brief.columns = get_int(node, "AutoSize")
        .and_then(crate::BriefWidth::from_upstream)
        .unwrap_or(brief.columns);
}

// --- Multi-rename -----------------------------------------------------------

/// `gMulRen*` options (`LoadXmlConfig`, `FileOperations/MultiRename`).
fn multi_rename_options(node: Node, m: &mut crate::rename::MultiRename) {
    use crate::rename::{ExitModified, LaunchBehavior, LogMode};
    if let Some(t) = text(node, "MulRenInvalidCharReplacement") {
        m.invalid_char = t.to_owned();
    }
    // Upstream's misspelt key.
    if let Some(n) = get_int(node, "MulRenLaunchBehavor") {
        m.launch = LaunchBehavior::from_upstream(n);
    }
    if let Some(n) = get_int(node, "MulRenExitModifiedPreset") {
        m.exit_modified = ExitModified::from_upstream(n);
    }
    if let Some(n) = get_int(node, "MulRenSaveRenamingLog") {
        m.log_mode = LogMode::from_upstream(n);
    }
    if let Some(t) = text(node, "MulRenLogFilename").filter(|t| !t.is_empty()) {
        m.log_file = t.to_owned();
    }
    get_bool(node, "MultRenDailyIndividualDirLog", &mut m.daily_log_dir);
    get_bool(
        node,
        "MulRenFilenameWithFullPathInLog",
        &mut m.full_path_in_log,
    );
}

/// The preset name upstream gives "[The last used]" (`sLASTPRESET`).
const LAST_PRESET: &str = "{BC322BF1-2185-47F6-9F99-D27ED1E23E53}";

/// `TfrmMultiRename.LoadPresetsXml`: one `Preset` node per preset; the
/// first of a name wins.
fn multi_rename_presets(node: Node, m: &mut crate::rename::MultiRename) {
    use crate::rename::RenamePreset;
    let last = text(node, "LastPreset").unwrap_or(LAST_PRESET);
    m.last_preset = if last == LAST_PRESET {
        String::new()
    } else {
        last.to_owned()
    };
    let Some(list) = child(node, "Presets") else {
        return;
    };
    for n in children(list, "Preset") {
        let Some(name) = text(n, "Name") else {
            continue;
        };
        let d = RenamePreset::default();
        let string = |key: &str, default: &str| text(n, key).unwrap_or(default).to_owned();
        // `Find`/`Replace` are a `Value` attribute since 2021, text before.
        let attr_or_text = |key: &str| {
            child(n, key)
                .map(|c| {
                    c.attribute("Value")
                        .map_or_else(|| c.text().unwrap_or(""), |v| v)
                        .to_owned()
                })
                .unwrap_or_default()
        };
        let flag = |node: Option<Node>, key: &str, default: bool| {
            let mut value = default;
            if let Some(node) = node {
                get_bool(node, key, &mut value);
            }
            value
        };
        let index = |key: &str| {
            get_int(n, key)
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(0)
        };
        let log = child(n, "Log");
        let preset = RenamePreset {
            name: name.to_owned(),
            name_mask: string("Filename", &d.name_mask),
            ext_mask: string("Extension", &d.ext_mask),
            name_style: index("FilenameStyle"),
            ext_style: index("ExtensionStyle"),
            find: attr_or_text("Find"),
            replace: attr_or_text("Replace"),
            include_ext: flag(Some(n), "RepExt", d.include_ext),
            regex: flag(Some(n), "RegExp", d.regex),
            use_substitutions: flag(Some(n), "UseSubs", d.use_substitutions),
            case_sensitive: flag(Some(n), "CaseSensitive", d.case_sensitive),
            only_first: flag(Some(n), "OnlyFirst", d.only_first),
            counter_start: string("Counter", &d.counter_start),
            counter_step: string("Interval", &d.counter_step),
            counter_width: (index("Width") + 1).min(10),
            log: flag(log, "Enabled", false),
            log_file: log.and_then(|l| text(l, "File")).unwrap_or("").to_owned(),
            log_append: flag(log, "Append", false),
        };
        if name == LAST_PRESET {
            if m.last_used.is_none() {
                m.last_used = Some(RenamePreset {
                    name: String::new(),
                    ..preset
                });
            }
        } else if m.find(name).is_none() {
            m.presets.push(preset);
        }
    }
}

// --- SearchTemplates --------------------------------------------------------

/// `TSearchTemplateList.LoadFromXml`: one `Template` node per search.
fn search_templates(node: Node, warnings: &mut Vec<String>) -> Vec<crate::search::SearchTemplate> {
    use crate::search::{
        Duplicates, PluginCondition, SearchTemplate, SizeUnit, TimeUnit, encoding_label,
        from_tdatetime,
    };
    let flag = |n: Node, name: &str| {
        let mut value = false;
        get_bool(n, name, &mut value);
        value
    };
    let string = |n: Node, name: &str| text(n, name).unwrap_or("").to_owned();
    // `FloatToStr` follows the locale: accept a decimal comma.
    let float = |n: Node, name: &str| {
        text(n, name).and_then(|t| t.trim().replace(',', ".").parse::<f64>().ok())
    };
    let attr_true = |n: Node, name: &str| {
        n.attribute(name)
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    };
    children(node, "Template")
        .map(|n| {
            let name = string(n, "Name");
            let mut date = |is_date: &str, is_time: &str, value: &str| {
                let (date, time) = (flag(n, is_date), flag(n, is_time));
                if !date && time {
                    warnings.push(format!(
                        "search template {name}: a time of day without a date is not supported"
                    ));
                }
                if !date {
                    return String::new();
                }
                float(n, value)
                    .and_then(|v| from_tdatetime(v, time))
                    .unwrap_or_default()
            };
            let date_from = date("IsDateFrom", "IsTimeFrom", "DateTimeFrom");
            let date_to = date("IsDateTo", "IsTimeTo", "DateTimeTo");
            let size = |is: &str, value: &str| {
                flag(n, is)
                    .then(|| get_int(n, value).and_then(|v| u64::try_from(v).ok()))
                    .flatten()
            };
            let duplicates = child(n, "Duplicates")
                .filter(|d| attr_true(*d, "Enabled"))
                .map(|d| Duplicates {
                    name: flag(d, "Name"),
                    size: flag(d, "Size"),
                    hash: flag(d, "Hash"),
                    content: flag(d, "Content"),
                });
            let plugins = child(n, "ContentPlugins").filter(|p| attr_true(*p, "Enabled"));
            let content_plugins = plugins.map(|p| {
                children(p, "Plugin")
                    .map(|c| PluginCondition {
                        plugin: string(c, "Name"),
                        field: string(c, "Field"),
                        unit: string(c, "Unit"),
                        field_type: get_int(c, "FieldType").unwrap_or(0),
                        compare: get_int(c, "Compare").unwrap_or(0),
                        value: string(c, "Value"),
                    })
                    .collect()
            });
            let office_xml = flag(n, "OfficeXML");
            let depth = get_int(n, "SearchDepth").unwrap_or(-1);
            SearchTemplate {
                start_path: string(n, "StartPath"),
                masks: text(n, "FilesMasks").unwrap_or("*").to_owned(),
                exclude_files: string(n, "ExcludeFiles"),
                exclude_dirs: string(n, "ExcludeDirectories"),
                depth: u32::try_from(depth).ok(),
                partial_names: flag(n, "IsPartialNameSearch"),
                regex_names: flag(n, "RegExp"),
                follow_links: flag(n, "FollowSymLinks"),
                archives: flag(n, "FindInArchives"),
                attributes: string(n, "AttributesPattern"),
                date_from,
                date_to,
                // Old versions wrote a floating-point number.
                newer_than: flag(n, "IsNotOlderThan")
                    .then(|| float(n, "NotOlderThan").map(|v| v.trunc().max(0.0) as u32))
                    .flatten(),
                newer_than_unit: TimeUnit::from_upstream(
                    get_int(n, "NotOlderThanUnit").unwrap_or(0),
                ),
                size_from: size("IsFileSizeFrom", "FileSizeFrom"),
                size_to: size("IsFileSizeTo", "FileSizeTo"),
                size_unit: SizeUnit::from_upstream(get_int(n, "FileSizeUnit").unwrap_or(0)),
                find_text: flag(n, "IsFindText").then(|| string(n, "FindText")),
                replace_text: flag(n, "IsReplaceText").then(|| string(n, "ReplaceText")),
                hex: flag(n, "HexValue"),
                case_sensitive: flag(n, "CaseSensitive"),
                whole_word: false,
                not_containing: flag(n, "NotContainingText"),
                text_regex: flag(n, "TextRegExp"),
                encodings: string(n, "TextEncoding")
                    .split('|')
                    .map(encoding_label)
                    .collect::<Vec<_>>()
                    .join("|"),
                office_xml,
                duplicates,
                search_plugin: string(n, "SearchPlugin"),
                check_search_plugin: true,
                content_plugins,
                content_plugins_all: plugins.is_none_or(|p| {
                    p.attribute("Combine")
                        .is_none_or(|v| v.eq_ignore_ascii_case("true"))
                }),
                name,
            }
        })
        .collect()
}

// --- DirectoryHotList -------------------------------------------------------

/// `TDirectoryHotlist.LoadFromXml`: `HotDir` nodes with both `Name` and
/// `Path`.
fn hotlist(node: Node) -> Vec<crate::hotlist::HotlistItem> {
    let num = |n: Node, name: &str| n.attribute(name).and_then(|v| v.trim().parse().ok());
    crate::hotlist::from_upstream(children(node, "HotDir").filter_map(|n| {
        Some(crate::hotlist::UpstreamHotDir {
            name: n.attribute("Name")?.to_owned(),
            path: n.attribute("Path")?.to_owned(),
            target: n.attribute("Target").unwrap_or("").to_owned(),
            path_sort: num(n, "PathSort").unwrap_or(0),
            target_sort: num(n, "TargetSort").unwrap_or(0),
        })
    }))
}

/// Reads a `.hotlist` file (upstream `ImportDoubleCommander`): any
/// `doublecmd` document with a `DirectoryHotList` section.
pub fn import_hotlist_file(path: &Path) -> Result<Vec<crate::hotlist::HotlistItem>, ConfigError> {
    let Some(text) = read(path)? else {
        return Err(ConfigError::Io {
            path: path.to_owned(),
            source: io::Error::from(io::ErrorKind::NotFound),
        });
    };
    let doc = Document::parse(&text).map_err(|e| parse_err(path, e))?;
    Ok(child(doc.root_element(), "DirectoryHotList")
        .map(hotlist)
        .unwrap_or_default())
}

/// Writes `items` as a `.hotlist` file (upstream `ExportDoubleCommander`).
pub fn export_hotlist_file(
    path: &Path,
    items: &[crate::hotlist::HotlistItem],
) -> Result<(), ConfigError> {
    fs::write(path, crate::hotlist::to_hotlist_file(items)).map_err(|source| ConfigError::Io {
        path: path.to_owned(),
        source,
    })
}

// --- Favorite tabs ----------------------------------------------------------

/// `TFavoriteTabsList.LoadAllListFromXml` with each entry's tabs from
/// `ActualTabs/GUID…` (`TfrmMain.LoadTabsXml`).
fn favorite_tabs(root: Node) -> Vec<crate::tabs::FavoriteItem> {
    use crate::tabs::{SavedTabs, UpstreamFavorite};
    let Some(list) = child(root, "FavoriteTabsList") else {
        return Vec::new();
    };
    let actual = child(root, "ActualTabs");
    let entries = children(list, "FavoriteTabs").filter_map(|n| {
        let name = n.attribute("Name")?.to_owned();
        let id = n.attribute("UniqueID").unwrap_or("").to_owned();
        let num = |attr: &str, default: i64| {
            n.attribute(attr)
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(default)
        };
        // The tabs live under `GUID` + the ID without braces.
        let key = format!("GUID{}", id.trim_start_matches('{').trim_end_matches('}'));
        let tabs = actual
            .and_then(|a| child(a, &key))
            .map(|t| SavedTabs {
                left: child(t, "Left").map(saved_side).unwrap_or_default(),
                right: child(t, "Right").map(saved_side).unwrap_or_default(),
            })
            .unwrap_or_default();
        Some(UpstreamFavorite {
            name,
            id,
            dest_left: num("DestLeft", 0),
            dest_right: num("DestRight", 1),
            keep: num("ExistingKeep", 5),
            save_history: n
                .attribute("SaveDirHistory")
                .is_some_and(|v| v.eq_ignore_ascii_case("true")),
            tabs,
        })
    });
    crate::tabs::from_upstream(entries)
}

/// `TfrmMain.LoadTabsXml` for one side: `Tab` nodes with a `FileView`
/// history (file system entries only) or the old `Path` value.
fn saved_side(node: Node) -> crate::tabs::SavedSide {
    use crate::tabs::{SavedSide, SavedTab, TabLock};
    let mut tabs = Vec::new();
    for tab in children(node, "Tab") {
        let (history, pos) = match child(tab, "FileView") {
            Some(view) => {
                let entries: Vec<Node> = child(view, "History")
                    .map(|h| children(h, "Entry").collect())
                    .unwrap_or_default();
                let entry = entries
                    .iter()
                    .find(|e| {
                        e.attribute("Active")
                            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
                    })
                    .or(entries.last())
                    .filter(|e| {
                        child(**e, "FileSource")
                            .and_then(|f| f.attribute("Type"))
                            .is_none_or(|t| t == "FileSystem" || t == OTHER_SOURCE)
                    });
                let paths: Vec<Node> = entry
                    .and_then(|e| child(*e, "Paths"))
                    .map(|p| children(p, "Path").collect())
                    .unwrap_or_default();
                let pos = paths
                    .iter()
                    .position(|p| {
                        p.attribute("Active")
                            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
                    })
                    .unwrap_or(paths.len().saturating_sub(1));
                let history: Vec<String> = paths
                    .iter()
                    .map(|p| p.text().unwrap_or("").to_owned())
                    .collect();
                (history, pos)
            }
            None => (
                text(tab, "Path").map(str::to_owned).into_iter().collect(),
                0,
            ),
        };
        let Some(path) = history.get(pos).filter(|p| !p.is_empty()).cloned() else {
            continue;
        };
        let keep_history = history.len() > 1;
        tabs.push(SavedTab {
            path,
            title: text(tab, "Title").unwrap_or("").to_owned(),
            lock: TabLock::from_upstream(get_int(tab, "Options").unwrap_or(0)),
            lock_path: text(tab, "LockPath").unwrap_or("").to_owned(),
            history: if keep_history { history } else { Vec::new() },
            history_pos: if keep_history { pos } else { 0 },
            sort: text(tab, "DblcmdrSort").unwrap_or("").to_owned(),
            descending: child(tab, "DblcmdrSort")
                .is_some_and(|n| n.attribute("Descending") == Some("True")),
            column_set: column_set(tab),
            view: child(tab, "FileView")
                .and_then(|n| n.attribute("Type"))
                .map(crate::PanelView::from_upstream)
                .unwrap_or_default(),
        });
    }
    let active = get_int(node, "ActiveTab")
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| n < tabs.len())
        .unwrap_or(0);
    SavedSide { active, tabs }
}

/// A tab's column set: `ColumnsView/ColumnsSet` (upstream
/// `TColumnsFileView.LoadConfiguration`), or `ColumnsSet` directly below
/// the view node of older files.
fn column_set(tab: Node) -> String {
    let view = child(tab, "FileView").unwrap_or(tab);
    child(view, "ColumnsView")
        .and_then(|n| text(n, "ColumnsSet"))
        .or_else(|| text(view, "ColumnsSet"))
        .unwrap_or("")
        .to_owned()
}

// --- Tabs in files ----------------------------------------------------------

/// What a tab's file source is called when it is no local folder: upstream
/// passes over kinds it does not know.
const OTHER_SOURCE: &str = "dblcmdr";

/// Reads the tabs of a file made by `cm_SaveTabs`, upstream's or ours.
pub fn import_tabs_file(path: &Path) -> Result<crate::SavedTabs, ConfigError> {
    let Some(text) = read(path)? else {
        return Err(ConfigError::Io {
            path: path.to_owned(),
            source: io::Error::new(io::ErrorKind::NotFound, "no such file"),
        });
    };
    let doc = Document::parse(&text).map_err(|e| parse_err(path, e))?;
    let tabs = child(doc.root_element(), "Tabs").and_then(|n| child(n, "OpenedTabs"));
    let side = |name| {
        tabs.and_then(|n| child(n, name))
            .map(saved_side)
            .unwrap_or_default()
    };
    Ok(crate::SavedTabs {
        left: side("Left"),
        right: side("Right"),
    })
}

/// Writes `tabs` as upstream's `cm_SaveTabs` does (`TfrmMain.SaveTabsXml`).
pub fn export_tabs_file(path: &Path, tabs: &crate::SavedTabs) -> Result<(), ConfigError> {
    fs::write(path, tabs_xml(tabs)).map_err(|source| ConfigError::Io {
        path: path.to_owned(),
        source,
    })
}

fn tabs_xml(tabs: &crate::SavedTabs) -> String {
    use crate::hotlist::xml_attr as esc;
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<doublecmd>\n<Tabs>\n<OpenedTabs>\n",
    );
    for (name, side) in [("Left", &tabs.left), ("Right", &tabs.right)] {
        out += &format!("<{name}>\n<ActiveTab>{}</ActiveTab>\n", side.active);
        for tab in &side.tabs {
            out += "<Tab>\n";
            if tab.lock != crate::TabLock::Normal {
                out += &format!("<Options>{}</Options>\n", tab.lock.index());
            }
            for (name, text) in [("LockPath", &tab.lock_path), ("Title", &tab.title)] {
                if !text.is_empty() {
                    out += &format!("<{name}>{}</{name}>\n", esc(text));
                }
            }
            // Upstream's sorting is a list of numbers; this one is ours.
            if !tab.sort.is_empty() {
                out += &format!(
                    "<DblcmdrSort Descending=\"{}\">{}</DblcmdrSort>\n",
                    if tab.descending { "True" } else { "False" },
                    esc(&tab.sort)
                );
            }
            out += &format!("<FileView Type=\"{}\">\n", tab.view.upstream_name());
            let source = match tab.path.contains("://") {
                true => OTHER_SOURCE,
                false => "FileSystem",
            };
            out += &format!(
                "<History>\n<Entry Active=\"True\">\n<FileSource Type=\"{source}\"/>\n<Paths>\n"
            );
            let one = std::slice::from_ref(&tab.path);
            let (paths, at) = match tab.history.is_empty() {
                true => (one, 0),
                false => (tab.history.as_slice(), tab.history_pos),
            };
            for (i, path) in paths.iter().enumerate() {
                let active = if i == at { " Active=\"True\"" } else { "" };
                out += &format!("<Path{active}>{}</Path>\n", esc(path));
            }
            out += "</Paths>\n</Entry>\n</History>\n";
            if !tab.column_set.is_empty() {
                out += &format!(
                    "<ColumnsView>\n<ColumnsSet>{}</ColumnsSet>\n</ColumnsView>\n",
                    esc(&tab.column_set)
                );
            }
            out += "</FileView>\n</Tab>\n";
        }
        out += &format!("</{name}>\n");
    }
    out + "</OpenedTabs>\n</Tabs>\n</doublecmd>\n"
}

// --- Toolbars ---------------------------------------------------------------

/// `TKASToolBarExtendedLoader`: the items of a `Row` or `MenuItems` node;
/// unknown node names are skipped, as upstream does.
fn tool_items(node: Node) -> Vec<crate::toolbar::ToolItem> {
    use crate::toolbar::{Button, SeparatorStyle, ToolItem};
    let owned = |n: Node, name: &str| text(n, name).unwrap_or("").to_owned();
    let button = |n: Node| Button {
        text: owned(n, "Text"),
        icon: owned(n, "Icon"),
        hint: owned(n, "Hint"),
        id: owned(n, "ID"),
    };
    node.children()
        .filter(Node::is_element)
        .filter_map(|n| match n.tag_name().name() {
            "Separator" => Some(ToolItem::Separator {
                style: text(n, "Style")
                    .map(SeparatorStyle::from_upstream)
                    .unwrap_or_default(),
            }),
            "Command" => Some(ToolItem::Command {
                button: button(n),
                command: owned(n, "Command"),
                params: children(n, "Param")
                    .map(|p| p.text().unwrap_or("").to_owned())
                    .collect(),
            }),
            "Program" => Some(ToolItem::Program {
                button: button(n),
                command: owned(n, "Command"),
                params: owned(n, "Params"),
                start_path: owned(n, "StartPath"),
            }),
            "Menu" => Some(ToolItem::Menu {
                button: button(n),
                items: child(n, "MenuItems").map(tool_items).unwrap_or_default(),
            }),
            _ => None,
        })
        .collect()
}

// --- FileOperations ---------------------------------------------------------

fn file_operations(node: Node, version: u32, warnings: &mut Vec<String>) -> FileOperations {
    let mut ops = FileOperations::default();
    if let Some(n) = get_int(node, "BufferSize").and_then(|n| u32::try_from(n).ok()) {
        ops.buffer_size = n;
    }
    get_bool(node, "UseTrash", &mut ops.use_trash);
    get_bool(node, "SkipFileOpError", &mut ops.skip_errors);
    if let Some(n) = get_int(node, "WipePassNumber").and_then(|n| u32::try_from(n).ok()) {
        ops.wipe_passes = n.max(1);
    }
    get_bool(node, "DropReadOnlyFlag", &mut ops.drop_read_only);
    get_bool(node, "DefaultDropEffect", &mut ops.drop_copies);
    get_bool(node, "ShowDialogOnDragDrop", &mut ops.dialog_on_drop);
    get_bool(node, "ProcessComments", &mut ops.process_comments);
    if let Some(n) = get_int(node, "ProgressKind") {
        ops.progress_kind = ProgressKind::from_upstream(n);
    }
    if let Some(n) = get_int(node, "TypeOfDuplicatedRename") {
        ops.duplicate_rename = match n {
            1 => DuplicateRename::LikeWindows7,
            2 => DuplicateRename::LikeTotalCommander,
            _ => DuplicateRename::LegacyWithCopy,
        };
    }
    if let Some(bits) = get_int(node, "Confirmations").and_then(|n| u32::try_from(n).ok()) {
        ops.confirmations = Confirmations::from_bits(bits);
        // `LoadXmlConfig`: configs before version 17 had no such bits, and
        // upstream turns both on for them.
        if version < 17 {
            ops.confirmations.delete_read_only = true;
            ops.confirmations.delete_hidden_system = true;
        }
    }
    if let Some(o) = child(node, "Options") {
        if let Some(n) = get_int(o, "Symlink") {
            ops.symlinks = match n {
                1 => Symlinks::Follow,
                2 => Symlinks::DontFollow,
                _ => Symlinks::Ask,
            };
        }
        get_bool(o, "CorrectLinks", &mut ops.correct_links);
        if let Some(n) = get_int(o, "FileExists") {
            ops.file_exists = match n {
                0 => FileExists::Ask,
                1 => FileExists::Skip,
                2 => FileExists::Overwrite,
                3 => FileExists::OverwriteOlder,
                4 => FileExists::OverwriteSmaller,
                5 => FileExists::OverwriteLarger,
                6 => FileExists::AutoRenameSource,
                7 => FileExists::AutoRenameTarget,
                other => {
                    warnings.push(format!(
                        "file exists option {other} (append/resume) is not supported; \"ask\" is used"
                    ));
                    FileExists::Ask
                }
            };
        }
        if let Some(n) = get_int(o, "DirectoryExists") {
            ops.dir_exists = match n {
                1 => DirExists::Skip,
                3 => DirExists::CopyInto,
                2 => {
                    warnings.push(
                        "directory exists option \"delete\" is not supported; \"ask\" is used"
                            .into(),
                    );
                    DirExists::Ask
                }
                _ => DirExists::Ask,
            };
        }
        if let Some(n) = get_int(o, "SetPropertyError") {
            ops.property_errors = match n {
                1 => PropertyErrors::DontSet,
                2 => PropertyErrors::Ignore,
                _ => PropertyErrors::Ask,
            };
        }
        get_bool(o, "CheckFreeSpace", &mut ops.check_free_space);
        get_bool(o, "ReserveSpace", &mut ops.reserve_space);
        get_bool(o, "Verify", &mut ops.verify);
        get_bool(o, "CopyAttributes", &mut ops.copy_attributes);
        get_bool(o, "CopyXattributes", &mut ops.copy_xattrs);
        get_bool(o, "CopyTime", &mut ops.copy_time);
        get_bool(o, "CopyOwnership", &mut ops.copy_ownership);
        get_bool(o, "CopyPermissions", &mut ops.copy_permissions);
    }
    get_bool(node, "AutoCopyBackward", &mut ops.auto_copy_back);
    if let Some(x) = child(node, "Extract") {
        get_bool(x, "Overwrite", &mut ops.extract_overwrite);
    }
    ops
}

// --- ColumnsSets --------------------------------------------------------------

fn column_sets(node: Node) -> Vec<ColumnSet> {
    children(node, "ColumnsSet")
        .map(|set| {
            // Widths are stored at the screen's dpi; ours are at 96.
            let ppi = get_int(set, "PixelsPerInch")
                .filter(|&p| p > 0)
                .unwrap_or(96);
            let columns = child(set, "Columns")
                .map(|cols| {
                    children(cols, "Column")
                        .map(|c| Column {
                            title: text(c, "Title").unwrap_or_default().to_owned(),
                            func: text(c, "FuncString").unwrap_or_default().to_owned(),
                            width: get_int(c, "Width")
                                .map_or(80, |w| u32::try_from(w * 96 / ppi).unwrap_or(80)),
                            align: match get_int(c, "Align") {
                                Some(1) => Align::Right,
                                Some(2) => Align::Center,
                                _ => Align::Left,
                            },
                        })
                        .collect()
                })
                .unwrap_or_default();
            ColumnSet {
                name: text(set, "Name").unwrap_or_default().to_owned(),
                file_system: text(set, "FileSystem").unwrap_or("<General>").to_owned(),
                columns,
            }
        })
        .collect()
}

// --- shortcuts ----------------------------------------------------------------

/// Upstream's Log page.
fn log(node: Node) -> crate::settings::Log {
    let on = |name: &str| {
        node.attribute(name)
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    };
    let file = text(node, "FileName").unwrap_or_default().trim();
    // `TLogOptions` as bits.
    let options = get_int(node, "Options").unwrap_or(-1);
    let bit = |n: u32| options & (1 << n) != 0;
    crate::settings::Log {
        enabled: on("Enabled"),
        // Upstream's own place is not ours.
        file: match file.ends_with("doublecmd.log") {
            true => String::new(),
            false => file.to_owned(),
        },
        date_in_name: on("LogFileWithDateInName"),
        keep_files: node
            .attribute("Count")
            .and_then(|n| n.trim().parse().ok())
            .unwrap_or(0),
        files: bit(0),
        delete: bit(1),
        folders: bit(2),
        archives: bit(3),
        remote: bit(4),
        successes: bit(5),
        errors: bit(6),
        info: bit(7),
        session: bit(8),
        programs: bit(9),
    }
}

/// `TExts.LoadXMLFile`.
fn file_types(root: Node) -> Vec<crate::FileType> {
    let Some(node) = child(root, "ExtensionAssociation") else {
        return Vec::new();
    };
    let get = |node: Node, name: &str| text(node, name).unwrap_or_default().trim().to_owned();
    children(node, "FileType")
        .map(|node| crate::FileType {
            name: get(node, "Name"),
            // Without any, a text in the program's language is written.
            extensions: text(node, "ExtensionList")
                .unwrap_or_default()
                .split('|')
                .map(str::trim)
                .filter(|ext| !ext.is_empty() && !ext.contains(['<', ' ']))
                .map(str::to_lowercase)
                .collect(),
            actions: child(node, "Actions")
                .into_iter()
                .flat_map(|actions| children(actions, "Action"))
                .map(|action| crate::FileAction {
                    name: get(action, "Name"),
                    command: get(action, "Command"),
                    params: get(action, "Params"),
                    start_path: get(action, "StartPath"),
                })
                .filter(|action| !action.name.is_empty() && !action.command.is_empty())
                .collect(),
        })
        .collect()
}

fn hotkeys(root: Node) -> Vec<Hotkey> {
    let Some(hotkeys) = child(root, "Hotkeys") else {
        return Vec::new();
    };
    let texts = |n: Node, name: &'static str| -> Vec<String> {
        children(n, name)
            .filter_map(|c| c.text())
            .map(str::to_owned)
            .collect()
    };
    children(hotkeys, "Form")
        .flat_map(|form| {
            let form_name = form.attribute("Name").unwrap_or_default().to_owned();
            children(form, "Hotkey")
                .map(move |h| Hotkey {
                    form: form_name.clone(),
                    shortcuts: texts(h, "Shortcut"),
                    command: text(h, "Command").unwrap_or_default().to_owned(),
                    params: texts(h, "Param"),
                    controls: texts(h, "Control"),
                })
                .filter(|h| !h.command.is_empty() && !h.shortcuts.is_empty())
        })
        .collect()
}

// --- colors.json ----------------------------------------------------------------

#[derive(Deserialize)]
struct ColorsFile {
    #[serde(rename = "Styles", default)]
    styles: Vec<Style>,
    #[serde(rename = "FileColors", default)]
    file_colors: Vec<ColorItem>,
}

/// `TColorTheme`, the parts we have.
#[derive(Deserialize)]
struct Style {
    #[serde(rename = "Name", default)]
    name: String,
    #[serde(rename = "FilePanel", default)]
    file_panel: std::collections::HashMap<String, i64>,
    #[serde(rename = "Path", default)]
    path: std::collections::HashMap<String, i64>,
}

/// Upstream's panel colours. What it has by default becomes our default, so
/// that the look only changes where the user had changed something.
fn panel_colors(root: Node, styles: &[Style]) -> crate::PanelColors {
    const RED: i64 = 0xFF;
    let mut out = crate::PanelColors::default();
    let (mut border, mut inactive) = (false, false);
    if let Some(node) = child(root, "Colors") {
        get_bool(node, "UseCursorBorder", &mut border);
        get_bool(node, "UseFrameCursor", &mut out.frame_cursor);
        get_bool(node, "UseInvertedSelection", &mut out.inverted_selection);
        get_bool(node, "UseInactiveSelColor", &mut inactive);
        get_bool(node, "AllowOverColor", &mut out.file_type_colors);
        if let Some(percent) = get_int(node, "InactivePanelBrightness") {
            out.inactive_brightness = percent.clamp(0, 100) as u8;
        }
    }
    for style in styles {
        let palette = match style.name.as_str() {
            "Light" => &mut out.light,
            "Dark" => &mut out.dark,
            _ => continue,
        };
        let color = |map: &std::collections::HashMap<String, i64>, name: &str| {
            match map.get(name).copied().map(Color::from_tcolor) {
                Some(color @ Color::Rgb(..)) => color,
                // The desktop's colours: our theme has its own.
                _ => Color::Default,
            }
        };
        let panel = |name| color(&style.file_panel, name);
        let when = |on: bool, color| if on { color } else { Color::Default };
        *palette = crate::PanelPalette {
            text: panel("ForeColor"),
            background: panel("BackColor"),
            background2: panel("BackColor2"),
            mark: when(
                style.file_panel.get("MarkColor") != Some(&RED),
                panel("MarkColor"),
            ),
            cursor: panel("CursorColor"),
            cursor_text: panel("CursorText"),
            cursor_border: when(border, panel("CursorBorderColor")),
            inactive_cursor: when(inactive, panel("InactiveCursorColor")),
            inactive_mark: when(inactive, panel("InactiveMarkColor")),
            path: color(&style.path, "ActiveColor"),
            path_text: color(&style.path, "ActiveFontColor"),
            inactive_path: color(&style.path, "InactiveColor"),
            inactive_path_text: color(&style.path, "InactiveFontColor"),
        };
    }
    out
}

#[derive(Deserialize)]
struct ColorItem {
    #[serde(rename = "Name", default)]
    name: String,
    #[serde(rename = "Masks", default)]
    masks: String,
    #[serde(rename = "Colors", default)]
    colors: Vec<i64>,
    #[serde(rename = "Attributes", default)]
    attributes: String,
}

fn file_colors(file: ColorsFile) -> Vec<FileColor> {
    file.file_colors
        .into_iter()
        .map(|item| {
            let light = item
                .colors
                .first()
                .copied()
                .map_or(Color::Default, Color::from_tcolor);
            let dark = item
                .colors
                .get(1)
                .copied()
                .map_or(light, Color::from_tcolor);
            FileColor {
                name: item.name,
                masks: item.masks,
                attributes: item.attributes,
                light,
                dark,
            }
        })
        .collect()
}

/// Sorting and formats (`LoadXmlConfig`, nodes `Behaviours`,
/// `FilesViews/Sorting`, `Miscellaneous`).
fn files_view(root: Node, out: &mut crate::FilesView) {
    if let Some(node) = child(root, "Behaviours") {
        // `TFileSizeFormat` by number.
        const SIZES: [&str; 12] = [
            "",
            "BYTE",
            "KILO",
            "MEGA",
            "GIGA",
            "TERA",
            "PERSFLOAT",
            "PERSBYTE",
            "PERSKILO",
            "PERSMEGA",
            "PERSGIGA",
            "PERSTERA",
        ];
        if let Some(size) =
            get_int(node, "FileSizeFormat").and_then(|n| SIZES.get(usize::try_from(n).ok()?))
        {
            out.size_format = (*size).to_owned();
        }
        if let Some(date) = child(node, "DateTimeFormat").and_then(|n| n.text()) {
            out.date_format = date.trim().to_owned();
        }
    }
    if let Some(node) = child(root, "FileOperations") {
        get_bool(node, "RenameSelOnlyName", &mut out.rename_selects_name);
    }
    if let Some(node) = child(root, "FilesViews") {
        get_bool(node, "RenameConfirmMouse", &mut out.rename_mouse_confirms);
    }
    if let Some(node) = child(root, "FilesViews").and_then(|n| child(n, "Sorting")) {
        get_bool(node, "NaturalSorting", &mut out.natural_sorting);
        // `cstCharValue`; the other two put `a` beside `A`.
        out.case_sensitive = get_int(node, "CaseSensitivity") == Some(2);
        if let Some(mode) = get_int(node, "SortFolderMode") {
            out.folders = crate::FolderSorting::from_upstream(mode);
        }
    }
    if let Some(node) = child(root, "Miscellaneous") {
        get_bool(node, "DirBrackets", &mut out.dir_brackets);
        get_bool(node, "InplaceRename", &mut out.rename_on_click);
    }
}

/// The language of a translation file: `doublecmd.de.po` is `de`, the
/// template `doublecmd.pot` is English.
fn language_code(file: &str) -> Option<&str> {
    match file.strip_prefix("doublecmd.")? {
        "pot" | "po" => Some("en"),
        code => code.strip_suffix(".po").filter(|code| !code.is_empty()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorting_and_formats() {
        let xml = "<doublecmd><Behaviours><FileSizeFormat>6</FileSizeFormat>\
            <DateTimeFormat>dd.mm.yyyy hh:nn</DateTimeFormat></Behaviours>\
            <FilesViews><Sorting><CaseSensitivity>2</CaseSensitivity>\
            <NaturalSorting>True</NaturalSorting><SortFolderMode>2</SortFolderMode>\
            </Sorting><RenameConfirmMouse>True</RenameConfirmMouse></FilesViews>\
            <FileOperations><RenameSelOnlyName>True</RenameSelOnlyName></FileOperations>\
            <Miscellaneous><DirBrackets>False</DirBrackets>\
            <InplaceRename>True</InplaceRename></Miscellaneous></doublecmd>";
        let doc = Document::parse(xml).unwrap();
        let mut out = crate::FilesView::default();
        files_view(doc.root_element(), &mut out);
        assert_eq!(out.size_format, "PERSFLOAT");
        assert_eq!(out.date_format, "dd.mm.yyyy hh:nn");
        assert!(out.natural_sorting && out.case_sensitive && !out.dir_brackets);
        assert_eq!(out.folders, crate::FolderSorting::LikeFiles);
        assert!(out.rename_selects_name && out.rename_on_click && out.rename_mouse_confirms);
    }

    #[test]
    fn log_options_are_bits() {
        let xml = "<Log Enabled=\"True\" Count=\"7\" LogFileWithDateInName=\"True\">\
            <FileName>%DC_CONFIG_PATH%/doublecmd.log</FileName><Options>66</Options></Log>";
        let read = log(Document::parse(xml).unwrap().root_element());
        assert!(read.enabled && read.date_in_name && read.file.is_empty());
        assert_eq!(read.keep_files, 7);
        assert!(read.delete && read.errors);
        assert!(!read.files && !read.folders && !read.successes && !read.programs);
        let all = log(Document::parse("<Log/>").unwrap().root_element());
        assert_eq!(all, crate::settings::Log::default());
    }

    #[test]
    fn tabs_go_through_a_file() {
        use crate::{PanelView, SavedSide, SavedTab, SavedTabs, TabLock};
        let tab = |path: &str| SavedTab {
            path: path.into(),
            ..SavedTab::default()
        };
        let tabs = SavedTabs {
            left: SavedSide {
                active: 1,
                tabs: vec![
                    tab("/home/a & b"),
                    SavedTab {
                        title: "<mine> \"x\"".into(),
                        lock: TabLock::Resets,
                        lock_path: "/srv".into(),
                        history: vec!["/a".into(), "/srv/b".into(), "/c".into()],
                        history_pos: 1,
                        sort: "size".into(),
                        descending: true,
                        column_set: "Mine".into(),
                        view: PanelView::Brief,
                        ..tab("/srv/b")
                    },
                ],
            },
            right: SavedSide {
                active: 0,
                tabs: vec![tab("sftp://me@host/x")],
            },
        };
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("t.tab");
        export_tabs_file(&file, &tabs).unwrap();
        assert_eq!(import_tabs_file(&file).unwrap(), tabs);
        // Another program's XML has no tabs; no XML is an error.
        fs::write(&file, "<doublecmd/>").unwrap();
        assert_eq!(import_tabs_file(&file).unwrap(), SavedTabs::default());
        fs::write(&file, "tabs").unwrap();
        assert!(import_tabs_file(&file).is_err());
        assert!(import_tabs_file(&dir.path().join("none.tab")).is_err());
    }

    #[test]
    fn colours_of_the_panels() {
        let import = |switches: &str, dark: &str| {
            let xml = format!("<doublecmd><Colors>{switches}</Colors></doublecmd>");
            let doc = Document::parse(&xml).unwrap();
            let json = format!(
                "{{ Styles : [ {{ Name : \"Light\", FilePanel : {{ ForeColor : -2147483640, \
                 MarkColor : 255, InactiveMarkColor : 128 }}, \
                 Path : {{ ActiveColor : -2147483635 }} }}, \
                 {{ Name : \"Dark\", FilePanel : {{ {dark} }} }} ] }}"
            );
            let file: ColorsFile = json5::from_str(&json).unwrap();
            panel_colors(doc.root_element(), &file.styles)
        };
        // Nothing changed upstream: nothing changes here.
        assert_eq!(
            import("<UseCursorBorder>False</UseCursorBorder>", ""),
            crate::PanelColors::default()
        );
        let changed = import(
            "<UseInactiveSelColor>True</UseInactiveSelColor>\
             <InactivePanelBrightness>80</InactivePanelBrightness>\
             <AllowOverColor>False</AllowOverColor>",
            "CursorColor : 16711680, CursorBorderColor : 1",
        );
        assert_eq!(changed.light.inactive_mark, Color::Rgb(128, 0, 0));
        assert_eq!(changed.dark.cursor, Color::Rgb(0, 0, 255));
        // Its switch is off.
        assert_eq!(changed.dark.cursor_border, Color::Default);
        assert_eq!(changed.inactive_brightness, 80);
        assert!(!changed.file_type_colors);
    }

    #[test]
    fn actions_by_file_type() {
        let xml = "<doublecmd><ExtensionAssociation>\
            <FileType><Name>Logs</Name><IconFile/><ExtensionList>LOG|out</ExtensionList>\
            <Actions><Action><Name>View</Name><Command>less</Command>\
            <Params>%p</Params></Action><Action><Name>Empty</Name></Action></Actions></FileType>\
            <FileType><Name>None</Name><ExtensionList>&lt;no extension&gt;</ExtensionList>\
            </FileType></ExtensionAssociation></doublecmd>";
        let doc = Document::parse(xml).unwrap();
        let types = file_types(doc.root_element());
        assert_eq!(types.len(), 2);
        assert_eq!(types[0].extensions, ["log", "out"]);
        assert_eq!(types[0].actions.len(), 1);
        assert_eq!(types[0].actions[0].params, "%p");
        assert!(types[1].extensions.is_empty());
    }

    #[test]
    fn languages() {
        assert_eq!(language_code("doublecmd.pt_BR.po"), Some("pt_BR"));
        assert_eq!(language_code("doublecmd.pot"), Some("en"));
        assert_eq!(language_code(""), None);
    }
}
