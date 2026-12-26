// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The main toolbar (upstream `MainToolBar`, `TKASToolBar`,
//! `doublecmd/components/KASToolBar/kastoolbar.pas`): buttons for commands,
//! programs and menus under the main menu. Program buttons run through the
//! percent variables (`dc_core::params`, upstream `ProcessExtCommandFork`,
//! `doublecmd/src/ushellexecute.pas:995`).

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};

use dc_config::{ExternalTool, FileAction, FileType, SeparatorStyle, ToolItem, Toolbar};
use dc_core::params::{self, Interact, PanelParams, ParamContext, ParamFile, PrepareOptions};
use gpui::{
    AnyElement, App, Context, Global, Image, ImageFormat, SharedString, Window, div, prelude::*, px,
};
use gpui_component::{ActiveTheme as _, tooltip::Tooltip};

use crate::{
    actions::COMMANDS,
    config::Config,
    dialog::MenuAt,
    i18n::{tr, tr_command, trf},
    line_icons::{device_pixels, line_icon},
    location::Location,
    workspace::{SideId, Workspace},
};

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/dctheme.rs"));
}

pub(crate) use dc_config::toolbar::{ItemPath, get as item_at};

// --- captions ---------------------------------------------------------------

/// Upstream's caption of `command` with its `&` marker, if it has one.
pub(crate) fn command_caption(command: &str) -> Option<&'static str> {
    crate::captions::CAPTIONS
        .binary_search_by(|(name, _, _)| name.to_lowercase().cmp(&command.to_lowercase()))
        .ok()
        .map(|i| {
            let (name, caption, _) = crate::captions::CAPTIONS[i];
            tr_command(name, "caption", caption)
        })
}

/// Upstream `GetCommandCaption(cctLong)`: the action's hint, else its
/// caption without the mnemonic marker.
pub(crate) fn command_hint(command: &str) -> String {
    let found = crate::captions::CAPTIONS
        .binary_search_by(|(name, _, _)| name.to_lowercase().cmp(&command.to_lowercase()))
        .ok()
        .map(|i| crate::captions::CAPTIONS[i]);
    match found {
        Some((name, _, hint)) if !hint.is_empty() => tr_command(name, "hint", hint).to_owned(),
        Some((name, caption, _)) => crate::dialog::mnemonic(tr_command(name, "caption", caption)).0,
        None => command.to_owned(),
    }
}

/// Whether we implement `command`.
pub(crate) fn implemented(command: &str) -> bool {
    COMMANDS.iter().any(|c| c.eq_ignore_ascii_case(command))
}

/// The command's name as we spell it (`cm_refresh` → `cm_Refresh`).
fn canonical(command: &str) -> Option<&'static str> {
    COMMANDS
        .iter()
        .find(|c| c.eq_ignore_ascii_case(command))
        .copied()
}

/// The tooltip of an item (upstream `GetEffectiveHint`).
pub(crate) fn hint(item: &ToolItem) -> String {
    match item {
        ToolItem::Separator { .. } => String::new(),
        ToolItem::Command {
            button, command, ..
        } => {
            if button.hint.is_empty() {
                command_hint(command)
            } else {
                button.hint.clone()
            }
        }
        ToolItem::Program {
            button, command, ..
        } => [&button.hint, &button.text, command]
            .into_iter()
            .find(|s| !s.is_empty())
            .cloned()
            .unwrap_or_default(),
        ToolItem::Menu { button, .. } => {
            if button.hint.is_empty() {
                button.text.clone()
            } else {
                button.hint.clone()
            }
        }
    }
}

/// The text of an item in a menu, and on a button without an icon.
pub(crate) fn label(item: &ToolItem) -> String {
    let Some(button) = item.button() else {
        return String::new();
    };
    if !button.text.is_empty() {
        return button.text.clone();
    }
    match item {
        ToolItem::Command { command, .. } => command_caption(command)
            .map(|c| crate::dialog::mnemonic(c).0)
            .unwrap_or_else(|| command.clone()),
        _ => hint(item),
    }
}

// --- icons ------------------------------------------------------------------

/// A resolved toolbar icon.
#[derive(Clone)]
pub(crate) enum ToolIcon {
    /// One of upstream's `cm_*` icons, embedded.
    Embedded(Arc<Image>),
    /// A file: a theme icon or a path the user gave.
    File(Arc<PathBuf>),
}

impl ToolIcon {
    pub(crate) fn element(&self, size: f32) -> AnyElement {
        match self {
            Self::Embedded(image) => gpui::img(image.clone()).size(px(size)).into_any_element(),
            Self::File(path) => gpui::img(path.as_ref().clone())
                .size(px(size))
                .into_any_element(),
        }
    }
}

#[derive(Default)]
struct ToolIcons {
    found: HashMap<(String, u32), Option<ToolIcon>>,
    pending: HashSet<(String, u32)>,
}

impl Global for ToolIcons {}

/// Upstream's embedded icon `name` for `pixels` device pixels: the SVG,
/// else the smallest PNG at least that big, else the biggest.
fn embedded_icon(name: &str, pixels: u32) -> Option<Arc<Image>> {
    let name = name.to_lowercase();
    let mut candidates: Vec<(u32, &'static [u8])> = embedded::DCTHEME
        .iter()
        .filter(|(n, _, _)| *n == name)
        .map(|&(_, size, bytes)| (size, bytes))
        .collect();
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by_key(|&(size, _)| size);
    let (format, bytes) = if let Some(&(_, svg)) = candidates.iter().find(|(s, _)| *s == 0) {
        (ImageFormat::Svg, svg)
    } else {
        let png = candidates
            .iter()
            .find(|(s, _)| *s >= pixels)
            .or(candidates.last())
            .map(|&(_, b)| b)?;
        (ImageFormat::Png, png)
    };
    Some(Arc::new(Image::from_bytes(format, bytes.to_vec())))
}

/// Whether an icon string names a file rather than a theme icon (upstream
/// `TPixMapManager.LoadBitmapEnhanced`).
fn is_file_icon(icon: &str) -> bool {
    icon.contains(['/', '\\']) || icon.starts_with(['~', '%', '$'])
}

/// The icon for `icon` at `size` logical pixels in a window of `scale`: our line icons first
/// (ADR-000088), then upstream's own theme, then the desktop's, then a file
/// path. `None` while it is looked up or
/// when there is none (the view is notified when a lookup ends).
pub(crate) fn tool_icon<V: 'static>(
    icon: &str,
    size: u32,
    scale: f32,
    cx: &mut Context<V>,
) -> Option<ToolIcon> {
    if icon.is_empty() {
        return None;
    }
    let dark = cx.theme().mode.is_dark();
    let pixels = device_pixels(size as f32, scale);
    // The line icons differ by theme.
    let key = (format!("{icon}{}", if dark { "#dark" } else { "" }), pixels);
    if !cx.has_global::<ToolIcons>() {
        cx.set_global(ToolIcons::default());
    }
    let icons = cx.global::<ToolIcons>();
    if let Some(found) = icons.found.get(&key) {
        return found.clone();
    }
    if icons.pending.contains(&key) {
        return None;
    }
    if !is_file_icon(icon)
        && let Some(image) = line_icon(icon, dark, pixels).or_else(|| embedded_icon(icon, pixels))
    {
        let found = Some(ToolIcon::Embedded(image));
        cx.global_mut::<ToolIcons>()
            .found
            .insert(key, found.clone());
        return found;
    }
    cx.global_mut::<ToolIcons>().pending.insert(key.clone());
    let file = is_file_icon(icon)
        .then(|| Config::get(cx).with_path_vars(|vars| dc_config::hotlist::expanded(icon, vars)));
    let name = icon.to_owned();
    // Icon themes know whole scales only.
    let scale = scale.ceil().max(1.0) as u32;
    let lookup = crate::location::file_task(move || match file {
        Some(path) => path.is_file().then_some(path),
        None => dc_platform::icons::IconTheme::system().lookup(&name, size, scale),
    });
    cx.spawn(async move |this, cx| {
        let found = lookup.await.map(|p| ToolIcon::File(Arc::new(p)));
        this.update(cx, |_, cx| {
            let icons = cx.global_mut::<ToolIcons>();
            icons.pending.remove(&key);
            icons.found.insert(key, found);
            cx.notify();
        })
        .ok();
    })
    .detach();
    None
}

// --- the bar ----------------------------------------------------------------

impl Workspace {
    /// The toolbar row, or nothing when it is switched off or empty.
    pub(crate) fn render_toolbar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let toolbar: Toolbar = Config::get(cx).settings.toolbar.clone();
        if !toolbar.enabled || toolbar.items.is_empty() {
            return None;
        }
        let theme = cx.theme().clone();
        let scale = window.scale_factor();
        let size = toolbar.button_size.max(toolbar.icon_size + 4) as f32;
        let mut row = div()
            .id("toolbar")
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .px_1()
            .py(px(1.0))
            .flex_none();
        for (index, item) in toolbar.items.iter().enumerate() {
            let element = match item {
                ToolItem::Separator { style } => match style {
                    SeparatorStyle::Separator => div().w(px(6.0)).h(px(size)).into_any_element(),
                    SeparatorStyle::Divider => div()
                        .mx(px(3.0))
                        .w(px(1.0))
                        .h(px(size * 0.7))
                        .bg(crate::style::frame(&theme))
                        .into_any_element(),
                    SeparatorStyle::LineBreak => div().w_full().h_0().into_any_element(),
                },
                _ => self.render_tool_button(index, item, &toolbar, size, scale, cx),
            };
            row = row.child(element);
        }
        Some(row.into_any_element())
    }

    fn render_tool_button(
        &mut self,
        index: usize,
        item: &ToolItem,
        toolbar: &Toolbar,
        size: f32,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let button = item.button().cloned().unwrap_or_default();
        let icon = tool_icon(&button.icon, toolbar.icon_size, scale, cx);
        // Whole device pixels, as the line icons are drawn for them.
        let icon_size = device_pixels(toolbar.icon_size as f32, scale) as f32 / scale;
        let label = label(item);
        let hint = hint(item);
        let (enabled, action) = match item {
            ToolItem::Command {
                command, params, ..
            } => match canonical(command) {
                Some(name) => (true, build_command(name, params, cx)),
                None => (false, None),
            },
            _ => (true, None),
        };
        let tooltip: SharedString = if enabled {
            hint.into()
        } else {
            format!("{hint} (not available yet)").into()
        };
        let show_text = toolbar.show_captions || icon.is_none();
        let mut content = div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .children(icon.map(|i| i.element(icon_size)));
        if show_text {
            content = content.child(
                div()
                    .text_size(px(11.0))
                    .whitespace_nowrap()
                    .max_w(px(120.0))
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(label),
            );
        }
        div()
            .id(("tool", index))
            .flex()
            .items_center()
            .justify_center()
            .min_w(px(size))
            .h(px(if show_text && toolbar.show_captions {
                size + 12.0
            } else {
                size
            }))
            .px(px(if show_text { 4.0 } else { 0.0 }))
            .rounded_sm()
            .when(!toolbar.flat, |b| b.border_1().border_color(theme.border))
            .when(enabled, |b| {
                b.cursor_pointer()
                    .hover(|b| b.bg(crate::style::hovered(&theme)))
                    .active(|b| b.bg(crate::style::pressed(&theme)))
            })
            .when(!enabled, |b| b.opacity(0.4))
            .tooltip(move |window, cx| {
                let tip = Tooltip::new(tooltip.clone());
                match &action {
                    Some(action) => tip.action(action.as_ref(), None),
                    None => tip,
                }
                .build(window, cx)
            })
            .when(enabled, |b| {
                b.on_click(cx.listener(move |this, _, window, cx| {
                    this.run_tool_item(vec![index], window, cx)
                }))
            })
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.toolbar_context_menu(index, window, cx)
                }),
            )
            .child(content)
            .into_any_element()
    }

    /// Runs the toolbar item at `path` (upstream `ToolButtonClick` and the
    /// `AddToolItemExecutor` handlers).
    pub(crate) fn run_tool_item(
        &mut self,
        path: ItemPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let item = item_at(&Config::get(cx).settings.toolbar.items, &path).cloned();
        match item {
            Some(ToolItem::Command {
                command, params, ..
            }) => self.run_tool_command(&command, &params, window, cx),
            Some(ToolItem::Program {
                command,
                params,
                start_path,
                ..
            }) => self.run_program(
                ProgramRun {
                    command,
                    params,
                    start_path,
                    answers: Vec::new(),
                    always_report: false,
                    file: None,
                },
                window,
                cx,
            ),
            Some(ToolItem::Menu { items, .. }) => self.open_tool_menu(path, &items, window, cx),
            Some(ToolItem::Separator { .. }) | None => {}
        }
    }

    pub(crate) fn run_tool_command(
        &mut self,
        command: &str,
        params: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match canonical(command).and_then(|name| build_command(name, params, cx)) {
            Some(action) => {
                self.focus_active(window, cx);
                window.dispatch_action(action, cx);
            }
            None => self.show_message(format!("{command}: not available yet"), cx),
        }
    }

    /// A menu button: its items as a popup under the pointer (upstream
    /// `TKASToolBar.ToolButtonClick` → `PopupMenu`).
    fn open_tool_menu(
        &mut self,
        path: ItemPath,
        items: &[ToolItem],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows: Vec<(String, String)> = items
            .iter()
            .map(|item| match item {
                ToolItem::Separator { .. } => ("-".to_owned(), String::new()),
                ToolItem::Menu { .. } => (format!("{} ▸", literal(&label(item))), String::new()),
                ToolItem::Command { command, .. } if !implemented(command) => (
                    format!("{} (not available yet)", literal(&label(item))),
                    String::new(),
                ),
                _ => (literal(&label(item)), String::new()),
            })
            .collect();
        let title = item_at(&Config::get(cx).settings.toolbar.items, &path)
            .map(label)
            .unwrap_or_default();
        let at = MenuAt::below(window.mouse_position());
        self.open_menu_with(
            title,
            rows,
            0,
            Some(at),
            false,
            Box::new(move |this, row, window, cx| {
                let mut child = path.clone();
                child.push(row);
                this.run_tool_item(child, window, cx);
            }),
            window,
            cx,
        );
    }

    /// What the percent variables see (upstream `ReplaceVarParams`'s
    /// panels).
    pub(crate) fn param_context(&self, cx: &App) -> ParamContext {
        let side = |id: SideId| {
            let panel = self.side_panel(id).read(cx);
            let dir = match panel.location() {
                Location::Local(dir) => dir.clone(),
                Location::Archive { archive, inner } => {
                    archive.join(inner.strip_prefix("/").unwrap_or(inner))
                }
                // Upstream splits this into address and path.
                remote @ (Location::Remote { .. }
                | Location::Plugin { .. }
                | Location::Git { .. }) => remote.to_string().into(),
            };
            let model = panel.model();
            let file = |row: &crate::model::Row| {
                ParamFile::new(dir.join(&row.entry.name), row.entry.is_dir_like())
            };
            let cursor = match model.cursor_row() {
                Some(row) => Some(file(row)),
                // `..` stands for the directory itself.
                None if model.cursor_on_parent() => Some(ParamFile::new(dir.clone(), true)),
                None => None,
            };
            PanelParams {
                files: model.targets().into_iter().map(file).collect(),
                cursor,
                address: String::new(),
                dir,
            }
        };
        ParamContext {
            left: side(SideId::Left),
            right: side(SideId::Right),
            left_active: self.active == SideId::Left,
            file: None,
        }
    }

    /// Upstream `ProcessExtCommandFork`: expands the command, parameters and
    /// start path, asks the `%[…]` prompts one after another, then starts
    /// the program off the UI thread.
    fn run_program(&mut self, run: ProgramRun, window: &mut Window, cx: &mut Context<Self>) {
        let mut context = self.param_context(cx);
        context.file = run.file.as_ref().map(|file| ParamFile::new(file, false));
        let home = crate::location::home_dir();
        let env = |name: &str| std::env::var(name).ok();
        let mut collect = Collect::new(&run.answers);
        let tilde = PrepareOptions {
            replace_tilde: true,
            normalize_separators: false,
        };
        let command = params::prepare(
            &run.command,
            &context,
            tilde,
            &env,
            home.as_deref(),
            &mut collect,
        );
        let args = params::prepare(
            &run.params,
            &context,
            PrepareOptions::default(),
            &env,
            home.as_deref(),
            &mut collect,
        );
        let start = params::prepare(
            &run.start_path,
            &context,
            PrepareOptions {
                replace_tilde: true,
                normalize_separators: true,
            },
            &env,
            home.as_deref(),
            &mut collect,
        );
        if let Some((message, default)) = collect.prompt.take() {
            let title = if message.is_empty() {
                tr("Please enter the parameter").to_owned()
            } else {
                message
            };
            self.open_prompt(
                title,
                &default,
                false,
                move |this, text, _, window, cx| {
                    let mut next = run.clone();
                    next.answers.push(text);
                    this.run_program(next, window, cx);
                },
                window,
                cx,
            );
            return;
        }
        if command.aborted || args.aborted || start.aborted {
            return;
        }
        if !collect.echoes.is_empty() {
            self.show_message(collect.echoes.join("\n"), cx);
        }
        let dir = match run.file.as_deref().and_then(Path::parent) {
            _ if !start.text.is_empty() => PathBuf::from(&start.text),
            Some(dir) => dir.to_path_buf(),
            None => active_dir(&context),
        };
        let launch = Launch {
            command: command.text,
            params: args.text,
            dir,
            terminal: args.terminal,
            lists: collect.lists,
            consoles: collect.consoles,
            tools: Tools::get(cx),
        };
        // Internal commands take the parameters as they are (upstream
        // step 4).
        if launch.command.to_lowercase().starts_with("cm_") {
            let params = params::split_args(&launch.params).unwrap_or_default();
            self.run_tool_command(&launch.command, &params, window, cx);
            return;
        }
        if args.show_first {
            let line = format!("{} {}", launch.command, launch.params);
            self.open_prompt(
                tr("Command line"),
                line.trim(),
                false,
                move |this, text, _, _, cx| {
                    let mut edited = launch.clone();
                    let (command, params) = split_command_line(&text);
                    edited.command = command;
                    edited.params = params;
                    this.start_launch(edited, run.always_report, cx);
                },
                window,
                cx,
            );
            return;
        }
        self.start_launch(launch, run.always_report, cx);
    }

    /// `cm_RunTerm` (upstream: `ProcessExtCommandFork(gRunTermCmd,
    /// gRunTermParams, CurrentRealPath)`): the configured terminal command
    /// with its percent variables, else a terminal found on the system.
    pub(crate) fn run_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self
            .active_panel()
            .read(cx)
            .location()
            .local_dir()
            .map(Path::to_path_buf)
            .or_else(crate::location::home_dir)
            .unwrap_or_else(|| PathBuf::from("/"));
        let just_run = Config::get(cx).settings.terminal.just_run.clone();
        if just_run.command.trim().is_empty() {
            let start = move || dc_platform::launch::terminal(&dir);
            return self.start_program("terminal".into(), start, cx);
        }
        let run = ProgramRun {
            command: just_run.command,
            params: just_run.parameters,
            start_path: dir.to_string_lossy().into_owned(),
            answers: Vec::new(),
            always_report: true,
            file: None,
        };
        self.run_program(run, window, cx);
    }

    /// An action of the user's for a file type: for `file`, or for what is
    /// selected in the active panel.
    pub(crate) fn run_file_action(
        &mut self,
        action: &FileAction,
        file: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let run = ProgramRun {
            command: action.command.clone(),
            params: action.params.clone(),
            start_path: action.start_path.clone(),
            answers: Vec::new(),
            always_report: true,
            file,
        };
        self.run_program(run, window, cx);
    }

    fn start_launch(&mut self, launch: Launch, always_report: bool, cx: &mut Context<Self>) {
        let report = always_report || Config::get(cx).settings.toolbar.report_errors;
        let command = launch.command.clone();
        crate::log_file::program(format!("{command} {}", launch.params).trim());
        let task = crate::location::file_task(move || launch.run());
        cx.spawn(async move |this, cx| {
            if let Err(err) = task.await {
                tracing::warn!("toolbar: {command}: {err}");
                if report {
                    this.update(cx, |this, cx| {
                        this.show_message(
                            trf!("Problem executing command ({command}): {err}", command, err),
                            cx,
                        )
                    })
                    .ok();
                }
            }
        })
        .detach();
    }
}

/// The active panel's directory.
pub(crate) fn active_dir(context: &ParamContext) -> PathBuf {
    if context.left_active {
        context.left.dir.clone()
    } else {
        context.right.dir.clone()
    }
}

/// Builds the action for `name` with `params`.
pub(crate) fn build_command(
    name: &str,
    params: &[String],
    cx: &App,
) -> Option<Box<dyn gpui::Action>> {
    let data = serde_json::json!({ "params": params });
    cx.build_action(&format!("dc::{name}"), Some(data)).ok()
}

/// Doubles `&` so a label shows it literally in a menu with mnemonics.
fn literal(text: &str) -> String {
    text.replace('&', "&&")
}

/// Splits an edited command line into the program and the rest.
fn split_command_line(line: &str) -> (String, String) {
    let line = line.trim();
    if let Some(rest) = line.strip_prefix('"')
        && let Some(end) = rest.find('"')
    {
        return (rest[..end].to_owned(), rest[end + 1..].trim().to_owned());
    }
    match line.split_once(' ') {
        Some((command, params)) => (command.to_owned(), params.trim().to_owned()),
        None => (line.to_owned(), String::new()),
    }
}

/// A program button being run; `answers` holds the prompts answered so
/// far.
#[derive(Clone)]
struct ProgramRun {
    command: String,
    params: String,
    start_path: String,
    answers: Vec<String>,
    /// Errors are shown whatever the toolbar's setting.
    always_report: bool,
    /// Stands for the active panel's files.
    file: Option<PathBuf>,
}

/// Collects what the expansion needs from outside; answers prompts from
/// earlier rounds, notes the first unanswered one.
struct Collect {
    answers: Vec<String>,
    used: usize,
    prompt: Option<(String, String)>,
    echoes: Vec<String>,
    lists: Vec<(PathBuf, Vec<u8>)>,
    consoles: Vec<(String, PathBuf)>,
}

impl Collect {
    fn new(answers: &[String]) -> Self {
        Self {
            answers: answers.to_vec(),
            used: 0,
            prompt: None,
            echoes: Vec::new(),
            lists: Vec::new(),
            consoles: Vec::new(),
        }
    }
}

/// Removes the temporary files of this run. Programs that were started with
/// one have read it or are gone with the desktop session.
pub(crate) fn remove_temp_files() {
    let dir = std::env::temp_dir().join(format!("dblcmdr-{}", std::process::id()));
    match std::fs::remove_dir_all(&dir) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            tracing::warn!("{}: {err}", dir.display());
        }
        _ => {}
    }
}

/// A fresh temporary file name in our temporary directory (upstream
/// `GetTempFolderDeletableAtTheEnd`).
pub(crate) fn temp_name(prefix: &str, ext: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir()
        .join(format!("dblcmdr-{}", std::process::id()))
        .join(format!("{prefix}{n}{ext}"))
}

impl Interact for Collect {
    fn echo(&mut self, message: &str) {
        self.echoes.push(message.to_owned());
    }

    fn ask(&mut self, message: &str, default: &str) -> Option<String> {
        if let Some(answer) = self.answers.get(self.used) {
            self.used += 1;
            return Some(answer.clone());
        }
        if self.prompt.is_none() {
            self.prompt = Some((message.to_owned(), default.to_owned()));
        }
        Some(default.to_owned())
    }

    fn console(&mut self, command: &str) -> String {
        let path = temp_name("Output", ".txt");
        self.consoles.push((command.to_owned(), path.clone()));
        path.to_string_lossy().into_owned()
    }

    fn list_file(&mut self, contents: &[u8]) -> String {
        let path = temp_name("Filelist", ".lst");
        self.lists.push((path.clone(), contents.to_vec()));
        path.to_string_lossy().into_owned()
    }
}

/// The configured viewer, editor and terminal commands, for a worker
/// thread.
#[derive(Clone, Debug, Default)]
pub(crate) struct Tools {
    viewer: ExternalTool,
    editor: ExternalTool,
    terminals: dc_platform::launch::Terminals,
    file_types: Vec<FileType>,
}

impl Tools {
    /// Those of the settings.
    pub(crate) fn get(cx: &App) -> Self {
        let settings = &Config::get(cx).settings;
        let command = |t: &dc_config::TerminalCommand| dc_platform::launch::TerminalCommand {
            command: t.command.clone(),
            parameters: t.parameters.clone(),
        };
        let t = &settings.terminal;
        Self {
            viewer: settings.viewer.clone(),
            editor: settings.editor.clone(),
            file_types: settings.file_types.clone(),
            terminals: dc_platform::launch::Terminals {
                just_run: command(&t.just_run),
                run_and_close: command(&t.run_and_close),
                run_and_stay_open: command(&t.run_and_stay_open),
            },
        }
    }

    /// The terminal commands.
    pub(crate) fn terminals(&self) -> &dc_platform::launch::Terminals {
        &self.terminals
    }

    /// The user's own action (`open`, `view`, `edit`) for a file, or `None`.
    pub(crate) fn action(&self, name: &str, file: &Path) -> Option<&FileAction> {
        let file = file.file_name()?.to_string_lossy();
        dc_config::file_types::standard_action(&self.file_types, &file, false, name)
    }

    /// Does the user's own action, if there is one for this file. For where
    /// there is no window to ask in: prompts take their default, and `cm_`
    /// commands do not run. Blocking.
    pub(crate) fn act(&self, name: &str, file: &Path) -> Option<std::io::Result<()>> {
        let action = self.action(name, file)?;
        if action.command.trim().to_lowercase().starts_with("cm_") {
            let text = format!("{} works in a panel only", action.command);
            return Some(Err(std::io::Error::other(text)));
        }
        let launch = file_launch(
            [&action.command, &action.params, &action.start_path],
            file,
            self.clone(),
        );
        Some(launch.run())
    }

    /// F3 / F4 on a local file (upstream `ShowViewerByGlob`,
    /// `ShowEditorByGlob`): the configured viewer or editor when it is
    /// enabled and has a path, else the desktop's default application
    /// (dblcmdr has no built-in viewer or editor, ADR-000036). Blocking: run
    /// it off the UI thread.
    pub(crate) fn view_or_edit(&self, path: &Path, edit: bool) -> std::io::Result<()> {
        let tool = if edit { &self.editor } else { &self.viewer };
        if tool.enabled && !tool.path.trim().is_empty() {
            return tool_launch(tool, path, self.clone()).run();
        }
        if edit {
            dc_platform::apps::edit(path)
        } else {
            dc_platform::launch::open(path)
        }
    }
}

/// Upstream `RunExtTool` (`doublecmd/src/ushowform.pas`): the external
/// `tool` for `file`, through the percent variables with `file` as the
/// active panel's file. Parameters without `%p` and `%f` get the quoted file
/// name at the end (upstream puts it after `%<DLE>`, which ends the
/// expansion; appending it after the expansion is the same). Prompts
/// (`%[…]`) take their default and `%?` is not asked: no window here.
fn tool_launch(tool: &ExternalTool, file: &Path, tools: Tools) -> Launch {
    let mut launch = file_launch([&tool.path, &tool.parameters, ""], file, tools);
    if !tool.parameters.contains("%p") && !tool.parameters.contains("%f") {
        let name = params::quote(&file.to_string_lossy());
        launch.params = if launch.params.is_empty() {
            name
        } else {
            format!("{} {name}", launch.params)
        };
    }
    if tool.run_in_terminal {
        launch.terminal = Some(tool.keep_terminal_open);
    }
    launch
}

/// A command, its parameters and start path with their variables replaced,
/// `file` being the active panel's file. Nobody is asked anything.
fn file_launch([command, parameters, start]: [&str; 3], file: &Path, tools: Tools) -> Launch {
    let dir = file
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/"));
    let param_file = ParamFile::new(file, false);
    let context = ParamContext {
        left: PanelParams {
            dir: dir.clone(),
            address: String::new(),
            files: vec![param_file.clone()],
            cursor: Some(param_file.clone()),
        },
        right: PanelParams::default(),
        left_active: true,
        file: Some(param_file),
    };
    let home = crate::location::home_dir();
    let env = |name: &str| std::env::var(name).ok();
    let mut collect = Collect::new(&[]);
    let mut prepare = |text: &str, replace_tilde: bool, normalize_separators: bool| {
        let options = PrepareOptions {
            replace_tilde,
            normalize_separators,
        };
        params::prepare(text, &context, options, &env, home.as_deref(), &mut collect)
    };
    let command = prepare(command, true, false);
    let args = prepare(parameters, false, false);
    let start = prepare(start, true, true);
    Launch {
        command: command.text,
        params: args.text,
        dir: match start.text.is_empty() {
            true => dir,
            false => PathBuf::from(start.text),
        },
        terminal: args.terminal,
        lists: collect.lists,
        consoles: collect.consoles,
        tools,
    }
}

/// Everything to start a program, run on a worker thread.
#[derive(Clone)]
struct Launch {
    command: String,
    params: String,
    dir: PathBuf,
    terminal: Option<bool>,
    lists: Vec<(PathBuf, Vec<u8>)>,
    consoles: Vec<(String, PathBuf)>,
    tools: Tools,
}

impl Launch {
    /// Upstream `ProcessExtCommandFork` steps 3, 5–12.
    fn run(self) -> std::io::Result<()> {
        for (path, contents) in &self.lists {
            write_temp(path, contents)?;
        }
        for (command, path) in &self.consoles {
            write_temp(path, b"")?;
            let line = format!("{command} > {}", params::quote(&path.to_string_lossy()));
            let mut shell = dc_core::host::shell(&line);
            shell.current_dir(&self.dir);
            dc_core::host::command(shell, dc_core::host::Lifetime::Ours).status()?;
        }
        let lower = self.command.to_uppercase();
        let unquoted = || dc_core::params::split_args(&self.params).map(|a| a.join(" "));
        let marker = |m: &str| lower.contains(m);
        if marker("{!SHELL}") {
            return dc_platform::launch::run_in_terminal(
                &self.params,
                &self.dir,
                true,
                &self.tools.terminals,
            );
        }
        if marker("{!TERMANDCLOSE}") || marker("{!TERMSTAYOPEN}") {
            let line = unquoted().unwrap_or_else(|| self.params.clone());
            return dc_platform::launch::run_in_terminal(
                &line,
                &self.dir,
                marker("{!TERMSTAYOPEN}"),
                &self.tools.terminals,
            );
        }
        if marker("{!EDITOR}") || marker("{!DC-EDITOR}") {
            let file = unquoted().unwrap_or_else(|| self.params.clone());
            return self.tools.view_or_edit(Path::new(&file), true);
        }
        if marker("{!VIEWER}") || marker("{!DC-VIEWER}") {
            let file = unquoted().unwrap_or_else(|| self.params.clone());
            return self.tools.view_or_edit(Path::new(&file), false);
        }
        if self.command.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "no command",
            ));
        }
        if let Some(keep_open) = self.terminal {
            let line = if self.params.is_empty() {
                self.command.clone()
            } else {
                format!("{} {}", self.command, self.params)
            };
            return dc_platform::launch::run_in_terminal(
                &line,
                &self.dir,
                keep_open,
                &self.tools.terminals,
            );
        }
        dc_platform::launch::run_with(&self.command, &self.params, &self.dir)
    }
}

pub(crate) fn write_temp(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        let mut maker = std::fs::DirBuilder::new();
        maker.recursive(true);
        // Names of files, and what programs print, are the user's own.
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut maker, 0o700);
        maker.create(dir)?;
    }
    std::fs::write(path, contents)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captions_and_hints_come_from_upstream() {
        assert_eq!(command_caption("cm_Refresh"), Some("&Refresh"));
        assert_eq!(command_hint("cm_refresh"), "Refresh");
        assert_eq!(command_hint("cm_BriefView"), "Brief View");
        assert_eq!(command_hint("cm_Nope"), "cm_Nope");
        assert_eq!(
            label(&ToolItem::command("cm_MarkPlus")),
            "Select a Group..."
        );
    }

    #[test]
    fn caption_table_is_sorted_for_binary_search() {
        let names: Vec<String> = crate::captions::CAPTIONS
            .iter()
            .map(|(n, _, _)| n.to_lowercase())
            .collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
    }

    #[test]
    fn default_bar_icons_are_embedded() {
        for item in dc_config::toolbar::default_items() {
            if let Some(button) = item.button() {
                assert!(
                    embedded_icon(&button.icon, 32).is_some(),
                    "{} has no icon",
                    button.icon
                );
            }
        }
    }

    #[test]
    fn edited_command_lines() {
        assert_eq!(
            split_command_line("\"/opt/my app/run\" -x y"),
            ("/opt/my app/run".to_owned(), "-x y".to_owned())
        );
        assert_eq!(
            split_command_line("xterm -e top"),
            ("xterm".to_owned(), "-e top".to_owned())
        );
    }

    #[cfg(unix)]
    fn tool(path: &str, parameters: &str) -> ExternalTool {
        ExternalTool {
            enabled: true,
            path: path.into(),
            parameters: parameters.into(),
            ..Default::default()
        }
    }

    // Quoted as for the shell there.
    #[cfg(unix)]
    #[test]
    fn external_tool_command_lines() {
        let file = Path::new("/data/my file.txt");
        let launch = |t: &ExternalTool| tool_launch(t, file, Tools::default());

        // No %p or %f: the quoted name goes at the end.
        let l = launch(&tool("less", "-N"));
        assert_eq!(
            (l.command.as_str(), l.params.as_str()),
            ("less", "-N /data/my\\ file.txt")
        );
        assert_eq!(l.dir, Path::new("/data"));
        assert_eq!(l.terminal, None);
        assert_eq!(launch(&tool("less", "")).params, "/data/my\\ file.txt");
        // A name with a percent sign is not expanded.
        let odd = tool_launch(&tool("less", ""), Path::new("/d/100%p"), Tools::default());
        assert_eq!(odd.params, "/d/100%p");
        // %p and %f: where the user put them, with the other variables.
        let l = launch(&tool("code", "--goto %p:1 --cwd %D"));
        assert_eq!(l.params, "--goto /data/my\\ file.txt:1 --cwd /data");
        assert_eq!(launch(&tool("x", "%f")).params, "my\\ file.txt");
        // A prompt takes its default.
        assert_eq!(
            launch(&tool("x", "%[Line?;7] %p")).params,
            "7 /data/my\\ file.txt"
        );
        // The terminal switches of the tool, else %t in the parameters.
        let mut vim = tool("vim", "");
        vim.run_in_terminal = true;
        assert_eq!(launch(&vim).terminal, Some(false));
        vim.keep_terminal_open = true;
        assert_eq!(launch(&vim).terminal, Some(true));
        assert_eq!(launch(&tool("vim", "%t1")).terminal, Some(true));
    }

    #[test]
    fn prompts_are_answered_in_order() {
        let mut collect = Collect::new(&["a".to_owned()]);
        assert_eq!(collect.ask("one", "1"), Some("a".to_owned()));
        assert_eq!(collect.ask("two", "2"), Some("2".to_owned()));
        assert_eq!(collect.ask("three", "3"), Some("3".to_owned()));
        assert_eq!(collect.prompt, Some(("two".to_owned(), "2".to_owned())));
    }
}
