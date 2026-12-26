// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Configuration of plugins (`cm_ConfigPlugins`, `cm_AddPlugin`): upstream's
//! options pages `foptionsplugins{wcx,wfx,wdx,dsx}.pas` and the Tweak dialog
//! (`ftweakplugin.pas`, `doublecmd/src`) in one window. Works on a copy,
//! saved with Save. A plugin is loaded in a helper process before it is
//! added.

use std::{
    ops::Range,
    path::{Path, PathBuf},
    time::Duration,
};

use dc_config::{
    ArchivePlugin, ContentPlugin, FileSystemPlugin, PluginKind, Plugins, SearchPlugin, free_name,
    parse_extensions, repair_name,
};
use dc_core::Control;
use dc_plugins::{
    PackerCaps, PluginError, WcxPlugin,
    dsx::DsxPlugin,
    wdx::{DetectString, WdxPlugin, WdxSession},
    wfx::WfxPlugin,
};
use gpui::{
    AppContext as _, BorrowAppContext as _, ClickEvent, Context, Entity, FocusHandle, KeyDownEvent,
    PathPromptOptions, Render, SharedString, Subscription, UniformListScrollHandle, WeakEntity,
    Window, div, prelude::*, px, size, uniform_list,
};
use gpui_component::{
    ActiveTheme as _, Root, TitleBar,
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
};

use crate::{
    actions::param,
    buttons::{ButtonIcon, ButtonRow, icon_button},
    config::Config,
    dialog::button,
    i18n::{tr, trf},
    location::{Location, off_ui},
    workspace::Workspace,
};

/// How long a plugin may take to load before it counts as broken.
const CHECK_LIMIT: Duration = Duration::from_secs(15);

/// What the settings say an archive plugin can do, as far as it is used.
const CAPS: [(PackerCaps, &str); 5] = [
    (PackerCaps::NEW, "Create new archives"),
    (PackerCaps::MODIFY, "Add files to archives"),
    (PackerCaps::DELETE, "Delete files in archives"),
    (PackerCaps::MULTIPLE, "Several files in one archive"),
    (PackerCaps::HIDE, "Enter opens the file, not the archive"),
];

fn page_title(kind: PluginKind) -> &'static str {
    match kind {
        PluginKind::Archive => tr("Archives (WCX)"),
        PluginKind::FileSystem => tr("File systems (WFX)"),
        PluginKind::Content => tr("Content (WDX)"),
        PluginKind::Search => tr("Search (DSX)"),
    }
}

fn about(kind: PluginKind) -> &'static str {
    match kind {
        PluginKind::Archive => tr(
            "Open more kinds of archives. Zip, tar and 7z need no plugin. If several \
             have one extension, the upper one is used.",
        ),
        PluginKind::FileSystem => tr("Folders of wfx://, the list of file system plugins."),
        PluginKind::Content => tr(
            "More about files, for columns, Find Files and Multi-Rename, which use \
             the plugin's name: after renaming it here, change them too.",
        ),
        PluginKind::Search => tr("Find files without reading the folders, in Find Files."),
    }
}

/// What a plugin said when it was loaded.
struct Checked {
    /// `GetPackerCaps`
    caps: PackerCaps,
    /// The name a file system plugin suggests.
    name: Option<String>,
    /// For the user.
    summary: String,
}

/// Loads the plugin `path` in a helper process. Blocking.
fn check(
    kind: PluginKind,
    path: &Path,
    config_dir: &Path,
    control: &Control,
) -> Result<Checked, PluginError> {
    std::fs::create_dir_all(config_dir)?;
    let (path, config_dir) = (path.to_owned(), config_dir.to_owned());
    let mut checked = Checked {
        caps: PackerCaps::empty(),
        name: None,
        summary: tr("The plugin works.").into(),
    };
    match kind {
        PluginKind::Archive => {
            let info = WcxPlugin::new(path, config_dir).info(control)?;
            checked.caps = info.caps;
            let can: Vec<String> = (CAPS.iter())
                .filter(|(cap, _)| info.caps.contains(*cap))
                .map(|(_, text)| tr(text).to_lowercase())
                .collect();
            checked.summary = if can.is_empty() {
                tr("The plugin works. It only reads archives.").into()
            } else {
                trf!("The plugin works. It says: {}.", can.join(", "))
            };
        }
        PluginKind::FileSystem => {
            let info = WfxPlugin::new(path, config_dir, "").info(control)?;
            checked.name = info.root_name;
        }
        PluginKind::Content => {
            let session = WdxSession::new(WdxPlugin::new(path, config_dir));
            let info = session.info(control)?;
            let fields: Vec<&str> = info.fields.iter().map(|f| f.name.as_str()).collect();
            let files = match info.detect.as_str() {
                "" => "all files",
                detect => detect,
            };
            checked.summary = trf!(
                "The plugin works. Fields: {}. For {files}.",
                fields.join(", "),
                files
            );
        }
        PluginKind::Search => DsxPlugin::new(path, config_dir).check(control)?,
    }
    Ok(checked)
}

impl Workspace {
    /// `cm_ConfigPlugins`: opens the window (or raises it).
    pub(crate) fn open_plugins_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(gpui::AnyWindowHandle, WeakEntity<PluginsEditor>)> {
        if let Some((handle, editor)) = &self.plugins_editor
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return Some((*handle, editor.clone()));
        }
        let workspace = cx.entity().downgrade();
        let main_window = window.window_handle();
        let plugins = Config::get(cx).settings.plugins.clone();
        let bounds = gpui::Bounds::centered(None, size(px(980.0), px(600.0)), cx);
        let mut editor = None;
        let opened = cx.open_window(
            crate::chrome::window_options(bounds, size(px(820.0), px(480.0))),
            |window, cx| {
                window.set_window_title(tr("Plugins — RR Commander"));
                let view =
                    cx.new(|cx| PluginsEditor::new(workspace, main_window, plugins, window, cx));
                view.update(cx, |this, cx| {
                    this.select(Some(0), window, cx);
                    window.focus(&this.focus, cx);
                });
                editor = Some(view.downgrade());
                cx.new(|cx| Root::new(view, window, cx))
            },
        );
        match (opened, editor) {
            (Ok(handle), Some(editor)) => self.plugins_editor = Some((handle.into(), editor)),
            (Err(err), _) => tracing::error!("cannot open the Plugins window: {err:#}"),
            _ => {}
        }
        self.plugins_editor.clone()
    }

    /// `cm_AddPlugin`: with `file=` (and `type=`), or just a file name, adds
    /// it in the window, else asks for one.
    pub(crate) fn add_plugin(
        &mut self,
        params: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kind = param(params, "type").and_then(PluginKind::from_extension);
        let file = param(params, "file")
            .or_else(|| params.first().map(String::as_str))
            .map(|file| file.trim_matches('"').to_owned())
            .filter(|file| !file.is_empty() && !file.starts_with("type="));
        let file = file.map(|file| match self.active_panel().read(cx).location() {
            Location::Local(dir) if !file.starts_with(['%', '~', '$']) => {
                dir.join(file).display().to_string()
            }
            _ => file,
        });
        let Some((handle, editor)) = self.open_plugins_editor(window, cx) else {
            return;
        };
        handle
            .update(cx, |_, window, cx| {
                editor
                    .update(cx, |this, cx| match file {
                        Some(file) => this.add_file(file, kind, window, cx),
                        None => this.browse(window, cx),
                    })
                    .ok();
            })
            .ok();
    }

    /// The configured plugins changed: the panels show it.
    fn plugins_changed(&mut self, cx: &mut Context<Self>) {
        let config = Config::get(cx);
        crate::archives::configure(config);
        crate::file_systems::configure(config);
        crate::content::configure(config);
        drop(crate::content::preload());
        for panel in self.all_panels() {
            panel.update(cx, |panel, cx| {
                let gone = (panel.location().plugin())
                    .filter(|name| !name.is_empty())
                    .is_some_and(|name| crate::file_systems::configured_name(name).is_none());
                if gone {
                    panel.navigate(Location::plugin_list(), None, cx);
                } else {
                    panel.reload_values(cx);
                }
            });
        }
    }
}

/// The window.
pub struct PluginsEditor {
    focus: FocusHandle,
    workspace: WeakEntity<Workspace>,
    main_window: gpui::AnyWindowHandle,
    plugins: Plugins,
    page: PluginKind,
    /// A row of the page; archive plugins have one for each file.
    selected: Option<usize>,
    /// Which extension of an archive plugin the check boxes are about.
    extension: String,
    path: Entity<InputState>,
    name: Entity<InputState>,
    /// The detect string or the description.
    extra: Entity<InputState>,
    /// Extensions to add.
    new_extensions: Entity<InputState>,
    /// The file to add.
    new_file: Entity<InputState>,
    /// The fields are being filled in, not typed in.
    loading: bool,
    /// The plugin being loaded; another one stops it.
    checking: Option<Control>,
    /// What to say, and whether it is bad news.
    status: Option<(String, bool)>,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl Drop for PluginsEditor {
    fn drop(&mut self) {
        if let Some(control) = &self.checking {
            control.cancel();
        }
    }
}

/// A row of the list.
struct Row {
    enabled: bool,
    name: String,
    details: String,
}

fn stem(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

impl PluginsEditor {
    fn new(
        workspace: WeakEntity<Workspace>,
        main_window: gpui::AnyWindowHandle,
        plugins: Plugins,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = Vec::new();
        let mut field = |hint: &'static str,
                         enter: fn(&mut Self, &mut Window, &mut Context<Self>),
                         cx: &mut Context<Self>| {
            let state = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
            subscriptions.push(cx.subscribe_in(
                &state,
                window,
                move |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => this.store_fields(cx),
                    InputEvent::PressEnter { .. } => enter(this, window, cx),
                    _ => {}
                },
            ));
            state
        };
        Self {
            focus: cx.focus_handle(),
            workspace,
            main_window,
            plugins,
            page: PluginKind::Archive,
            selected: None,
            extension: String::new(),
            path: field("", |_, _, _| {}, cx),
            name: field("", |_, _, _| {}, cx),
            extra: field("", |_, _, _| {}, cx),
            new_extensions: field("rar, r00", Self::add_extensions, cx),
            new_file: field("a .wcx, .wfx, .wdx, .lua or .dsx file", Self::add_typed, cx),
            loading: false,
            checking: None,
            status: None,
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    fn rows(&self) -> Vec<Row> {
        let p = &self.plugins;
        match self.page {
            PluginKind::Archive => (p.archive_files().into_iter())
                .map(|file| {
                    let own = || p.archives.iter().filter(|p| p.path == file);
                    let extensions: Vec<&str> = own().map(|p| p.extension.as_str()).collect();
                    Row {
                        enabled: own().any(|p| p.enabled),
                        name: stem(file),
                        details: extensions.join(" "),
                    }
                })
                .collect(),
            PluginKind::FileSystem => (p.file_systems.iter())
                .map(|p| Row {
                    enabled: p.enabled,
                    name: p.name.clone(),
                    details: p.path.clone(),
                })
                .collect(),
            PluginKind::Content => (p.content.iter())
                .map(|p| Row {
                    enabled: p.enabled,
                    name: p.name.clone(),
                    details: p.path.clone(),
                })
                .collect(),
            PluginKind::Search => (p.search.iter())
                .map(|p| Row {
                    enabled: p.enabled,
                    name: p.label(),
                    details: p.path.clone(),
                })
                .collect(),
        }
    }

    /// The file of the selected archive plugin.
    fn archive_file(&self) -> Option<String> {
        let files = self.plugins.archive_files();
        Some((*files.get(self.selected?)?).to_owned())
    }

    /// The entry of the selected archive plugin for the chosen extension.
    fn archive_entry(&mut self) -> Option<&mut ArchivePlugin> {
        let file = self.archive_file()?;
        let extension = self.extension.clone();
        (self.plugins.archives.iter_mut()).find(|p| p.path == file && p.extension == extension)
    }

    fn say(&mut self, text: impl Into<String>, bad: bool, cx: &mut Context<Self>) {
        self.status = Some((text.into(), bad));
        cx.notify();
    }

    fn show_page(&mut self, page: PluginKind, window: &mut Window, cx: &mut Context<Self>) {
        self.page = page;
        self.select(Some(0), window, cx);
        window.focus(&self.focus, cx);
    }

    /// Shows the row `index`, or the last one.
    fn select(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.rows().len().checked_sub(1);
        self.selected = index.zip(last).map(|(index, last)| index.min(last));
        let p = &self.plugins;
        let [path, name, extra] = self
            .selected
            .and_then(|i| match self.page {
                PluginKind::Archive => {
                    let file = (*p.archive_files().get(i)?).to_owned();
                    Some([file, String::new(), String::new()])
                }
                PluginKind::FileSystem => {
                    let p = p.file_systems.get(i)?;
                    Some([p.path.clone(), p.name.clone(), String::new()])
                }
                PluginKind::Content => {
                    let p = p.content.get(i)?;
                    Some([p.path.clone(), p.name.clone(), p.detect.clone()])
                }
                PluginKind::Search => {
                    let p = p.search.get(i)?;
                    Some([p.path.clone(), p.name.clone(), p.description.clone()])
                }
            })
            .unwrap_or_default();
        self.extension = (p.archives.iter())
            .find(|p| p.path == path)
            .map(|p| p.extension.clone())
            .unwrap_or_default();
        self.loading = true;
        let fields = [
            (&self.path, path),
            (&self.name, name),
            (&self.extra, extra),
            (&self.new_extensions, String::new()),
        ];
        for (field, text) in fields {
            field.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        self.loading = false;
        self.status = None;
        if let Some(index) = self.selected {
            self.scroll
                .scroll_to_item(index, gpui::ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// Takes what was typed into the form.
    fn store_fields(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.selected.filter(|_| !self.loading) else {
            return;
        };
        let text = |field: &Entity<InputState>| field.read(cx).value().trim().to_owned();
        let (path, name, extra) = (text(&self.path), text(&self.name), text(&self.extra));
        let mut problem = None;
        match self.page {
            PluginKind::Archive => {
                let files = self.plugins.archive_files();
                let Some(old) = files.get(index).map(|f| (*f).to_owned()) else {
                    return;
                };
                if path != old && files.contains(&path.as_str()) {
                    // The two would become one.
                    problem = Some("This file is in the list already");
                } else {
                    for plugin in &mut self.plugins.archives {
                        if plugin.path == old {
                            plugin.path = path.clone();
                        }
                    }
                }
            }
            PluginKind::FileSystem => {
                let name = repair_name(&name);
                let taken = |(i, p): (usize, &FileSystemPlugin)| {
                    i != index && p.enabled && p.name.to_lowercase() == name.to_lowercase()
                };
                if self.plugins.file_systems.iter().enumerate().any(taken) {
                    problem = Some("Another plugin has this name; the upper one is used");
                }
                if let Some(plugin) = self.plugins.file_systems.get_mut(index) {
                    (plugin.path, plugin.name) = (path.clone(), name);
                }
            }
            PluginKind::Content => {
                let taken = |(i, p): (usize, &ContentPlugin)| {
                    i != index && p.enabled && p.name.to_lowercase() == name.to_lowercase()
                };
                if self.plugins.content.iter().enumerate().any(taken) {
                    problem = Some("Another plugin has this name; the upper one is used");
                } else if !extra.is_empty() && DetectString::parse(&extra).is_err() {
                    problem = Some(tr("“Only for” is not a valid condition, e.g. EXT=\"MP3\""));
                }
                if let Some(plugin) = self.plugins.content.get_mut(index) {
                    (plugin.path, plugin.name, plugin.detect) = (path.clone(), name, extra);
                }
            }
            PluginKind::Search => {
                if let Some(plugin) = self.plugins.search.get_mut(index) {
                    (plugin.path, plugin.name, plugin.description) = (path.clone(), name, extra);
                }
            }
        }
        if path.is_empty() {
            problem = Some(tr("Enter the plugin's file"));
        }
        self.status = problem.map(|text| (text.to_owned(), true));
        cx.notify();
    }

    /// Switches the row on or off; an archive plugin for all its extensions.
    fn toggle(&mut self, index: usize, cx: &mut Context<Self>) {
        let p = &mut self.plugins;
        let flag = match self.page {
            PluginKind::Archive => {
                let Some(file) = p.archive_files().get(index).map(|f| (*f).to_owned()) else {
                    return;
                };
                let mut own: Vec<&mut ArchivePlugin> =
                    p.archives.iter_mut().filter(|p| p.path == file).collect();
                let on = !own.iter().any(|p| p.enabled);
                own.iter_mut().for_each(|p| p.enabled = on);
                None
            }
            PluginKind::FileSystem => p.file_systems.get_mut(index).map(|p| &mut p.enabled),
            PluginKind::Content => p.content.get_mut(index).map(|p| &mut p.enabled),
            PluginKind::Search => p.search.get_mut(index).map(|p| &mut p.enabled),
        };
        if let Some(flag) = flag {
            *flag = !*flag;
        }
        cx.notify();
    }

    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.selected else {
            return;
        };
        match self.page {
            PluginKind::Archive => {
                if let Some(file) = self.archive_file() {
                    self.plugins.archives.retain(|p| p.path != file);
                }
            }
            PluginKind::FileSystem => drop(self.plugins.file_systems.remove(index)),
            PluginKind::Content => drop(self.plugins.content.remove(index)),
            PluginKind::Search => drop(self.plugins.search.remove(index)),
        }
        self.select(Some(index), window, cx);
    }

    fn move_selected(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.rows().len();
        let (Some(index), true) = (self.selected, count > 1) else {
            return;
        };
        let to = if up {
            index.checked_sub(1)
        } else {
            Some(index + 1).filter(|to| *to < count)
        };
        let Some(to) = to else {
            return;
        };
        match self.page {
            PluginKind::Archive => {
                let (upper, lower) = (index.min(to), index.max(to));
                let files = self.plugins.archive_files();
                let (upper, lower) = (files[upper].to_owned(), files[lower].to_owned());
                self.plugins.move_archive_file(&lower, &upper);
            }
            PluginKind::FileSystem => self.plugins.file_systems.swap(index, to),
            PluginKind::Content => self.plugins.content.swap(index, to),
            PluginKind::Search => self.plugins.search.swap(index, to),
        }
        self.select(Some(to), window, cx);
    }

    // --- archive plugins --------------------------------------------------------

    fn add_extensions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.archive_file() else {
            return;
        };
        let extensions = parse_extensions(&self.new_extensions.read(cx).value());
        let Some(first) = extensions.first() else {
            return self.say(tr("Enter extensions such as rar"), true, cx);
        };
        let flags = self.archive_entry().map_or(0, |p| p.flags);
        self.plugins
            .add_archive_extensions(&file, &extensions, flags);
        self.extension = (self.plugins.archives.iter())
            .find(|p| p.path == file && p.extension.eq_ignore_ascii_case(first))
            .map(|p| p.extension.clone())
            .unwrap_or_default();
        self.new_extensions
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.status = None;
        cx.notify();
    }

    fn remove_extension(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(file), index) = (self.archive_file(), self.selected) else {
            return;
        };
        if self.plugins.archives.iter().all(|p| p.path != file) {
            return;
        }
        let extension = self.extension.clone();
        (self.plugins.archives).retain(|p| p.path != file || p.extension != extension);
        self.select(index, window, cx);
    }

    fn toggle_cap(&mut self, cap: PackerCaps, cx: &mut Context<Self>) {
        if let Some(plugin) = self.archive_entry() {
            plugin.flags ^= cap.bits();
            cx.notify();
        }
    }

    // --- loading plugins --------------------------------------------------------

    /// Loads the file `path` of `kind` in the background. `done` gets what
    /// it says, unless something else was asked for meanwhile.
    fn check(
        &mut self,
        kind: PluginKind,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Checked, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let config = Config::get(cx);
        let file =
            PathBuf::from(config.with_path_vars(|v| dc_config::hotlist::expand_path(path, v)));
        let config_dir = config.plugin_dir();
        if let Some(old) = self.checking.take() {
            old.cancel();
        }
        let control = Control::new();
        self.checking = Some(control.clone());
        self.say(trf!("Loading {}…", stem(path)), false, cx);
        let worker = control.clone();
        let loaded = off_ui(move || check(kind, &file, &config_dir, &worker));
        cx.spawn_in(window, async move |this, cx| {
            let late = cx.background_executor().timer(CHECK_LIMIT);
            let loaded = match futures::future::select(loaded, late).await {
                futures::future::Either::Left((loaded, _)) => Some(loaded),
                futures::future::Either::Right(_) => {
                    control.cancel();
                    None
                }
            };
            this.update_in(cx, |this, window, cx| {
                if control.is_cancelled() && loaded.is_some() {
                    return;
                }
                this.checking = None;
                match loaded {
                    Some(Ok(Ok(checked))) => {
                        this.status = None;
                        done(this, checked, window, cx);
                        cx.notify();
                    }
                    Some(Ok(Err(err))) => this.say(err.to_string(), true, cx),
                    _ => this.say(tr("The plugin did not answer"), true, cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Loads the selected plugin to see whether it works.
    fn check_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.path.read(cx).value().trim().to_owned();
        if self.selected.is_some() && !path.is_empty() {
            self.check(self.page, &path, window, cx, |this, checked, _, cx| {
                this.say(checked.summary, false, cx)
            });
        }
    }

    /// Sets the check boxes to what the plugin says (Tweak's "Default").
    fn default_caps(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.archive_file() else {
            return;
        };
        let extension = self.extension.clone();
        let file = path.clone();
        self.check(
            PluginKind::Archive,
            &path,
            window,
            cx,
            move |this, checked, _, cx| {
                let entry = (this.plugins.archives.iter_mut())
                    .find(|p| p.path == file && p.extension == extension);
                if let Some(plugin) = entry {
                    plugin.flags = checked.caps.bits();
                }
                this.say(checked.summary, false, cx);
            },
        );
    }

    fn add_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let file = self.new_file.read(cx).value().trim().to_owned();
        if file.is_empty() {
            self.browse(window, cx);
        } else {
            self.add_file(file, None, window, cx);
        }
    }

    /// Lets the user choose a file to add.
    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("Add").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let chosen = chosen.await;
            this.update_in(cx, |this, window, cx| match chosen {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.first() {
                        this.add_file(path.display().to_string(), None, window, cx);
                    }
                }
                Ok(Err(err)) => {
                    tracing::warn!("file chooser: {err}");
                    this.say(tr("No file chooser here: type the file's path"), true, cx);
                    this.new_file
                        .update(cx, |input, cx| input.focus(window, cx));
                }
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    /// Adds `file` if it can be loaded. Its name tells the kind, unless
    /// `kind` does.
    fn add_file(
        &mut self,
        file: String,
        kind: Option<PluginKind>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.new_file
            .update(cx, |input, cx| input.set_value(file.clone(), window, cx));
        let Some(kind) = kind.or_else(|| PluginKind::of(Path::new(&file))) else {
            let viewer = Path::new(&file)
                .extension()
                .is_some_and(|e| e.to_string_lossy().to_lowercase().starts_with("wlx"));
            return self.say(
                if viewer {
                    tr("Viewer plugins (WLX) cannot be used: there is no built-in viewer")
                } else {
                    tr("Not a plugin: the name ends in .wcx, .wfx, .wdx, .lua or .dsx")
                },
                true,
                cx,
            );
        };
        if self.page != kind {
            self.show_page(kind, window, cx);
        }
        if kind == PluginKind::Archive
            && let Some(index) = self.plugins.archive_files().iter().position(|f| *f == file)
        {
            self.select(Some(index), window, cx);
            return self.say(tr("This plugin is in the list already"), false, cx);
        }
        let path = file.clone();
        self.check(kind, &file, window, cx, move |this, checked, window, cx| {
            this.insert(kind, path, checked, window, cx)
        });
    }

    fn insert(
        &mut self,
        kind: PluginKind,
        path: String,
        checked: Checked,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let p = &mut self.plugins;
        let stem = stem(&path);
        match kind {
            PluginKind::Archive => p.archives.push(ArchivePlugin {
                path,
                flags: checked.caps.bits(),
                ..ArchivePlugin::default()
            }),
            PluginKind::FileSystem => {
                let name = checked
                    .name
                    .map(|name| repair_name(&name))
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| repair_name(&stem));
                let name = free_name(&name, p.file_systems.iter().map(|p| p.name.as_str()));
                p.file_systems.push(FileSystemPlugin {
                    enabled: true,
                    name,
                    path,
                });
            }
            PluginKind::Content => {
                let name = free_name(&stem, p.content.iter().map(|p| p.name.as_str()));
                p.content.push(ContentPlugin {
                    enabled: true,
                    name,
                    path,
                    detect: String::new(),
                });
            }
            PluginKind::Search => {
                let name = free_name(&stem, p.search.iter().map(|p| p.name.as_str()));
                p.search.push(SearchPlugin {
                    enabled: true,
                    name,
                    path,
                    description: String::new(),
                });
            }
        }
        self.page = kind;
        self.select(Some(usize::MAX), window, cx);
        self.new_file
            .update(cx, |input, cx| input.set_value("", window, cx));
        if kind == PluginKind::Archive {
            // Most plugins are called after what they open.
            self.new_extensions.update(cx, |input, cx| {
                input.set_value(stem, window, cx);
                input.focus(window, cx);
            });
            self.say(
                tr("Which file extensions is it for? Enter adds them."),
                false,
                cx,
            );
        } else {
            window.focus(&self.focus, cx);
            self.say(checked.summary, false, cx);
        }
    }

    // --- saving -----------------------------------------------------------------

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Extensions typed but not added yet count.
        let typed = !parse_extensions(&self.new_extensions.read(cx).value()).is_empty();
        if typed && self.page == PluginKind::Archive {
            self.add_extensions(window, cx);
        }
        let nameless = |names: Vec<&str>| names.iter().position(|name| name.is_empty());
        let p = &self.plugins;
        let files = p.archive_files();
        let without = (p.archives.iter())
            .find(|p| p.extension.is_empty())
            .and_then(|p| files.iter().position(|f| *f == p.path));
        let problem = [
            (
                PluginKind::Archive,
                without,
                tr("Add a file extension first"),
            ),
            (
                PluginKind::FileSystem,
                nameless(p.file_systems.iter().map(|p| p.name.as_str()).collect()),
                tr("The plugin needs a name"),
            ),
            (
                PluginKind::Content,
                nameless(p.content.iter().map(|p| p.name.as_str()).collect()),
                tr("The plugin needs a name"),
            ),
            (
                PluginKind::Search,
                nameless(p.search.iter().map(|p| p.name.as_str()).collect()),
                tr("The plugin needs a name"),
            ),
        ]
        .into_iter()
        .find_map(|(kind, index, text)| Some((kind, index?, text)));
        if let Some((kind, index, text)) = problem {
            self.page = kind;
            self.select(Some(index), window, cx);
            return self.say(text, true, cx);
        }
        let plugins = self.plugins.clone();
        let saved = cx.update_global::<Config, _>(|config, _| {
            config.settings.plugins = plugins;
            config.save()
        });
        let workspace = self.workspace.clone();
        self.main_window
            .update(cx, |_, _, cx| {
                workspace.update(cx, Workspace::plugins_changed).ok();
            })
            .ok();
        match saved {
            Ok(()) => window.remove_window(),
            Err(err) => self.say(trf!("Not saved: {err}", err), true, cx),
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let in_list = self.focus.is_focused(window);
        let page = |step: usize| {
            let at = PluginKind::ALL.iter().position(|k| *k == self.page);
            PluginKind::ALL[(at.unwrap_or(0) + step) % PluginKind::ALL.len()]
        };
        match (ks.key.as_str(), ks.modifiers.control, ks.modifiers.alt) {
            ("escape", _, _) => window.remove_window(),
            ("s", true, _) => self.save(window, cx),
            ("tab", true, _) => {
                let step = if ks.modifiers.shift { 3 } else { 1 };
                self.show_page(page(step), window, cx);
            }
            ("up", false, true) => self.move_selected(true, window, cx),
            ("down", false, true) => self.move_selected(false, window, cx),
            ("up", false, false) if in_list => {
                let index = self.selected.map_or(0, |i| i.saturating_sub(1));
                self.select(Some(index), window, cx);
            }
            ("down", false, false) if in_list => {
                let index = self.selected.map_or(0, |i| i + 1);
                self.select(Some(index), window, cx);
            }
            ("space", false, false) if in_list => {
                if let Some(index) = self.selected {
                    self.toggle(index, cx);
                }
            }
            ("insert", false, false) if in_list => self.browse(window, cx),
            ("delete", false, false) if in_list => self.remove(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The extensions of an archive plugin and the options of one.
    fn render_extensions(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = cx.theme().clone();
        let file = self.archive_file().unwrap_or_default();
        let own: Vec<&ArchivePlugin> = (self.plugins.archives.iter())
            .filter(|p| p.path == file && !p.extension.is_empty())
            .collect();
        let chips = own.iter().enumerate().map(|(i, plugin)| {
            let extension = plugin.extension.clone();
            let current = extension == self.extension;
            div()
                .id(("extension", i))
                .px_2()
                .border_1()
                .rounded_sm()
                .cursor_pointer()
                .border_color(if current {
                    theme.list_active_border
                } else {
                    theme.border
                })
                .when(current, |chip| chip.bg(theme.list_active))
                .when(!plugin.enabled, |chip| {
                    chip.text_color(theme.muted_foreground).line_through()
                })
                .child(extension.clone())
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.extension = extension.clone();
                    cx.notify();
                }))
        });
        let mut form = div().flex().flex_col().gap_2().child(
            div()
                .id("extensions")
                .flex()
                .flex_row()
                .flex_wrap()
                .gap_1()
                .max_h(px(110.0))
                .overflow_y_scroll()
                .children(chips),
        );
        if let Some(plugin) = own.iter().find(|p| p.extension == self.extension) {
            let flags = PackerCaps::from_bits_retain(plugin.flags);
            form = form
                .child(
                    Checkbox::new("enabled")
                        .label(trf!("Use it for .{}", self.extension))
                        .checked(plugin.enabled)
                        .on_click(cx.listener(|this, _: &bool, _, cx| {
                            if let Some(plugin) = this.archive_entry() {
                                plugin.enabled = !plugin.enabled;
                                cx.notify();
                            }
                        })),
                )
                .children(CAPS.iter().enumerate().map(|(i, (cap, text))| {
                    Checkbox::new(("cap", i))
                        .label(tr(text))
                        .checked(flags.contains(*cap))
                        .on_click(cx.listener(move |this, _: &bool, _, cx| {
                            this.toggle_cap(*cap, cx);
                        }))
                }))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(
                            button(
                                &theme,
                                "default".into(),
                                tr("As the plugin says").into(),
                                false,
                            )
                            .on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| this.default_caps(window, cx),
                            )),
                        )
                        .child(
                            button(
                                &theme,
                                "remove-extension".into(),
                                trf!("Remove .{}", self.extension).into(),
                                false,
                            )
                            .on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| {
                                    this.remove_extension(window, cx)
                                },
                            )),
                        ),
                );
        }
        form
    }
}

impl Render for PluginsEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let row = || div().flex().flex_row().items_center().gap_2();
        let line = |text: &'static str, input: &Entity<InputState>| {
            row()
                .child(
                    div()
                        .w(px(90.0))
                        .flex_none()
                        .text_color(theme.muted_foreground)
                        .child(text),
                )
                .child(div().flex_1().child(Input::new(input)))
        };
        let tool =
            |id: &'static str, text: &'static str| button(&theme, id.into(), text.into(), false);
        let pages =
            row().children(PluginKind::ALL.map(|kind| {
                button(
                    &theme,
                    page_title(kind).into(),
                    page_title(kind).into(),
                    kind == self.page,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.show_page(kind, window, cx)
                }))
            }));

        let count = self.rows().len();
        let list = uniform_list(
            "plugins",
            count,
            cx.processor(|this, range: Range<usize>, _, cx| {
                let theme = cx.theme().clone();
                let rows = this.rows();
                range
                    .filter_map(|index| {
                        let row = rows.get(index)?;
                        let current = this.selected == Some(index);
                        let cell = || div().overflow_hidden().whitespace_nowrap().text_ellipsis();
                        Some(
                            div()
                                .id(index)
                                .h(px(24.0))
                                .w_full()
                                .px_2()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .cursor_pointer()
                                .when(current, |r| {
                                    r.bg(theme.list_active)
                                        .border_1()
                                        .border_color(theme.list_active_border)
                                })
                                .when(!current, |r| r.hover(|r| r.bg(theme.list_hover)))
                                .child(Checkbox::new(("on", index)).checked(row.enabled).on_click(
                                    cx.listener(move |this, _: &bool, _, cx| {
                                        this.toggle(index, cx)
                                    }),
                                ))
                                .child(cell().w(px(140.0)).flex_none().child(row.name.clone()))
                                .child(
                                    cell()
                                        .flex_1()
                                        .text_color(theme.muted_foreground)
                                        .child(row.details.clone()),
                                )
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    if this.selected != Some(index) {
                                        this.select(Some(index), window, cx);
                                    }
                                    window.focus(&this.focus, cx);
                                })),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1();

        let mut form = div().flex().flex_col().gap_2().child(
            div()
                .text_color(theme.muted_foreground)
                .child(about(self.page)),
        );
        if self.selected.is_some() {
            form = form.child(line(tr("File"), &self.path));
            form = match self.page {
                PluginKind::Archive => {
                    form.child(line(tr("Extensions"), &self.new_extensions).child(
                        tool("add-extensions", tr("Add")).on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| this.add_extensions(window, cx),
                        )),
                    ))
                }
                PluginKind::FileSystem => form.child(line(tr("Name"), &self.name)),
                PluginKind::Content => form
                    .child(line(tr("Name"), &self.name))
                    .child(line(tr("Only for"), &self.extra))
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .child(tr("If empty, the plugin says which files it is for.")),
                    ),
                PluginKind::Search => form
                    .child(line(tr("Name"), &self.name))
                    .child(line(tr("Description"), &self.extra)),
            };
            if self.page == PluginKind::Archive {
                form = form.child(self.render_extensions(cx));
            }
            form = form.child(
                row()
                    .flex_wrap()
                    .child(tool("check", tr("Check")).on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| this.check_selected(window, cx),
                    )))
                    .child(tool("remove", tr("Remove (Del)")).on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.remove(window, cx)),
                    ))
                    .child(tool("up", tr("Up (Alt+↑)")).on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| this.move_selected(true, window, cx),
                    )))
                    .child(tool("down", tr("Down (Alt+↓)")).on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| this.move_selected(false, window, cx),
                    ))),
            );
        } else {
            form = form.child(tr("No plugins of this kind yet."));
        }
        let add =
            row()
                .child(tr("Add a plugin"))
                .child(div().flex_1().child(Input::new(&self.new_file)))
                .child(tool("browse", tr("Browse… (Ins)")).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.browse(window, cx)),
                ))
                .child(tool("add", tr("Add")).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.add_typed(window, cx)),
                ));
        let (status, bad) = self.status.clone().unwrap_or_default();

        div()
            .id("plugins-window")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.0))
            .when(crate::chrome::own_title_bar(window), |this| {
                this.child(TitleBar::new().child(div().flex_1().text_center().child(tr("Plugins"))))
            })
            .child(div().px_3().pt_3().child(pages))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p_3()
                    .gap_3()
                    .flex()
                    .flex_row()
                    .child(
                        div()
                            .w_1_2()
                            .flex()
                            .flex_col()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.colors.list)
                            .child(list),
                    )
                    .child(div().id("form").w_1_2().overflow_y_scroll().child(form)),
            )
            .child(div().px_3().child(add))
            .child(
                row()
                    .p_3()
                    .child(
                        div()
                            .flex_1()
                            .max_h(px(54.0))
                            .overflow_hidden()
                            .text_color(if bad {
                                theme.danger
                            } else {
                                theme.muted_foreground
                            })
                            .child(SharedString::from(status)),
                    )
                    .child(
                        ButtonRow::new()
                            .accept(
                                icon_button(&theme, "save", ButtonIcon::Save, tr("Save"), true)
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.save(window, cx)
                                    })),
                            )
                            .cancel(
                                icon_button(
                                    &theme,
                                    "cancel",
                                    ButtonIcon::Cross,
                                    tr("Cancel"),
                                    false,
                                )
                                .on_click(cx.listener(
                                    |_, _: &ClickEvent, window, _| window.remove_window(),
                                )),
                            ),
                    ),
            )
    }
}
