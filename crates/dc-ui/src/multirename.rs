// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! `cm_MultiRename` (Ctrl+M): the Multi-rename window (upstream
//! `TfrmMultiRename`, `doublecmd/src/fmultirename.pas`). Its own window,
//! as Find Files; the preview follows every change. Rename (F9) runs a
//! `BatchRenameOperation` through the operation queue and closes the
//! window; questions (a target exists) appear in the main window.
//!
//! Names that come out the same get " (1)", " (2)" (upstream asks first;
//! here the preview shows them before anything is renamed).
//!
//! Presets (upstream `cm_LoadPreset`, `cm_SavePreset[As]`,
//! `cm_RenamePreset`, `cm_DeletePreset`) live in the settings; the form
//! as it was at closing is "[The last used]". A names list (from a file,
//! the clipboard or the text editor: `cm_LoadNamesFromFile`,
//! `cm_LoadNamesFromClipboard`, `cm_EditNames`, `cm_EditNewNames`)
//! replaces the masks until Reset. `[V:x]` variables are asked for when
//! renaming. Questions upstream asks in message boxes appear in a bar
//! above the list.
//!
//! `[=Plugin(name).field{unit}]` masks (fields of content plugins) and
//! `[=DC()…]` are read in the background; they stay as typed until then.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use dc_config::rename::{ExitModified, LaunchBehavior, LogMode, RenamePreset};
use dc_core::{
    Control,
    options::FileExists,
    rename::{RenameItem, RenameRules, Renamer, Style, is_valid_name, parse_names},
};
use dc_vfs_local::rename::{BatchRenameOperation, RenameLog};
use dc_vfs_net::Server;
use gpui::{
    AnyWindowHandle, App, AppContext as _, ClickEvent, Context, Entity, FocusHandle, Focusable,
    KeyDownEvent, PathPromptOptions, Render, SharedString, Subscription, UniformListScrollHandle,
    WeakEntity, Window, div, prelude::*, px, size, uniform_list,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, IndexPath, Root, TitleBar,
    button::Button,
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    select::{Select, SelectEvent, SelectState},
};

use futures::{StreamExt as _, channel::mpsc};

use crate::{
    buttons::{ButtonIcon, ButtonRow, icon_button},
    config::Config,
    content,
    dialog::button,
    i18n::{tr, trf},
    ops::Planned,
    panel::FilePanel,
    workspace::Workspace,
};

const STYLES: [&str; 5] = [
    "No change",
    "UPPERCASE",
    "lowercase",
    "First letter upper case",
    "First Letter Of Every Word",
];
const WIDTHS: [&str; 10] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "10"];
/// Upstream `rsMulRenLastPreset`.
const LAST_USED: &str = "[The last used]";
/// Upstream `sDEFAULTLOGFILENAME`.
const DEFAULT_LOG: &str = "default.log";

/// Masks the buttons insert (upstream's mask menu, the common ones).
const MASKS: [(&str, &str); 9] = [
    ("[N]", "Name"),
    ("[E]", "Extension"),
    ("[C]", "Counter"),
    ("[P-1]", "Parent folder"),
    ("[YYYY]-[MM]-[DD]", "Date"),
    ("[hh]-[nn]-[ss]", "Time"),
    ("[N1:3]", "Part of name"),
    ("[V:Value]", "Variable"),
    ("[G]", "GUID"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flag {
    Regex,
    Substitutions,
    CaseSensitive,
    OnlyFirst,
    IncludeExt,
}

const FLAGS: [(Flag, &str); 5] = [
    (Flag::Regex, "Regular expressions"),
    (Flag::Substitutions, "Use substitution ($1)"),
    (Flag::CaseSensitive, "Case sensitive"),
    (Flag::OnlyFirst, "First match only"),
    (Flag::IncludeExt, "Also in the extension"),
];

/// The window's commands (upstream `cm_*` of `TfrmMultiRename`), for
/// keys and menus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    /// `cm_ResetAll` (Ctrl+R).
    Reset,
    /// `cm_LoadNamesFromFile` (F3).
    LoadNamesFromFile,
    /// `cm_LoadNamesFromClipboard`.
    LoadNamesFromClipboard,
    /// `cm_EditNames` (F4).
    EditNames,
    /// `cm_EditNewNames` (Shift+F4).
    EditNewNames,
    /// `cm_LoadPreset`; `None` is "[The last used]" (Alt+0..9).
    LoadPreset(Option<usize>),
    /// `cm_SavePreset` (Ctrl+S).
    SavePreset,
    /// `cm_SavePresetAs` (F12).
    SavePresetAs,
    /// `cm_RenamePreset` (Shift+F6).
    RenamePreset,
    /// `cm_DeletePreset` (Ctrl+D).
    DeletePreset,
    /// `cm_ViewRenameLogFile`.
    ViewLog,
}

/// Values being found out for `[=function]` masks. Dropping it stops that.
struct Reading {
    wanted: Vec<String>,
    control: Control,
    _task: gpui::Task<()>,
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.control.cancel();
    }
}

/// What happens after a changed preset was dealt with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum After {
    Close,
    Load(Option<usize>),
}

/// A yes/no question in the bar.
#[derive(Clone, Debug)]
enum Confirm {
    /// Save as: a preset of this name exists (upstream `rsMsgPresetAlreadyExists`).
    Overwrite(String),
    /// Rename preset `index` to `name`, which another preset has.
    ReplaceOnRename { index: usize, name: String },
    /// Delete preset `index` (upstream `rsMsgPresetConfigDelete`).
    Delete(usize),
    /// The preset was changed: save it first? (upstream
    /// `rsMulRenSaveModifiedPreset`, yes/no/cancel).
    SaveModified(After),
}

/// The bar above the list.
enum Prompt {
    /// A preset name for Save as (`rename` false) or Rename.
    PresetName {
        rename: bool,
        input: Entity<InputState>,
    },
    Confirm {
        text: String,
        action: Confirm,
    },
    /// Values for `[V:x]` (upstream asks one by one).
    Variables {
        fields: Vec<(String, Entity<InputState>)>,
    },
    /// A names list is open in the text editor.
    Editor {
        path: PathBuf,
    },
}

type Choice = Entity<SelectState<Vec<SharedString>>>;

/// A Multi-rename window.
pub struct MultiRenameWindow {
    /// Where [`Self::items`] are, if not on the local disk.
    server: Option<Server>,
    focus: FocusHandle,
    workspace: WeakEntity<Workspace>,
    main_window: AnyWindowHandle,
    panel: WeakEntity<FilePanel>,
    items: Vec<RenameItem>,
    /// What the `[=function]` masks gave, by item and function.
    functions: HashMap<(usize, String), String>,
    /// Finding more of them out.
    reading: Option<Reading>,
    name_mask: Entity<InputState>,
    ext_mask: Entity<InputState>,
    find: Entity<InputState>,
    replace: Entity<InputState>,
    counter_start: Entity<InputState>,
    counter_step: Entity<InputState>,
    counter_width: Choice,
    name_style: Choice,
    ext_style: Choice,
    presets: Choice,
    log_file: Entity<InputState>,
    flags: Vec<Flag>,
    log: bool,
    log_append: bool,
    /// The preset's own log settings while the shared log is used
    /// (upstream `FbRememberLog` …), so saving keeps them.
    kept_log: (bool, String, bool),
    /// The loaded preset; `None` is "[The last used]".
    preset: Option<usize>,
    /// Names replacing the masks, and where they came from.
    names: Option<(Vec<String>, String)>,
    /// Last values given to variables (upstream
    /// `FslVariableSuggestion*`).
    suggestions: HashMap<String, String>,
    prompt: Option<Prompt>,
    /// A message for the status line until the next change.
    note: Option<(String, bool)>,
    /// The mask field the mask buttons insert into.
    ext_target: bool,
    /// The preview: new names, or why there are none.
    preview: Result<Vec<String>, String>,
    duplicates: bool,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

/// Opens a Multi-rename window for `items` of `panel` (Ctrl+M).
pub(crate) fn open(
    workspace: WeakEntity<Workspace>,
    main_window: AnyWindowHandle,
    panel: WeakEntity<FilePanel>,
    items: Vec<RenameItem>,
    server: Option<Server>,
    cx: &mut App,
) {
    let bounds = gpui::Bounds::centered(None, size(px(940.0), px(740.0)), cx);
    let opened = cx.open_window(
        crate::chrome::window_options(bounds, size(px(640.0), px(480.0))),
        |window, cx| {
            window.set_window_title(tr("Multi-rename — RR Commander"));
            let view = cx.new(|cx| {
                MultiRenameWindow::new(workspace, main_window, panel, (items, server), window, cx)
            });
            let weak = view.downgrade();
            window.on_window_should_close(cx, move |_, cx| {
                weak.update(cx, |this, cx| this.leave(After::Close, cx))
                    .unwrap_or(true)
            });
            let focus = view.read(cx).name_mask.clone();
            focus.update(cx, |input, cx| input.focus(window, cx));
            cx.new(|cx| Root::new(view, window, cx))
        },
    );
    if let Err(err) = opened {
        tracing::error!("cannot open the Multi-rename window: {err:#}");
    }
}

fn preset_items(cx: &App) -> Vec<SharedString> {
    std::iter::once(SharedString::from(LAST_USED))
        .chain(
            Config::get(cx)
                .settings
                .multi_rename
                .presets
                .iter()
                .map(|p| SharedString::from(p.name.clone())),
        )
        .collect()
}

impl MultiRenameWindow {
    fn new(
        workspace: WeakEntity<Workspace>,
        main_window: AnyWindowHandle,
        panel: WeakEntity<FilePanel>,
        (items, server): (Vec<RenameItem>, Option<Server>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = Vec::new();
        let mut input = |text: &str, cx: &mut Context<Self>| {
            let state = cx.new(|cx| InputState::new(window, cx).default_value(text.to_owned()));
            subscriptions.push(cx.subscribe_in(
                &state,
                window,
                |this: &mut Self, state, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => this.refresh(cx),
                    InputEvent::Focus => {
                        if *state == this.name_mask {
                            this.ext_target = false;
                        } else if *state == this.ext_mask {
                            this.ext_target = true;
                        }
                    }
                    InputEvent::PressEnter { .. } => {
                        if this.prompt.is_none() {
                            this.rename(window, cx);
                        }
                    }
                    InputEvent::Blur => {}
                },
            ));
            state
        };
        let name_mask = input("[N]", cx);
        let ext_mask = input("[E]", cx);
        let find = input("", cx);
        let replace = input("", cx);
        let counter_start = input("1", cx);
        let counter_step = input("1", cx);
        let log_file = input("", cx);
        let mut choice = |items: Vec<SharedString>, cx: &mut Context<Self>| {
            cx.new(|cx| SelectState::new(items, Some(IndexPath::new(0)), window, cx))
        };
        let strings =
            |list: &[&'static str]| list.iter().map(|s| SharedString::from(tr(s))).collect();
        let counter_width = choice(strings(&WIDTHS), cx);
        let name_style = choice(strings(&STYLES), cx);
        let ext_style = choice(strings(&STYLES), cx);
        let presets = choice(preset_items(cx), cx);
        for state in [&counter_width, &name_style, &ext_style] {
            subscriptions.push(cx.subscribe(
                state,
                |this: &mut Self, _, _: &SelectEvent<Vec<SharedString>>, cx| this.refresh(cx),
            ));
        }
        subscriptions.push(cx.subscribe_in(
            &presets,
            window,
            |this: &mut Self, state, _: &SelectEvent<Vec<SharedString>>, window, cx| {
                let row = state.read(cx).selected_index(cx).map_or(0, |i| i.row);
                this.command(Command::LoadPreset(row.checked_sub(1)), window, cx);
            },
        ));
        let mut this = Self {
            server,
            focus: cx.focus_handle(),
            workspace,
            main_window,
            panel,
            items,
            functions: HashMap::new(),
            reading: None,
            name_mask,
            ext_mask,
            find,
            replace,
            counter_start,
            counter_step,
            counter_width,
            name_style,
            ext_style,
            presets,
            log_file,
            flags: Vec::new(),
            log: false,
            log_append: false,
            kept_log: (false, String::new(), false),
            preset: None,
            names: None,
            suggestions: HashMap::new(),
            prompt: None,
            note: None,
            ext_target: false,
            preview: Ok(Vec::new()),
            duplicates: false,
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        // Their fields are in the "Plugin" menu.
        drop(content::preload());
        // Upstream `FormCreate`: reset, then what the options say.
        this.reset(window, cx);
        let m = &Config::get(cx).settings.multi_rename;
        let start = match m.launch {
            LaunchBehavior::LastUsed => Some(None),
            LaunchBehavior::LastPreset => Some(m.find(&m.last_preset)),
            LaunchBehavior::Fresh => None,
        };
        if let Some(preset) = start {
            this.load_preset(preset, window, cx);
        }
        this
    }

    fn value(input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().to_string()
    }

    fn set(input: &Entity<InputState>, text: &str, window: &mut Window, cx: &mut App) {
        input.update(cx, |input, cx| input.set_value(text.to_owned(), window, cx));
    }

    fn selected(choice: &Choice, cx: &App) -> usize {
        choice
            .read(cx)
            .selected_index(cx)
            .map_or(0, |index| index.row)
    }

    fn select(choice: &Choice, row: usize, window: &mut Window, cx: &mut App) {
        choice.update(cx, |state, cx| {
            state.set_selected_index(Some(IndexPath::new(row)), window, cx)
        });
    }

    fn has(&self, flag: Flag) -> bool {
        self.flags.contains(&flag)
    }

    fn rules(&self, cx: &App) -> Result<RenameRules, String> {
        let number = |input: &Entity<InputState>, what: &str| {
            let text = Self::value(input, cx);
            text.trim()
                .parse::<i64>()
                .map_err(|_| format!("{what}: {text} is not a whole number"))
        };
        let style = |choice: &Choice| Style::from_index(Self::selected(choice, cx));
        Ok(RenameRules {
            name_mask: Self::value(&self.name_mask, cx),
            ext_mask: Self::value(&self.ext_mask, cx),
            find: Self::value(&self.find, cx),
            replace: Self::value(&self.replace, cx),
            regex: self.has(Flag::Regex),
            use_substitutions: self.has(Flag::Substitutions),
            case_sensitive: self.has(Flag::CaseSensitive),
            only_first: self.has(Flag::OnlyFirst),
            include_ext: self.has(Flag::IncludeExt),
            name_style: style(&self.name_style),
            ext_style: style(&self.ext_style),
            counter_start: number(&self.counter_start, tr("Counter start"))?,
            counter_step: number(&self.counter_step, tr("Counter step"))?,
            counter_width: Self::selected(&self.counter_width, cx) + 1,
            invalid_char: Config::get(cx).settings.multi_rename.invalid_char.clone(),
        })
    }

    fn renamer(&self, variables: HashMap<String, String>, cx: &App) -> Result<Renamer, String> {
        let rules = self.rules(cx)?;
        let renamer = Renamer::new(rules).map_err(|err| err.to_string())?;
        Ok(renamer
            .with_variables(variables)
            .with_functions(self.functions.clone())
            .with_names(self.names.as_ref().map(|(names, _)| names.clone())))
    }

    /// Finds out in the background what the masks need and is not known.
    fn read_functions(&mut self, cx: &mut Context<Self>) {
        let mut wanted = match (&self.names, self.rules(cx)) {
            (None, Ok(rules)) => rules.functions(),
            _ => Vec::new(),
        };
        if self.server.is_some() {
            // Plugins read local files.
            wanted.clear();
        }
        let last = self.items.len().saturating_sub(1);
        // In the order of the items, so the last one tells.
        wanted.retain(|f| !self.functions.contains_key(&(last, f.clone())));
        if self.reading.as_ref().is_some_and(|r| r.wanted == wanted) {
            return;
        }
        self.reading = None;
        if wanted.is_empty() || self.items.is_empty() {
            return;
        }
        let control = Control::new();
        let paths: Vec<PathBuf> = self.items.iter().map(|i| i.dir.join(&i.name)).collect();
        let (sender, mut receiver) = mpsc::unbounded();
        let (worker, functions) = (control.clone(), wanted.clone());
        drop(crate::location::off_ui(move || {
            for (index, path) in paths.iter().enumerate() {
                let mut values = Vec::new();
                for function in &functions {
                    let result = content::function_text(function, path, &worker);
                    if worker.is_cancelled() {
                        return;
                    }
                    let (text, problem) = match result {
                        Ok(text) => (text, None),
                        Err(err) => (String::new(), Some(err.to_string())),
                    };
                    values.push(((index, function.clone()), text, problem));
                }
                if sender.unbounded_send(values).is_err() {
                    return;
                }
            }
        }));
        let task = cx.spawn(async move |this, cx| {
            let mut problem = None;
            while let Some(mut values) = receiver.next().await {
                while let Ok(more) = receiver.try_recv() {
                    values.extend(more);
                }
                let alive = this.update(cx, |this, cx| {
                    for (key, text, error) in values {
                        this.functions.insert(key, text);
                        problem = problem.take().or(error);
                    }
                    this.preview(cx);
                });
                if alive.is_err() {
                    return;
                }
                // Not for every file: the preview covers all of them.
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(200))
                    .await;
            }
            this.update(cx, |this, cx| {
                this.reading = None;
                if let Some(problem) = problem {
                    this.say(problem, false, cx);
                }
                cx.notify();
            })
            .ok();
        });
        self.reading = Some(Reading {
            wanted,
            control,
            _task: task,
        });
    }

    /// Recomputes the preview.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.read_functions(cx);
        self.preview(cx);
    }

    fn preview(&mut self, cx: &mut Context<Self>) {
        self.note = None;
        let preview = self
            .renamer(HashMap::new(), cx)
            .map(|renamer| renamer.new_names(&self.items));
        (self.preview, self.duplicates) = match preview {
            Ok((names, duplicates)) => (Ok(names), duplicates),
            Err(message) => (Err(message), false),
        };
        cx.notify();
    }

    fn say(&mut self, text: impl Into<String>, error: bool, cx: &mut Context<Self>) {
        self.note = Some((text.into(), error));
        cx.notify();
    }

    fn toggle(&mut self, flag: Flag, cx: &mut Context<Self>) {
        if let Some(i) = self.flags.iter().position(|&f| f == flag) {
            self.flags.remove(i);
        } else {
            self.flags.push(flag);
        }
        self.refresh(cx);
    }

    fn insert_mask(&mut self, mask: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.names.is_some() {
            return;
        }
        let target = if self.ext_target {
            self.ext_mask.clone()
        } else {
            self.name_mask.clone()
        };
        target.update(cx, |input, cx| {
            input.focus(window, cx);
            input.insert(mask.to_owned(), window, cx);
        });
        self.refresh(cx);
    }

    // --- Presets ------------------------------------------------------------

    /// The form as a preset called `name` (upstream `SavePreset`).
    fn form(&self, name: &str, cx: &App) -> RenamePreset {
        let shared = Config::get(cx).settings.multi_rename.log_mode == LogMode::AppendSame;
        let (log, log_file, log_append) = if shared {
            self.kept_log.clone()
        } else {
            (self.log, Self::value(&self.log_file, cx), self.log_append)
        };
        RenamePreset {
            name: name.to_owned(),
            name_mask: Self::value(&self.name_mask, cx),
            ext_mask: Self::value(&self.ext_mask, cx),
            name_style: Self::selected(&self.name_style, cx),
            ext_style: Self::selected(&self.ext_style, cx),
            find: Self::value(&self.find, cx),
            replace: Self::value(&self.replace, cx),
            include_ext: self.has(Flag::IncludeExt),
            regex: self.has(Flag::Regex),
            use_substitutions: self.has(Flag::Substitutions),
            case_sensitive: self.has(Flag::CaseSensitive),
            only_first: self.has(Flag::OnlyFirst),
            counter_start: Self::value(&self.counter_start, cx),
            counter_step: Self::value(&self.counter_step, cx),
            counter_width: Self::selected(&self.counter_width, cx) + 1,
            log,
            log_file,
            log_append,
        }
    }

    /// Fills the form from `p` (upstream `cm_LoadPreset`).
    fn apply(&mut self, p: &RenamePreset, window: &mut Window, cx: &mut Context<Self>) {
        for (input, text) in [
            (&self.name_mask, &p.name_mask),
            (&self.ext_mask, &p.ext_mask),
            (&self.find, &p.find),
            (&self.replace, &p.replace),
            (&self.counter_start, &p.counter_start),
            (&self.counter_step, &p.counter_step),
        ] {
            Self::set(input, text, window, cx);
        }
        Self::select(&self.name_style, p.name_style.min(4), window, cx);
        Self::select(&self.ext_style, p.ext_style.min(4), window, cx);
        Self::select(
            &self.counter_width,
            p.counter_width.clamp(1, 10) - 1,
            window,
            cx,
        );
        self.flags = [
            (Flag::IncludeExt, p.include_ext),
            (Flag::Regex, p.regex),
            (Flag::Substitutions, p.use_substitutions),
            (Flag::CaseSensitive, p.case_sensitive),
            (Flag::OnlyFirst, p.only_first),
        ]
        .into_iter()
        .filter_map(|(flag, on)| on.then_some(flag))
        .collect();
        self.kept_log = (p.log, p.log_file.clone(), p.log_append);
        if Config::get(cx).settings.multi_rename.log_mode == LogMode::PerPreset {
            self.log = p.log;
            self.log_append = p.log_append;
            Self::set(&self.log_file, &p.log_file, window, cx);
        }
        self.refresh(cx);
    }

    /// Upstream `cm_ResetAll`: the default form, the masks back.
    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let default_log = self
            .items
            .first()
            .filter(|_| self.server.is_none())
            .map(|item| item.dir.join(DEFAULT_LOG).display().to_string())
            .unwrap_or_else(|| DEFAULT_LOG.to_owned());
        let preset = RenamePreset {
            log_file: default_log,
            ..RenamePreset::default()
        };
        self.apply(&preset, window, cx);
        let m = &Config::get(cx).settings.multi_rename;
        if m.log_mode == LogMode::AppendSame {
            self.log = true;
            self.log_append = true;
            let file = m.shared_log_file();
            Self::set(&self.log_file, &file, window, cx);
        }
        self.names = None;
        self.preset = None;
        Self::select(&self.presets, 0, window, cx);
        self.refresh(cx);
    }

    fn load_preset(&mut self, which: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let m = &Config::get(cx).settings.multi_rename;
        let (preset, which) = match which.and_then(|i| m.presets.get(i).map(|p| (p.clone(), i))) {
            Some((p, i)) => (Some(p), Some(i)),
            None => (m.last_used.clone(), None),
        };
        if let Some(p) = preset {
            self.apply(&p, window, cx);
        }
        self.preset = which;
        Self::select(&self.presets, which.map_or(0, |i| i + 1), window, cx);
        self.refresh(cx);
    }

    fn preset_name(&self, cx: &App) -> Option<String> {
        let m = &Config::get(cx).settings.multi_rename;
        self.preset
            .and_then(|i| m.presets.get(i))
            .map(|p| p.name.clone())
    }

    /// Whether the loaded preset differs from the form.
    fn modified(&self, cx: &App) -> bool {
        let m = &Config::get(cx).settings.multi_rename;
        self.preset
            .and_then(|i| m.presets.get(i))
            .is_some_and(|p| !p.same_form(&self.form(&p.name, cx)))
    }

    /// Upstream `isOkToLosePresetModification`: whether to go on to
    /// `after` now; asks in the bar first when the options say so.
    fn leave(&mut self, after: After, cx: &mut Context<Self>) -> bool {
        if !self.modified(cx) || self.names.is_some() {
            return self.left(after, cx);
        }
        match Config::get(cx).settings.multi_rename.exit_modified {
            ExitModified::Ignore => self.left(after, cx),
            ExitModified::Save => {
                self.save_preset(cx);
                self.left(after, cx)
            }
            ExitModified::Ask => {
                let name = self.preset_name(cx).unwrap_or_default();
                self.prompt = Some(Prompt::Confirm {
                    text: trf!("\"{name}\" preset has been modified. Save it now?", name),
                    action: Confirm::SaveModified(after),
                });
                cx.notify();
                false
            }
        }
    }

    /// Before closing, the form is kept as "[The last used]" (upstream
    /// `FormClose`).
    fn left(&mut self, after: After, cx: &mut Context<Self>) -> bool {
        if after == After::Close {
            self.keep_last_used(cx);
        }
        true
    }

    fn keep_last_used(&mut self, cx: &mut Context<Self>) {
        let last = self.form("", cx);
        let last_preset = self.preset_name(cx).unwrap_or_default();
        let result = cx.update_global::<Config, _>(|config, _| {
            let m = &mut config.settings.multi_rename;
            m.last_used = Some(last);
            m.last_preset = last_preset;
            config.save()
        });
        if let Err(err) = result {
            tracing::warn!("Multi-rename settings not saved: {err}");
        }
    }

    /// Stores the form under the loaded preset's name.
    fn save_preset(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.preset_name(cx) else {
            return self.say(tr("Choose a preset first, or use Save as (F12)"), true, cx);
        };
        self.store(name, cx);
    }

    /// Stores the form as preset `name` and selects it.
    fn store(&mut self, name: String, cx: &mut Context<Self>) -> Option<usize> {
        let preset = self.form(&name, cx);
        let result = cx.update_global::<Config, _>(|config, _| {
            let index = config.settings.multi_rename.save(preset);
            config.save().map(|()| index)
        });
        match result {
            Ok(index) => {
                self.preset = Some(index);
                self.say(trf!("Preset {name} saved", name), false, cx);
                Some(index)
            }
            Err(err) => {
                self.say(trf!("Preset not saved: {err}", err), true, cx);
                None
            }
        }
    }

    /// The preset list changed: new items, the loaded one selected.
    fn refill_presets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = preset_items(cx);
        let row = self.preset.map_or(0, |i| i + 1);
        self.presets.update(cx, |state, cx| {
            state.set_items(items, window, cx);
            state.set_selected_index(Some(IndexPath::new(row)), window, cx);
        });
        cx.notify();
    }

    fn ask_name(&mut self, rename: bool, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.preset_name(cx);
        if rename && current.is_none() {
            return self.say(tr("Choose a preset to rename"), true, cx);
        }
        let text = current.unwrap_or_else(|| tr("Preset name").to_owned());
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
        let sub = cx.subscribe_in(
            &input,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.prompt_ok(window, cx);
                }
            },
        );
        self._subscriptions.push(sub);
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.prompt = Some(Prompt::PresetName { rename, input });
        cx.notify();
    }

    fn confirm(&mut self, text: String, action: Confirm, cx: &mut Context<Self>) {
        self.prompt = Some(Prompt::Confirm { text, action });
        cx.notify();
    }

    /// OK / Yes in the bar.
    fn prompt_ok(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompt.take() else {
            return;
        };
        match prompt {
            Prompt::PresetName { rename, input } => {
                let name = Self::value(&input, cx).trim().to_owned();
                if name.is_empty() {
                    return cx.notify();
                }
                let m = &Config::get(cx).settings.multi_rename;
                let other = m.find(&name);
                if rename {
                    let Some(index) = self.preset else {
                        return cx.notify();
                    };
                    match other {
                        Some(other) if other != index => self.confirm(
                            format!("A preset called \"{name}\" exists. Replace it?"),
                            Confirm::ReplaceOnRename { index, name },
                            cx,
                        ),
                        _ => self.do_rename_preset(index, name, window, cx),
                    }
                } else if other.is_some() && other != self.preset {
                    self.confirm(
                        trf!("Preset \"{name}\" already exists. Overwrite?", name),
                        Confirm::Overwrite(name),
                        cx,
                    );
                } else {
                    self.store(name, cx);
                    self.refill_presets(window, cx);
                }
            }
            Prompt::Confirm { action, .. } => match action {
                Confirm::Overwrite(name) => {
                    self.store(name, cx);
                    self.refill_presets(window, cx);
                }
                Confirm::ReplaceOnRename { index, name } => {
                    self.do_rename_preset(index, name, window, cx)
                }
                Confirm::Delete(index) => self.do_delete_preset(index, window, cx),
                Confirm::SaveModified(after) => {
                    self.save_preset(cx);
                    self.after(after, window, cx);
                }
            },
            Prompt::Variables { fields } => {
                let values: HashMap<String, String> = fields
                    .iter()
                    .map(|(name, input)| (name.clone(), Self::value(input, cx)))
                    .collect();
                self.suggestions.extend(values.clone());
                self.rename_with(values, window, cx);
            }
            Prompt::Editor { path } => self.load_edited(path, cx),
        }
    }

    /// No in the bar: only the changed-preset question goes on.
    fn prompt_no(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Prompt::Confirm {
            action: Confirm::SaveModified(after),
            ..
        }) = self.prompt.take()
        {
            self.after(after, window, cx);
        }
        cx.notify();
    }

    /// Cancel / Esc in the bar.
    fn prompt_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.prompt.take() {
            Some(Prompt::Editor { path }) => remove_temp(&path),
            Some(Prompt::Confirm {
                action: Confirm::SaveModified(After::Load(_)),
                ..
            }) => {
                // The list shows the preset that stays loaded.
                Self::select(&self.presets, self.preset.map_or(0, |i| i + 1), window, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    fn after(&mut self, after: After, window: &mut Window, cx: &mut Context<Self>) {
        match after {
            After::Close => {
                self.keep_last_used(cx);
                window.remove_window();
            }
            After::Load(which) => self.load_preset(which, window, cx),
        }
    }

    fn do_rename_preset(
        &mut self,
        index: usize,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = cx.update_global::<Config, _>(|config, _| {
            let index = config.settings.multi_rename.rename(index, &name);
            config.save().map(|()| index)
        });
        match result {
            Ok(index) => self.preset = Some(index),
            Err(err) => self.say(trf!("Presets not saved: {err}", err), true, cx),
        }
        self.refill_presets(window, cx);
    }

    fn do_delete_preset(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let result = cx.update_global::<Config, _>(|config, _| {
            let list = &mut config.settings.multi_rename.presets;
            if index < list.len() {
                list.remove(index);
            }
            config.save()
        });
        if let Err(err) = result {
            self.say(trf!("Presets not saved: {err}", err), true, cx);
        }
        self.preset = None;
        self.refill_presets(window, cx);
    }

    // --- Names lists --------------------------------------------------------

    /// Upstream `LoadNamesFromList`: one line per file, or an error.
    fn load_names(&mut self, text: &str, source: String, cx: &mut Context<Self>) {
        match parse_names(text, self.items.len()) {
            Ok(names) => {
                self.names = Some((names, source));
                self.refresh(cx);
            }
            Err(message) => self.say(message, true, cx),
        }
    }

    fn load_names_from_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("Load names").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let path = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Err(err)) => {
                    this.update(cx, |this, cx| {
                        this.say(trf!("No file chooser: {err}", err), true, cx)
                    })
                    .ok();
                    None
                }
                _ => None,
            };
            let Some(path) = path else {
                return;
            };
            let read = {
                let path = path.clone();
                crate::location::file_task(move || std::fs::read_to_string(path)).await
            };
            this.update(cx, |this, cx| match read {
                Ok(text) => this.load_names(&text, path.display().to_string(), cx),
                Err(err) => this.say(format!("{}: {err}", path.display()), true, cx),
            })
            .ok();
        })
        .detach();
    }

    /// Upstream `cm_EditNames` / `cm_EditNewNames`: the old (or the
    /// loaded) names, or the new ones, in the text editor; Load reads
    /// them back.
    fn edit_names(&mut self, new_names: bool, cx: &mut Context<Self>) {
        let lines: Vec<String> = if new_names {
            match &self.preview {
                Ok(names) => names.clone(),
                Err(message) => return self.say(message.clone(), true, cx),
            }
        } else {
            match &self.names {
                Some((names, _)) => names.clone(),
                None => self.items.iter().map(|i| i.name.clone()).collect(),
            }
        };
        if let Some(Prompt::Editor { path }) = self.prompt.take() {
            remove_temp(&path);
        }
        let path = temp_names_path();
        let mut text = lines.join("\n");
        text.push('\n');
        let written = std::fs::write(&path, text).and_then(|()| dc_platform::apps::edit(&path));
        match written {
            Ok(()) => {
                self.prompt = Some(Prompt::Editor { path });
                cx.notify();
            }
            Err(err) => {
                remove_temp(&path);
                self.say(trf!("Cannot open the editor: {err}", err), true, cx);
            }
        }
    }

    fn load_edited(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let read = std::fs::read_to_string(&path);
        remove_temp(&path);
        match read {
            Ok(text) => self.load_names(&text, "the editor".into(), cx),
            Err(err) => self.say(format!("{}: {err}", path.display()), true, cx),
        }
    }

    // --- Commands -----------------------------------------------------------

    fn command(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        let names_loaded = self.names.is_some();
        match command {
            Command::Reset => self.reset(window, cx),
            Command::LoadNamesFromFile => self.load_names_from_file(window, cx),
            Command::LoadNamesFromClipboard => {
                match cx.read_from_clipboard().and_then(|item| item.text()) {
                    Some(text) => self.load_names(&text, "the clipboard".into(), cx),
                    None => self.say(tr("The clipboard holds no text"), true, cx),
                }
            }
            Command::EditNames => self.edit_names(false, cx),
            Command::EditNewNames => self.edit_names(true, cx),
            Command::LoadPreset(which) if !names_loaded => {
                let exists =
                    which.is_none_or(|i| i < Config::get(cx).settings.multi_rename.presets.len());
                if exists && self.leave(After::Load(which), cx) {
                    self.load_preset(which, window, cx);
                }
            }
            Command::SavePreset if !names_loaded => self.save_preset(cx),
            Command::SavePresetAs if !names_loaded => self.ask_name(false, window, cx),
            Command::RenamePreset if !names_loaded => self.ask_name(true, window, cx),
            Command::DeletePreset if !names_loaded => match self.preset_name(cx) {
                Some(name) => self.confirm(
                    trf!("Delete preset \"{name}\"?", name),
                    Confirm::Delete(self.preset.unwrap_or_default()),
                    cx,
                ),
                None => self.say(tr("Choose a preset to delete"), true, cx),
            },
            Command::LoadPreset(_)
            | Command::SavePreset
            | Command::SavePresetAs
            | Command::RenamePreset
            | Command::DeletePreset => self.say(
                tr("Presets are off while a names list is used (Reset)"),
                true,
                cx,
            ),
            Command::ViewLog => {
                let path = self.log_path(cx);
                if let Err(err) = dc_platform::apps::edit(&path) {
                    self.say(format!("{}: {err}", path.display()), true, cx);
                }
            }
        }
    }

    /// The log file, variables expanded; relative to the first file's
    /// folder; upstream's default when empty.
    fn log_path(&self, cx: &App) -> PathBuf {
        let dir = self
            .items
            .first()
            .filter(|_| self.server.is_none())
            .map(|i| i.dir.clone())
            .or_else(crate::location::home_dir)
            .unwrap_or_default();
        let typed = Self::value(&self.log_file, cx);
        if typed.trim().is_empty() {
            return dir.join(DEFAULT_LOG);
        }
        let expanded = Config::get(cx)
            .with_path_vars(|vars| dc_config::hotlist::expand_path(typed.trim(), vars));
        let path = PathBuf::from(expanded);
        if path.is_absolute() {
            path
        } else {
            dir.join(path)
        }
    }

    /// The status line: problems, or what will happen.
    fn status(&self) -> (String, bool) {
        if let Some((text, error)) = &self.note {
            return (text.clone(), *error);
        }
        let names = match &self.preview {
            Ok(names) => names,
            Err(message) => return (message.clone(), true),
        };
        if let Some(bad) = names.iter().find(|name| !is_valid_name(name)) {
            return (trf!("\"{bad}\" cannot be a file name", bad), true);
        }
        if self.reading.is_some() {
            return (tr("Reading the values for the masks…").into(), false);
        }
        let changed = self
            .items
            .iter()
            .zip(names)
            .filter(|(item, name)| item.name != **name)
            .count();
        let mut text = format!("{changed} of {} names change", self.items.len());
        if let Some((_, source)) = &self.names {
            text.push_str(&format!("; names from {source} (Reset to use the masks)"));
        }
        if self.duplicates {
            text.push_str("; names that came out the same got (1), (2), …");
        }
        (text, false)
    }

    /// F9: asks for variables, then renames and closes.
    fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh(cx);
        if self.status().1 {
            return;
        }
        if self.reading.is_some() {
            return self.say(
                tr("Still reading the values for the masks: try again in a moment"),
                false,
                cx,
            );
        }
        let variables = match (&self.names, self.rules(cx)) {
            (None, Ok(rules)) => rules.variable_names(),
            _ => Vec::new(),
        };
        if variables.is_empty() {
            return self.rename_with(HashMap::new(), window, cx);
        }
        let mut fields = Vec::new();
        for name in variables {
            let value = self.suggestions.get(&name).cloned().unwrap_or(name.clone());
            let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
            let sub = cx.subscribe_in(
                &input,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.prompt_ok(window, cx);
                    }
                },
            );
            self._subscriptions.push(sub);
            fields.push((name, input));
        }
        if let Some((_, first)) = fields.first() {
            first.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
        }
        self.prompt = Some(Prompt::Variables { fields });
        cx.notify();
    }

    fn rename_with(
        &mut self,
        variables: HashMap<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let names = match self.renamer(variables, cx) {
            Ok(renamer) => renamer.new_names(&self.items).0,
            Err(message) => return self.say(message, true, cx),
        };
        if let Some(bad) = names.iter().find(|name| !is_valid_name(name)) {
            return self.say(trf!("\"{bad}\" cannot be a file name", bad), true, cx);
        }
        let pairs: Vec<(PathBuf, String)> = self
            .items
            .iter()
            .zip(&names)
            .filter(|(item, name)| item.name != **name)
            .map(|(item, name)| (item.dir.join(&item.name), name.clone()))
            .collect();
        if pairs.is_empty() {
            return;
        }
        let config = Config::get(cx);
        let log = self.log.then(|| RenameLog {
            path: self.log_path(cx),
            append: self.log_append,
            full_path: config.settings.multi_rename.full_path_in_log,
        });
        let duplicate_rename = config.settings.file_operations.duplicate_rename;
        let process_comments = config.settings.file_operations.process_comments;
        let name = trf!("Rename {} items", pairs.len());
        let renames =
            BatchRenameOperation::new(pairs, FileExists::Ask, duplicate_rename).with_log(log);
        let planned = Planned {
            name,
            operation: match &self.server {
                None => Box::new(renames.with_comments(process_comments)),
                Some(server) => Box::new(dc_vfs_net::RenameRemoteOperation::new(
                    dc_vfs_net::Network::global().clone(),
                    server.clone(),
                    renames,
                )),
            },
        };
        self.keep_last_used(cx);
        let (workspace, panel) = (self.workspace.clone(), self.panel.upgrade());
        let _ = self.main_window.update(cx, |_, window, cx| {
            let _ = workspace.update(cx, |workspace, cx| {
                workspace.start_operation(planned, false, panel, None, cx);
            });
            window.activate_window();
        });
        window.remove_window();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.leave(After::Close, cx) {
            window.remove_window();
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        let m = &k.modifiers;
        let plain = !m.control && !m.alt && !m.shift && !m.platform;
        let key = k.key.as_str();
        if self.prompt.is_some() {
            if key == "escape" && plain {
                self.prompt_cancel(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        // Upstream's default keys (`uglobs.pas`, Multi-Rename category).
        let command = match (m.control, m.alt, m.shift, key) {
            (false, false, false, "escape") => return self.close(window, cx),
            (false, false, false, "f9") => {
                self.rename(window, cx);
                cx.stop_propagation();
                return;
            }
            (true, false, false, "r") => Command::Reset,
            (false, false, false, "f3") => Command::LoadNamesFromFile,
            (false, false, false, "f4") => Command::EditNames,
            (false, false, true, "f4") => Command::EditNewNames,
            (false, true, false, digit)
                if digit.len() == 1 && digit.as_bytes()[0].is_ascii_digit() =>
            {
                let n = usize::from(digit.as_bytes()[0] - b'0');
                Command::LoadPreset(n.checked_sub(1))
            }
            (true, false, false, "s") => Command::SavePreset,
            (false, false, false, "f12") => Command::SavePresetAs,
            (false, false, true, "f6") => Command::RenamePreset,
            (true, false, false, "d") => Command::DeletePreset,
            _ => return,
        };
        self.command(command, window, cx);
        cx.stop_propagation();
    }
}

/// A new temporary file for a names list.
fn temp_names_path() -> PathBuf {
    let pid = std::process::id();
    (0..)
        .map(|n| std::env::temp_dir().join(format!("dblcmdr-names-{pid}-{n}.txt")))
        .find(|path| !path.exists())
        .expect("a free temporary name")
}

fn remove_temp(path: &Path) {
    if let Err(err) = std::fs::remove_file(path) {
        tracing::debug!("{}: {err}", path.display());
    }
}

impl Drop for MultiRenameWindow {
    fn drop(&mut self) {
        if let Some(Prompt::Editor { path }) = &self.prompt {
            remove_temp(path);
        }
    }
}

impl Focusable for MultiRenameWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl MultiRenameWindow {
    fn render_prompt(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let prompt = self.prompt.as_ref()?;
        let theme = cx.theme().clone();
        let mut bar = div()
            .mx_3()
            .mb_2()
            .p_2()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_2()
            .border_1()
            .border_color(theme.primary)
            .rounded_md();
        let action = |id: &'static str, icon: ButtonIcon, text: &'static str, primary: bool| {
            icon_button(&theme, id, icon, text, primary)
        };
        let ok = |icon: ButtonIcon, text: &'static str| {
            action("prompt-ok", icon, text, true).on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.prompt_ok(window, cx)),
            )
        };
        let cancel = action("prompt-cancel", ButtonIcon::Cross, tr("Cancel"), false).on_click(
            cx.listener(|this, _: &ClickEvent, window, cx| this.prompt_cancel(window, cx)),
        );
        match prompt {
            Prompt::PresetName { rename, input } => {
                bar = bar
                    .child(if *rename {
                        tr("New preset name")
                    } else {
                        tr("Save preset as")
                    })
                    .child(div().w(px(260.0)).child(Input::new(input)))
                    .child(
                        ButtonRow::new()
                            .accept(ok(ButtonIcon::Check, tr("OK")))
                            .cancel(cancel),
                    );
            }
            Prompt::Confirm { text, action: what } => {
                let buttons = ButtonRow::new().accept(ok(ButtonIcon::Check, tr("Yes")));
                let no = action("prompt-no", ButtonIcon::No, tr("No"), false);
                let buttons = if matches!(what, Confirm::SaveModified(_)) {
                    buttons
                        .other(no.on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.prompt_no(window, cx)
                        })))
                        .cancel(cancel)
                } else {
                    buttons.cancel(no.on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.prompt_cancel(window, cx)
                    })))
                };
                bar = bar.child(div().flex_1().child(text.clone())).child(buttons);
            }
            Prompt::Variables { fields } => {
                for (name, input) in fields {
                    bar = bar
                        .child(trf!("Value for \"{name}\"", name))
                        .child(div().w(px(200.0)).child(Input::new(input)));
                }
                bar = bar.child(
                    ButtonRow::new()
                        .accept(ok(ButtonIcon::Rename, tr("Rename")))
                        .cancel(cancel),
                );
            }
            Prompt::Editor { .. } => {
                bar = bar
                    .child(div().flex_1().child(tr(
                        "Edit the names in the text editor (one per line), save, then Load.",
                    )))
                    .child(
                        ButtonRow::new()
                            .accept(ok(ButtonIcon::Check, tr("Load")))
                            .cancel(cancel),
                    );
            }
        }
        Some(bar.into_any_element())
    }
}

impl Render for MultiRenameWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let masks_off = self.names.is_some();
        let label = |text: &'static str| {
            div()
                .w(px(100.0))
                .flex_none()
                .text_color(theme.muted_foreground)
                .child(text)
        };
        let row = || div().flex().flex_row().items_center().gap_2();
        let field = |input: &Entity<InputState>, off: bool| {
            div().flex_1().child(Input::new(input).disabled(off))
        };
        let check = |flag: Flag, cx: &mut Context<Self>| {
            let text = FLAGS
                .iter()
                .find(|(f, _)| *f == flag)
                .map_or("", |(_, t)| tr(t));
            Checkbox::new(SharedString::from(format!("{flag:?}")))
                .label(text)
                .checked(self.has(flag))
                .on_click(cx.listener(move |this, _: &bool, _, cx| this.toggle(flag, cx)))
        };
        let mut masks = row().flex_wrap().child(label(tr("Insert")));
        for (index, (mask, title)) in MASKS.iter().enumerate() {
            masks = masks.child(
                button(
                    &theme,
                    SharedString::from(format!("mask{index}")),
                    tr(title).into(),
                    false,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.insert_mask(mask, window, cx)
                })),
            );
        }
        let me = cx.entity().downgrade();
        if !content::plugins().is_empty() {
            let me = me.clone();
            let menu = Button::new("mask-plugins")
                .label(tr("Plugin"))
                .compact()
                .outline();
            masks = masks.child(menu.dropdown_menu(move |mut menu, window, cx| {
                for plugin in content::plugins() {
                    let me = me.clone();
                    let name = plugin.name.clone();
                    menu = menu.submenu(name, window, cx, move |sub, window, cx| {
                        let me = me.clone();
                        let insert =
                            move |name: &content::FieldName, window: &mut Window, cx: &mut App| {
                                let mask = name.to_string().replacen('[', "[=", 1);
                                me.update(cx, |this, cx| this.insert_mask(&mask, window, cx))
                                    .ok();
                            };
                        content::menu::fields(sub, &plugin, std::rc::Rc::new(insert), window, cx)
                    });
                }
                menu
            }));
        }
        let menu_item = move |text: &'static str, command: Command| {
            let me = me.clone();
            PopupMenuItem::new(text).on_click(move |_, window, cx| {
                me.update(cx, |this, cx| this.command(command, window, cx))
                    .ok();
            })
        };
        let preset_menu = {
            let item = menu_item.clone();
            Button::new("preset-menu")
                .label(tr("Presets"))
                .compact()
                .outline()
                .disabled(masks_off)
                .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
                    menu.item(item(tr("Save  (Ctrl+S)"), Command::SavePreset))
                        .item(item(tr("Save as…  (F12)"), Command::SavePresetAs))
                        .item(item(tr("Rename…  (Shift+F6)"), Command::RenamePreset))
                        .item(item(tr("Delete  (Ctrl+D)"), Command::DeletePreset))
                })
        };
        let names_menu = {
            let item = menu_item.clone();
            Button::new("names-menu")
                .label(tr("Names"))
                .compact()
                .outline()
                .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
                    menu.item(item(
                        tr("Load names from file…  (F3)"),
                        Command::LoadNamesFromFile,
                    ))
                    .item(item(
                        tr("Load names from clipboard"),
                        Command::LoadNamesFromClipboard,
                    ))
                    .separator()
                    .item(item(tr("Edit names…  (F4)"), Command::EditNames))
                    .item(item(
                        tr("Edit new names…  (Shift+F4)"),
                        Command::EditNewNames,
                    ))
                })
        };
        let shared_log = Config::get(cx).settings.multi_rename.log_mode == LogMode::AppendSame;
        let (status, error) = self.status();
        let prompt = self.render_prompt(cx);
        let names: Vec<String> = self.preview.clone().unwrap_or_default();
        let count = self.items.len();
        let preview = uniform_list(
            "preview",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                let theme = cx.theme();
                range
                    .map(|index| {
                        let old = &this.items[index].name;
                        let new = names.get(index).cloned().unwrap_or_default();
                        let changed = *old != new;
                        div()
                            .id(index)
                            .h(px(22.0))
                            .w_full()
                            .px_2()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .w_1_2()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(old.clone()),
                            )
                            .child(
                                div()
                                    .w_1_2()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .when(!changed, |cell| cell.text_color(theme.muted_foreground))
                                    .when(!is_valid_name(&new), |cell| {
                                        cell.text_color(theme.danger)
                                    })
                                    .child(new),
                            )
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1();
        div()
            .id("multirename")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.0))
            .when(crate::chrome::own_title_bar(window), |this| {
                this.child(
                    TitleBar::new().child(div().flex_1().text_center().child(tr("Multi-rename"))),
                )
            })
            .child(
                div()
                    .p_3()
                    .gap_2()
                    .flex()
                    .flex_col()
                    .child(
                        row()
                            .child(label(tr("Preset")))
                            .child(
                                div()
                                    .w(px(300.0))
                                    .child(Select::new(&self.presets).disabled(masks_off)),
                            )
                            .child(preset_menu)
                            .child(div().flex_1())
                            .child(names_menu),
                    )
                    .child(
                        row()
                            .child(label(tr("Name")))
                            .child(field(&self.name_mask, masks_off))
                            .child(div().w(px(160.0)).child(Select::new(&self.name_style))),
                    )
                    .child(
                        row()
                            .child(label(tr("Extension")))
                            .child(field(&self.ext_mask, masks_off))
                            .child(div().w(px(160.0)).child(Select::new(&self.ext_style))),
                    )
                    .child(masks)
                    .child(
                        row()
                            .child(label(tr("Find")))
                            .child(field(&self.find, false))
                            .child(
                                div()
                                    .text_color(theme.muted_foreground)
                                    .child(tr("Replace")),
                            )
                            .child(field(&self.replace, false)),
                    )
                    .child(
                        row()
                            .flex_wrap()
                            .child(label(""))
                            .child(check(Flag::Regex, cx))
                            .child(check(Flag::Substitutions, cx))
                            .child(check(Flag::CaseSensitive, cx))
                            .child(check(Flag::OnlyFirst, cx))
                            .child(check(Flag::IncludeExt, cx)),
                    )
                    .child(
                        row()
                            .child(label(tr("Counter")))
                            .child(
                                div()
                                    .w(px(80.0))
                                    .child(Input::new(&self.counter_start).disabled(masks_off)),
                            )
                            .child(div().text_color(theme.muted_foreground).child("step"))
                            .child(
                                div()
                                    .w(px(80.0))
                                    .child(Input::new(&self.counter_step).disabled(masks_off)),
                            )
                            .child(div().text_color(theme.muted_foreground).child("digits"))
                            .child(
                                div()
                                    .w(px(80.0))
                                    .child(Select::new(&self.counter_width).disabled(masks_off)),
                            ),
                    )
                    .child(
                        row()
                            .child(label(tr("Log")))
                            .child(
                                Checkbox::new("log")
                                    .label(tr("Log result"))
                                    .checked(self.log)
                                    .disabled(shared_log)
                                    .on_click(cx.listener(|this, _: &bool, _, cx| {
                                        this.log = !this.log;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Checkbox::new("log-append")
                                    .label(tr("Append"))
                                    .checked(self.log_append)
                                    .disabled(shared_log || !self.log)
                                    .on_click(cx.listener(|this, _: &bool, _, cx| {
                                        this.log_append = !this.log_append;
                                        cx.notify();
                                    })),
                            )
                            .child(field(&self.log_file, shared_log || !self.log))
                            .child(
                                button(&theme, "view-log".into(), tr("View").into(), false)
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.command(Command::ViewLog, window, cx)
                                    })),
                            ),
                    )
                    .child(
                        row().justify_end().child(
                            ButtonRow::new()
                                .other(
                                    icon_button(
                                        &theme,
                                        "reset",
                                        ButtonIcon::Again,
                                        tr("Reset (Ctrl+R)"),
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        |this, _: &ClickEvent, window, cx| {
                                            this.command(Command::Reset, window, cx)
                                        },
                                    )),
                                )
                                .accept(
                                    icon_button(
                                        &theme,
                                        "rename",
                                        ButtonIcon::Rename,
                                        tr("Rename (F9)"),
                                        true,
                                    )
                                    .on_click(cx.listener(
                                        |this, _: &ClickEvent, window, cx| {
                                            if this.prompt.is_none() {
                                                this.rename(window, cx)
                                            }
                                        },
                                    )),
                                )
                                .cancel(
                                    icon_button(
                                        &theme,
                                        "close",
                                        ButtonIcon::Cross,
                                        tr("Close"),
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        |this, _: &ClickEvent, window, cx| this.close(window, cx),
                                    )),
                                ),
                        ),
                    ),
            )
            .children(prompt)
            .child(
                div()
                    .px_3()
                    .pb_1()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(if error {
                        theme.danger
                    } else {
                        theme.muted_foreground
                    })
                    .child(status),
            )
            .child(
                div()
                    .mx_3()
                    .px_2()
                    .flex()
                    .flex_row()
                    .gap_3()
                    .text_color(theme.muted_foreground)
                    .child(div().w_1_2().child(tr("Old name")))
                    .child(div().w_1_2().child(tr("New name"))),
            )
            .child(
                div()
                    .mx_3()
                    .mb_3()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.colors.list)
                    .child(preview),
            )
    }
}
