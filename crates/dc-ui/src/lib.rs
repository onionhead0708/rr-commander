// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The dblcmdr application (PLAN.md §7, Phase 2): GPUI views over the
//! headless core.

mod about;
pub mod actions;
mod archivers_page;
pub mod archives;
mod buttons;
mod captions;
mod chrome;
pub mod colors;
pub mod columns;
mod columns_editor;
mod command_list;
pub(crate) mod compare;
pub mod config;
pub mod content;
mod context_menu;
pub mod copies;
mod dialog;
pub mod drag;
mod drive_bar;
mod favorites;
mod favorites_editor;
mod file_box;
pub mod file_systems;
mod file_tools;
mod file_types_page;
mod find;
mod folder_tree;
mod folder_views;
mod fonts;
pub mod format;
mod git;
mod git_actions;
mod git_bar;
mod git_branch;
mod git_commit;
mod git_history;
mod git_merge;
mod git_more;
mod git_remote;
mod git_stash;
mod git_tree;
mod history;
mod hotkeys_page;
mod hotlist;
mod hotlist_tools;
pub mod i18n;
pub mod icons;
pub mod keymap;
mod line_icons;
pub mod location;
mod log_file;
mod main_menu_bar;
mod menubar;
pub mod model;
mod more_commands;
mod multirename;
mod network;
mod network_window;
mod operations;
pub mod ops;
mod options;
pub mod panel;
mod panel_colors;
mod panel_colors_page;
mod panel_preview;
mod pick_list;
mod plugin_prompts;
mod plugins_editor;
mod progress_window;
mod properties;
mod quick_view;
mod scripts;
mod search_tree;
mod select_form;
mod stash;
mod style;
mod sync_dirs;
mod tab_files;
mod thumbs;
mod toolbar;
mod toolbar_editor;
mod transfer_options;
mod trash_view;
mod window_place;
pub mod workspace;

/// The name people see (ADR-000158). The program, its files and its
/// settings folder are called `dblcmdr`.
pub const APP_NAME: &str = "RR Commander";

use std::path::PathBuf;

use gpui::{App, AppContext as _};
use gpui_component::Root;

use crate::{config::Config, location::Location, workspace::Workspace};

/// Command-line options.
#[derive(Debug, Default)]
pub struct Options {
    /// Start directory of the left panel.
    pub left: Option<PathBuf>,
    /// Start directory of the right panel.
    pub right: Option<PathBuf>,
    /// Import Double Commander's configuration from this directory.
    pub import_doublecmd: Option<PathBuf>,
}

impl Options {
    /// `dblcmdr [--import-doublecmd[=DIR]] [LEFT [RIGHT]]`.
    pub fn parse(args: impl IntoIterator<Item = std::ffi::OsString>) -> anyhow::Result<Self> {
        let mut options = Self::default();
        for arg in args {
            let text = arg.to_string_lossy();
            if let Some(rest) = text.strip_prefix("--import-doublecmd") {
                let dir = match rest.strip_prefix('=') {
                    Some(dir) => PathBuf::from(dir),
                    None if rest.is_empty() => dc_config::doublecmd_config_dir()
                        .ok_or_else(|| anyhow::anyhow!("no Double Commander directory"))?,
                    None => anyhow::bail!("unknown option {text}"),
                };
                options.import_doublecmd = Some(dir);
            } else if text.starts_with("--") {
                anyhow::bail!(
                    "unknown option {text}\nusage: dblcmdr [--import-doublecmd[=DIR]] [LEFT [RIGHT]]"
                );
            } else if options.left.is_none() {
                options.left = Some(arg.into());
            } else if options.right.is_none() {
                options.right = Some(arg.into());
            } else {
                anyhow::bail!("too many arguments");
            }
        }
        Ok(options)
    }
}

/// Runs the application.
pub fn run(options: Options) -> anyhow::Result<()> {
    let Options {
        left,
        right,
        import_doublecmd,
    } = options;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let given = [left.is_some(), right.is_some()];
    let cwd = std::env::current_dir()?;
    let left = std::path::absolute(left.unwrap_or_else(|| cwd.clone()))?;
    let right = std::path::absolute(right.unwrap_or_else(|| location::home_dir().unwrap_or(cwd)))?;
    let (config, note) = Config::load(import_doublecmd);
    let tabs_file = config.path.as_deref().map(dc_config::tabs_file);
    let open_tabs = tabs_file.as_deref().and_then(|file| {
        dc_config::OpenTabs::load(file).unwrap_or_else(|err| {
            tracing::warn!("open tabs: {err}");
            None
        })
    });
    let histories = config.path.as_deref().map(dc_config::history_file);
    let histories = histories
        .map(|file| dc_config::Histories::load(&file))
        .transpose()
        .unwrap_or_else(|err| {
            tracing::warn!("histories: {err}");
            None
        })
        .unwrap_or_default()
        .kept(&config.settings.session);
    i18n::init(&config.settings.language);
    format::configure(&config.settings.files_view);
    archives::configure(&config);
    file_systems::configure(&config);
    git_tree::configure(&config);
    content::configure(&config);
    drag::init();
    log_file::configure(&config);
    log_file::started();

    // Icons of gpui-component (title bar buttons and other widgets).
    gpui_platform::application()
        .with_assets(gpui_kit_assets::Assets)
        .run(move |cx: &mut App| {
            gpui_component::init(cx);
            let hotkeys = if config.settings.hotkeys.is_empty() {
                keymap::default_hotkeys()
            } else {
                config.settings.hotkeys.clone()
            };
            if let Some(settings) = config.path.as_deref() {
                cx.set_global(folder_views::FolderStore::load(Some(
                    dc_config::folders_file(settings),
                )));
            }
            cx.set_global(config);
            cx.observe_global::<Config>(|cx| git_tree::configure(Config::get(cx)))
                .detach();
            keymap::install(cx, &hotkeys);
            menubar::install(cx);
            style::dress_new_windows(cx);

            // `[session] window` off: the default size and place.
            let place = open_tabs
                .as_ref()
                .filter(|_| Config::get(cx).settings.session.window)
                .and_then(|open| open.window.as_ref());
            let opened = cx.open_window(window_place::window_options(place, cx), |window, cx| {
                window.set_window_title(APP_NAME);
                // Read our private format on drops, to recognise our drags.
                window.set_platform_drop_formats(drag::drop_formats());
                style::apply(window, cx);
                style::follow_system(window, cx);
                let workspace = cx.new(|cx| {
                    let mut workspace =
                        Workspace::new(Location::Local(left), Location::Local(right), window, cx);
                    if let Some(file) = tabs_file {
                        workspace.keep_tabs(file, open_tabs, histories, given, window, cx);
                    }
                    workspace.start(window, cx);
                    if let Some(note) = note {
                        workspace.show_message(note, cx);
                    }
                    workspace
                });
                let weak = workspace.downgrade();
                window.on_window_should_close(cx, move |window, cx| {
                    let exit = weak
                        .update(cx, |this, cx| this.may_exit(window, cx))
                        .unwrap_or(true);
                    // As `cm_Exit`: other windows do not stay behind. The
                    // end of the program closes this one: closed now,
                    // its tabs could not be saved any more.
                    if exit {
                        cx.quit();
                    }
                    false
                });
                cx.new(|cx| Root::new(workspace, window, cx))
            });
            if let Err(err) = opened {
                tracing::error!("cannot open window: {err:#}");
                cx.quit();
            }
        });
    Ok(())
}
