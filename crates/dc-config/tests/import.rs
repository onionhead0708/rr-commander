// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Import of a hand-made Double Commander configuration
//! (`tests/fixtures/dc`, written for these tests; no user data).

use std::path::Path;

use dc_config::{Align, Color, Settings, import_doublecmd};
use dc_core::options::PropertyErrors;
use dc_core::options::{DirExists, DuplicateRename, FileExists, Symlinks};

fn fixture() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/dc"))
}

#[test]
fn file_operations_are_imported() {
    let imported = import_doublecmd(fixture()).unwrap();
    let ops = &imported.settings.file_operations;
    assert_eq!(ops.buffer_size, 262_144);
    assert!(!ops.use_trash);
    assert!(ops.skip_errors);
    assert_eq!(ops.wipe_passes, 3);
    assert_eq!(ops.duplicate_rename, DuplicateRename::LikeWindows7);
    assert_eq!(ops.progress_kind, dc_config::ProgressKind::OperationsPanel);
    assert!(ops.process_comments);
    // Bits 0..=3, plus the two upstream adds for configs before version 17.
    let c = ops.confirmations;
    assert!(c.copy && c.move_ && c.delete && c.delete_to_trash);
    assert!(c.delete_read_only && c.delete_hidden_system);
    assert!(!c.verify_checksum && !c.test_archive);
    assert_eq!(ops.symlinks, Symlinks::DontFollow);
    assert!(ops.correct_links);
    assert_eq!(ops.file_exists, FileExists::OverwriteOlder);
    assert_eq!(ops.dir_exists, DirExists::Ask);
    assert_eq!(ops.property_errors, PropertyErrors::Ignore);
    assert!(!ops.check_free_space);
    let attrs = ops.copy_attributes();
    assert!(attrs.mode && attrs.times && attrs.ownership && !attrs.xattrs);
    assert!(ops.extract_overwrite);
    assert!(!ops.auto_copy_back);
    // "Delete" for existing directories is not offered.
    let ops_warnings: Vec<_> = imported
        .warnings
        .iter()
        .filter(|w| !w.starts_with("search template"))
        .collect();
    assert_eq!(ops_warnings.len(), 1, "{ops_warnings:?}");
    assert!(ops_warnings[0].contains("delete"));
}

#[test]
fn hotkeys_come_from_the_named_shortcut_file() {
    let hotkeys = import_doublecmd(fixture()).unwrap().settings.hotkeys;
    let summary: Vec<_> = hotkeys
        .iter()
        .map(|h| (h.form.as_str(), h.shortcuts.join(" "), h.command.as_str()))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("Main", "F5".into(), "cm_Copy"),
            ("Main", "Shift+F3".into(), "cm_View"),
            ("Main", "Ctrl+K Ctrl+D".into(), "cm_Delete"),
            ("Viewer", "Q".into(), "cm_ExitViewer"),
        ]
    );
    assert_eq!(hotkeys[1].params, vec!["cursor=1"]);
    assert_eq!(hotkeys[2].controls, vec!["Files Panel"]);
}

#[test]
fn view_options() {
    let settings = import_doublecmd(fixture()).unwrap().settings;
    assert_eq!(
        settings.brief_view,
        dc_config::BriefView {
            columns: dc_config::BriefWidth::FixedCount,
            fixed_width: 180,
            fixed_count: 3,
            align_extensions: true,
        }
    );
    assert_eq!(
        settings.thumbnails,
        dc_config::Thumbnails {
            width: 96,
            height: 64,
            save: false,
        }
    );
}

#[test]
fn columns_are_scaled_to_96_dpi() {
    let sets = import_doublecmd(fixture()).unwrap().settings.column_sets;
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0].name, "Default");
    assert_eq!(sets[0].file_system, "<General>");
    let cols: Vec<_> = sets[0]
        .columns
        .iter()
        .map(|c| (c.title.as_str(), c.width, c.align))
        .collect();
    assert_eq!(
        cols,
        vec![("Name", 325, Align::Left), ("Size", 70, Align::Right)]
    );
    assert_eq!(sets[0].columns[1].func, "[DC().GETFILESIZE{}]");
}

#[test]
fn file_colors_from_relaxed_json() {
    let colors = import_doublecmd(fixture()).unwrap().settings.file_colors;
    assert_eq!(colors.len(), 2);
    assert_eq!(colors[0].name, "Archives");
    assert_eq!(colors[0].masks, "*.zip;*.7z;*.tar.gz");
    assert_eq!(colors[0].light, Color::Rgb(255, 0, 0));
    assert_eq!(colors[0].dark, Color::Rgb(0, 0, 255));
    // One colour given: the dark style uses it too.
    assert_eq!(colors[1].light, Color::System(8));
    assert_eq!(colors[1].dark, Color::System(8));
    assert_eq!(colors[1].attributes, "d*");
}

#[test]
fn imported_settings_survive_a_toml_round_trip() {
    let settings = import_doublecmd(fixture()).unwrap().settings;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("sub/settings.toml");
    settings.save(&path).unwrap();
    assert_eq!(Settings::load(&path).unwrap(), settings);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("file-exists = \"overwrite-older\""), "{text}");
}

#[test]
fn missing_files_and_defaults() {
    let tmp = tempfile::tempdir().unwrap();
    assert_eq!(
        Settings::load(&tmp.path().join("none.toml")).unwrap(),
        Settings::default()
    );
    assert!(import_doublecmd(tmp.path()).is_err());
    // A config without shortcut or colour files still imports.
    std::fs::write(
        tmp.path().join("doublecmd.xml"),
        r#"<?xml version="1.0"?><doublecmd ConfigVersion="17"/>"#,
    )
    .unwrap();
    let imported = import_doublecmd(tmp.path()).unwrap();
    assert_eq!(imported.settings, Settings::default());
    assert_eq!(imported.warnings.len(), 1);
}

/// The developer's real configuration, when present: it must import
/// without error. Run with `--ignored`.
#[test]
#[ignore = "reads the user's own Double Commander configuration"]
fn the_installed_configuration_imports() {
    let Some(dir) = dc_config::doublecmd_config_dir().filter(|d| d.join("doublecmd.xml").exists())
    else {
        return;
    };
    let imported = import_doublecmd(&dir).unwrap();
    println!(
        "hotkeys {}, column sets {}, file colours {}, warnings {:?}",
        imported.settings.hotkeys.len(),
        imported.settings.column_sets.len(),
        imported.settings.file_colors.len(),
        imported.warnings
    );
    assert!(!imported.settings.hotkeys.is_empty());
}

#[test]
fn hotlist_is_imported() {
    use dc_config::{HotDir, HotSort, HotlistItem, WhereToAdd};
    let imported = import_doublecmd(fixture()).unwrap();
    let h = &imported.settings.hotlist;
    assert!(h.add_target && h.show_path);
    assert_eq!(h.where_to_add, WhereToAdd::Last);
    assert!(!h.show_only_valid_env);
    assert_eq!(h.filename_style, dc_config::FilenameStyle::RelativeTo);
    assert_eq!(h.relative_to, "$HOME");
    assert!(!h.relative_paths && h.relative_targets);
    assert_eq!(
        h.items,
        vec![
            HotlistItem::Dir(HotDir {
                name: "Home".into(),
                path: "$HOME".into(),
                ..Default::default()
            }),
            HotlistItem::Separator,
            HotlistItem::Menu {
                name: "Work".into(),
                items: vec![
                    HotlistItem::Dir(HotDir {
                        name: "Sources".into(),
                        path: "/src".into(),
                        target: "/build".into(),
                        path_sort: HotSort::ExtAscending,
                        target_sort: HotSort::Keep,
                    }),
                    HotlistItem::Command {
                        name: "Find".into(),
                        command: "cm_Search".into(),
                    },
                ],
            },
        ]
    );
}

#[test]
fn hotlist_in_localconfig_wins() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["doublecmd.xml", "keys.scf", "colors.json"] {
        std::fs::copy(fixture().join(name), dir.path().join(name)).unwrap();
    }
    std::fs::write(
        dir.path().join("localconfig.xml"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<doublecmd><DirectoryHotList><HotDir Name="Tmp" Path="/tmp"/></DirectoryHotList></doublecmd>"#,
    )
    .unwrap();
    let imported = import_doublecmd(dir.path()).unwrap();
    assert_eq!(imported.settings.hotlist.items.len(), 1);
}

#[test]
fn toolbar_is_imported() {
    use dc_config::{Button, SeparatorStyle, ToolItem};
    let toolbar = import_doublecmd(fixture()).unwrap().settings.toolbar;
    assert!(toolbar.enabled);
    assert!(!toolbar.flat);
    assert_eq!((toolbar.button_size, toolbar.icon_size), (32, 24));
    assert!(toolbar.show_captions);
    assert_eq!(
        toolbar.items,
        vec![
            ToolItem::Command {
                button: Button {
                    icon: "cm_refresh".into(),
                    id: "{EBD0B2F5-1323-41C7-85DD-20E916179671}".into(),
                    ..Button::default()
                },
                command: "cm_Refresh".into(),
                params: vec![],
            },
            ToolItem::Separator {
                style: SeparatorStyle::Separator
            },
            ToolItem::Command {
                button: Button {
                    icon: "cm_copy".into(),
                    hint: "Copy to trash".into(),
                    ..Button::default()
                },
                command: "cm_Delete".into(),
                params: vec!["trashcan=1".into(), "confirmation=0".into()],
            },
            ToolItem::Separator {
                style: SeparatorStyle::LineBreak
            },
            ToolItem::Program {
                button: Button {
                    text: "Top".into(),
                    icon: "utilities-system-monitor".into(),
                    ..Button::default()
                },
                command: "xterm".into(),
                params: "-e top".into(),
                start_path: "%D".into(),
            },
            ToolItem::Menu {
                button: Button {
                    text: "Tools".into(),
                    icon: "cm_options".into(),
                    ..Button::default()
                },
                items: vec![ToolItem::Command {
                    button: Button {
                        icon: "cm_search".into(),
                        ..Button::default()
                    },
                    command: "cm_Search".into(),
                    params: vec![],
                }],
            },
        ]
    );
}

#[test]
fn without_a_toolbar_node_the_default_bar_stays() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("doublecmd.xml"),
        r#"<?xml version="1.0"?><doublecmd ConfigVersion="17"><Toolbars><MiddleToolbar/></Toolbars></doublecmd>"#,
    )
    .unwrap();
    let toolbar = import_doublecmd(tmp.path()).unwrap().settings.toolbar;
    assert_eq!(toolbar, dc_config::Toolbar::default());
}

#[test]
fn favorite_tabs_are_imported() {
    use dc_config::{FavoriteItem, FavoriteWhere, SavedTab, TabLock, TabsTarget};
    let fav = import_doublecmd(fixture()).unwrap().settings.favorite_tabs;
    assert!(fav.use_restore_options);
    assert_eq!(fav.where_to_add, FavoriteWhere::Alphabetical);
    assert!(fav.config_after_save && !fav.config_after_resave);
    assert_eq!(fav.default_left_to, TabsTarget::Active);
    assert_eq!(fav.default_right_to, TabsTarget::Right);
    assert_eq!(fav.default_keep, TabsTarget::Both);
    assert!(fav.default_save_history);
    assert_eq!(fav.last(), Some(vec![0]));

    assert_eq!(fav.items.len(), 3);
    assert_eq!(fav.items[1], FavoriteItem::Separator);
    let work = fav.setup(&[0]).unwrap();
    assert_eq!(work.name, "Work");
    assert!(work.save_history);
    let left = &work.tabs.left;
    // The plugin tab is skipped; the active index still points at "src".
    assert_eq!(left.tabs.len(), 2);
    assert_eq!(left.active, 1);
    assert_eq!(
        left.tabs[0],
        SavedTab {
            path: "/srv/www".into(),
            title: "Web".into(),
            lock: TabLock::Locked,
            lock_path: "/srv/www".into(),
            history: vec!["/srv".into(), "/srv/www".into(), "/srv/www/html".into()],
            history_pos: 1,
            ..SavedTab::default()
        }
    );
    assert_eq!(left.tabs[1].path, "/home/u/src");
    assert_eq!(left.tabs[1].column_set, "Wide");
    assert_eq!(left.tabs[0].column_set, "");
    assert!(left.tabs[1].history.is_empty());
    assert_eq!(work.tabs.right.tabs[0].path, "/tmp");
    assert_eq!(left.tabs[0].view, dc_config::PanelView::Columns);
    assert_eq!(work.tabs.right.tabs[0].view, dc_config::PanelView::Brief);

    let FavoriteItem::Menu { name, items } = &fav.items[2] else {
        panic!("menu expected");
    };
    assert_eq!(name, "Projects");
    let FavoriteItem::Tabs(old) = &items[0] else {
        panic!("entry expected");
    };
    assert_eq!(
        (old.left_to, old.right_to, old.keep),
        (TabsTarget::Active, TabsTarget::Inactive, TabsTarget::Both)
    );
    assert_eq!(old.tabs.left.tabs[0].path, "/opt");
    assert!(old.tabs.right.tabs.is_empty());
}

#[test]
fn hotlist_files_are_read_and_written() {
    use dc_config::{HotlistItem, export_hotlist_file, import_hotlist_file};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("New Directory Hotlist.hotlist");
    // An upstream export, with an extra section and an unclosed menu.
    std::fs::write(
        &file,
        r#"<?xml version="1.0" encoding="UTF-8"?>
<doublecmd DCVersion="1.1.0">
  <Other><X/></Other>
  <DirectoryHotList>
    <HotDir Name="Home" Path="~/" PathSort="1"/>
    <HotDir Name="-Work" Path=""/>
    <HotDir Name="Src" Path="$HOME/src/" Target="/tmp"/>
  </DirectoryHotList>
</doublecmd>
"#,
    )
    .unwrap();
    let items = import_hotlist_file(&file).unwrap();
    assert_eq!(items.len(), 2);
    let HotlistItem::Menu { name, items: inner } = &items[1] else {
        panic!("menu expected");
    };
    assert_eq!(name, "Work");
    let HotlistItem::Dir(src) = &inner[0] else {
        panic!("entry expected");
    };
    assert_eq!(
        (src.path.as_str(), src.target.as_str()),
        ("$HOME/src", "/tmp")
    );

    let copy = dir.path().join("copy.hotlist");
    export_hotlist_file(&copy, &items).unwrap();
    assert_eq!(import_hotlist_file(&copy).unwrap(), items);
    assert!(import_hotlist_file(&dir.path().join("missing.hotlist")).is_err());
}

#[test]
fn search_templates_are_imported() {
    use dc_config::search::{SizeUnit, TimeUnit};
    let imported = import_doublecmd(fixture()).unwrap();
    let list = &imported.settings.search_templates;
    assert_eq!(list.len(), 2);
    let logs = &list[0];
    assert_eq!(logs.name, "Recent logs");
    assert_eq!(logs.start_path, "/var/log");
    assert_eq!(
        (logs.masks.as_str(), logs.exclude_dirs.as_str()),
        ("*.log", "old")
    );
    assert_eq!(logs.depth, Some(2));
    assert!(logs.partial_names && logs.archives && !logs.regex_names);
    assert_eq!(logs.attributes, "r+");
    // A decimal comma, a date with time, a date without.
    assert_eq!(logs.date_from, "2026-01-02 18:00");
    assert_eq!(logs.date_to, "2026-01-08");
    assert_eq!(logs.newer_than, Some(3));
    assert_eq!(logs.newer_than_unit, TimeUnit::Week);
    assert_eq!((logs.size_from, logs.size_to), (Some(10), None));
    assert_eq!(logs.size_unit, SizeUnit::Kilo);
    assert_eq!(logs.find_text.as_deref(), Some("error"));
    assert_eq!(logs.replace_text, None);
    assert!(logs.case_sensitive);
    assert_eq!(logs.encodings, "utf-8|utf-16le");
    assert_eq!(logs.duplicates, None);
    assert_eq!(logs.content_plugins, None);

    let twins = &list[1];
    assert_eq!(twins.depth, None);
    assert_eq!(twins.date_from, "", "a time without a date is dropped");
    let dups = twins.duplicates.unwrap();
    assert!(dups.size && dups.hash && !dups.name && !dups.content);
    let plugins = twins.content_plugins.as_ref().unwrap();
    assert_eq!(plugins[0].plugin, "audioinfo");
    assert_eq!(plugins[0].value, "Bach");
    assert!(!twins.content_plugins_all);
    assert!(
        imported
            .warnings
            .iter()
            .any(|w| w.contains("Twins") && w.contains("time of day"))
    );
}

#[test]
fn multi_rename_presets_and_options_are_imported() {
    use dc_config::rename::{ExitModified, LaunchBehavior, LogMode};
    let imported = import_doublecmd(fixture()).unwrap();
    let m = &imported.settings.multi_rename;
    assert_eq!(m.invalid_char, "_");
    assert_eq!(m.launch, LaunchBehavior::LastPreset);
    assert_eq!(m.exit_modified, ExitModified::Ask);
    assert_eq!(m.log_mode, LogMode::AppendSame);
    assert_eq!(m.log_file, "$DC_CONFIG_PATH/renames.log");
    assert!(m.daily_log_dir && m.full_path_in_log);
    assert_eq!(m.last_preset, "Photos");
    assert_eq!(m.last_used.as_ref().unwrap().name_mask, "[N]_old");
    // "photos" repeats "Photos" and is dropped, as upstream.
    assert_eq!(m.presets.len(), 2);
    let p = &m.presets[0];
    assert_eq!(p.name, "Photos");
    assert_eq!(p.name_mask, "[YYYY]-[MM]-[DD]_[C]");
    assert_eq!((p.name_style, p.ext_style), (2, 1));
    assert_eq!((p.find.as_str(), p.replace.as_str()), ("IMG|DSC", "P"));
    assert!(!p.include_ext && !p.regex && p.use_substitutions && p.case_sensitive);
    assert_eq!(
        (p.counter_start.as_str(), p.counter_step.as_str()),
        ("10", "5")
    );
    assert_eq!(p.counter_width, 3, "upstream stores the list index");
    assert!(p.log && p.log_append);
    assert_eq!(p.log_file, "/tmp/photos.log");
    let old = &m.presets[1];
    assert_eq!((old.find.as_str(), old.replace.as_str()), ("a", "b"));
    assert!(old.include_ext, "upstream's default");
    assert_eq!(old.counter_width, 1);
}

#[test]
fn differ_is_imported() {
    let imported = import_doublecmd(fixture()).unwrap();
    let d = &imported.settings.differ;
    assert!(d.enabled && !d.run_in_terminal);
    assert_eq!(d.path, "/usr/bin/meld");
    assert_eq!(d.parameters, "--newtab");
}

#[test]
fn archive_plugins_are_imported() {
    let imported = import_doublecmd(fixture()).unwrap();
    let plugins = &imported.settings.plugins.archives;
    let got: Vec<_> = plugins
        .iter()
        .map(|p| (p.extension.as_str(), p.enabled, p.path.as_str(), p.flags))
        .collect();
    assert_eq!(
        got,
        [
            ("deb", true, "/opt/plugins/deb.wcx", 4),
            ("cpio", false, "/opt/plugins/cpio.wcx", 4),
            ("rar", true, "/opt/plugins/unrar.wcx", 607),
            ("b64", true, "/opt/plugins/base64.wcx", 0),
        ]
    );
}

#[test]
fn file_system_plugins_are_imported() {
    let imported = import_doublecmd(fixture()).unwrap();
    let got: Vec<_> = imported
        .settings
        .plugins
        .file_systems
        .iter()
        .map(|p| (p.name.as_str(), p.enabled, p.path.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            ("FTP_ all", true, "/opt/plugins/ftp.wfx"),
            ("Windows Network", false, "/opt/plugins/samba.wfx"),
        ]
    );
}

#[test]
fn search_plugins_are_imported() {
    let plugins = import_doublecmd(fixture()).unwrap().settings.plugins;
    let [locate] = &plugins.search[..] else {
        panic!("{:?}", plugins.search)
    };
    assert_eq!(locate.path, "/opt/plugins/dsxlocate.dsx");
    assert_eq!(locate.label(), "Locate (asks a database)");
    for name in ["locate", "LOCATE (asks a database)"] {
        assert_eq!(plugins.search_plugin(name), Some(locate));
    }
    assert_eq!(plugins.search_plugin("Locate (other)"), None);
}

#[test]
fn content_plugins_are_imported() {
    let plugins = import_doublecmd(fixture()).unwrap().settings.plugins;
    let got: Vec<_> = plugins
        .enabled_content()
        .into_iter()
        .map(|p| (p.name.as_str(), p.path.as_str(), p.detect.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            (
                "audioinfo",
                "/opt/plugins/audioinfo.wdx",
                r#"(EXT="MP3") | (EXT="OGG")"#
            ),
            ("textline", "/opt/plugins/textline.lua", ""),
        ]
    );
}

/// A `doublecmd.xml` of `body` in a fresh directory.
fn config_with(body: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <doublecmd DCVersion=\"1.1.0\" ConfigVersion=\"17\">{body}</doublecmd>"
    );
    std::fs::write(dir.path().join("doublecmd.xml"), xml).unwrap();
    dir
}

#[test]
fn viewer_and_editor_are_imported() {
    let dir = config_with(
        "<Tools>\
           <Viewer Enabled=\"True\"><Path>less</Path><Parameters>-N</Parameters>\
             <RunInTerminal>True</RunInTerminal><KeepTerminalOpen>False</KeepTerminalOpen></Viewer>\
           <Editor Enabled=\"False\"><Path>/usr/bin/vim</Path><Parameters></Parameters>\
             <RunInTerminal>True</RunInTerminal><KeepTerminalOpen>True</KeepTerminalOpen></Editor>\
         </Tools>",
    );
    let s = import_doublecmd(dir.path()).unwrap().settings;
    assert!(s.viewer.enabled && s.viewer.run_in_terminal && !s.viewer.keep_terminal_open);
    assert_eq!(
        (s.viewer.path.as_str(), s.viewer.parameters.as_str()),
        ("less", "-N")
    );
    assert!(!s.editor.enabled && s.editor.run_in_terminal && s.editor.keep_terminal_open);
    assert_eq!(s.editor.path, "/usr/bin/vim");
    assert!(!s.differ.enabled, "no Differ node: our default");
}

#[test]
fn terminal_commands_are_imported_and_upstream_defaults_dropped() {
    let dir = config_with(
        "<Behaviours>\
           <JustRunTerminal>konsole</JustRunTerminal><JustRunTermParams>--workdir %D</JustRunTermParams>\
           <RunInTerminalCloseCmd>xterm</RunInTerminalCloseCmd>\
           <RunInTerminalCloseParams>-e sh -c '{command}'</RunInTerminalCloseParams>\
           <RunInTerminalStayOpenCmd>foot</RunInTerminalStayOpenCmd>\
           <RunInTerminalStayOpenParams>-H sh -c '{command}'</RunInTerminalStayOpenParams>\
         </Behaviours>",
    );
    let t = import_doublecmd(dir.path()).unwrap().settings.terminal;
    assert_eq!(t.just_run.command, "konsole");
    assert_eq!(t.just_run.parameters, "--workdir %D");
    assert_eq!(
        t.run_and_close,
        Default::default(),
        "upstream's xterm default"
    );
    assert_eq!(t.run_and_stay_open.command, "foot");
    assert_eq!(t.run_and_stay_open.parameters, "-H sh -c '{command}'");

    // Upstream writes its defaults out; all of them import as empty.
    let dir = config_with(
        "<Behaviours>\
           <JustRunTerminal>xterm</JustRunTerminal><JustRunTermParams/>\
           <RunInTerminalCloseCmd>xterm</RunInTerminalCloseCmd>\
           <RunInTerminalCloseParams>-e sh -c '{command}'</RunInTerminalCloseParams>\
           <RunInTerminalStayOpenCmd>xterm</RunInTerminalStayOpenCmd>\
           <RunInTerminalStayOpenParams>-e sh -c '\"{command}\"; echo -n Press ENTER to exit... ; read a'</RunInTerminalStayOpenParams>\
         </Behaviours>",
    );
    let t = import_doublecmd(dir.path()).unwrap().settings.terminal;
    assert_eq!(t, Default::default());

    // macOS defaults, and a command with its parameters missing.
    let dir = config_with(
        "<Behaviours>\
           <JustRunTerminal>/Applications/Utilities/Terminal.app</JustRunTerminal>\
           <JustRunTermParams>%d0</JustRunTermParams>\
           <RunInTerminalStayOpenCmd>%COMMANDER_PATH%/scripts/terminal.sh</RunInTerminalStayOpenCmd>\
           <RunInTerminalStayOpenParams>'{command}'</RunInTerminalStayOpenParams>\
           <RunInTerminalCloseCmd>alacritty</RunInTerminalCloseCmd>\
         </Behaviours>",
    );
    let t = import_doublecmd(dir.path()).unwrap().settings.terminal;
    assert_eq!(t.just_run, Default::default());
    assert_eq!(t.run_and_stay_open, Default::default());
    assert_eq!(t.run_and_close.command, "alacritty");
}

#[test]
fn fonts_are_imported() {
    let font = |place: &str, name: &str, size: i32, style: i32| {
        format!(
            "<{place}><Name>{name}</Name><Size>{size}</Size><Style>{style}</Style>\
             <Quality>0</Quality></{place}>"
        )
    };
    let body = format!(
        "<Fonts>{}{}{}{}{}{}</Fonts>",
        font("Main", "default", 10, 1),
        font("PathEdit", "DejaVu Sans Mono", 11, 0),
        font("FunctionButtons", "default", 12, 3),
        font("StatusBar", "default", 0, 2),
        font("SearchResults", "Noto Sans", 9, 1),
        font("TreeViewMenu", "default", 10, 0),
    );
    let dir = config_with(&body);
    let f = import_doublecmd(dir.path()).unwrap().settings.fonts;
    assert_eq!(f.main, Default::default(), "upstream's default: ours");
    assert_eq!(f.path_edit.name, "DejaVu Sans Mono");
    assert_eq!(f.path_edit.size, 11.0);
    assert!(!f.path_edit.bold && !f.path_edit.italic);
    let b = &f.function_buttons;
    assert!(b.name.is_empty() && b.size == 12.0 && b.bold && b.italic);
    let s = &f.status_bar;
    assert!(s.name.is_empty() && s.size == 0.0 && !s.bold && s.italic);
    assert_eq!(f.search_results.name, "Noto Sans");
    assert!(f.search_results.bold);
    assert_eq!(f.tree_view_menu, Default::default());

    // Before config version 11 upstream ignores SearchResults.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("doublecmd.xml"),
        format!("<doublecmd ConfigVersion=\"10\">{body}</doublecmd>"),
    )
    .unwrap();
    let f = import_doublecmd(dir.path()).unwrap().settings.fonts;
    assert_eq!(f.search_results, Default::default());
    assert_eq!(f.path_edit.name, "DejaVu Sans Mono");
}

#[test]
fn ignore_list_is_imported_from_its_file() {
    let imported = import_doublecmd(fixture()).unwrap();
    let list = &imported.settings.ignore_list;
    assert!(list.enabled);
    assert_eq!(list.masks, ["*.bak;*~", "node_modules/", "/tmp/secret"]);
}

#[test]
fn quick_search_options_are_imported() {
    let q = import_doublecmd(fixture()).unwrap().settings.quick_search;
    assert!(!q.match_beginning && q.match_ending && q.case_sensitive);
    assert_eq!(q.items, dc_config::QuickItems::Files);
    assert!(!q.filter_auto_hide);
}

#[test]
fn layout_is_imported() {
    let l = import_doublecmd(fixture()).unwrap().settings.layout;
    assert!(l.folder_tree);
    assert!(!l.command_line && !l.short_free_space && !l.drive_button);
    assert!(l.drive_bar && !l.two_drive_bars);
    assert!(
        l.main_menu && l.status_bar,
        "missing values keep the defaults"
    );
}

#[test]
fn misc_is_imported() {
    let m = import_doublecmd(fixture()).unwrap().settings.misc;
    assert!(m.go_to_root && m.path_in_title);
}

#[test]
fn session_switches_are_imported() {
    let s = import_doublecmd(fixture()).unwrap().settings.session;
    assert!(!s.tabs && !s.history && s.window);
}

#[test]
fn histories_are_imported() {
    let h = import_doublecmd(fixture()).unwrap().histories;
    assert_eq!(h.folders, ["/home/me/src/", "/"]);
    assert_eq!(h.commands, ["make -j \"4\"", "ls -l"]);
    assert_eq!(h.masks, ["*.pas;*.inc"]);
    assert_eq!(
        (h.search.masks, h.search.text),
        (h.masks, vec!["TODO".into()])
    );
}

#[test]
fn behavior_and_tooltips_are_imported() {
    let s = import_doublecmd(fixture()).unwrap().settings;
    assert_eq!(s.behavior.hidden_drives, "/snap/*;/dev/loop*");
    assert!(!s.tooltips.files);
}
