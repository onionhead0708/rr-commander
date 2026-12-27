// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! `cm_Search` (Alt+F7): the Find Files window (upstream `TfrmFindDlg`,
//! `doublecmd/src/fFindDlg.pas`). Its own non-modal window, so a search
//! keeps running while the panels are used, and several can be open.
//!
//! The search runs on a thread (`dc_vfs_local::search`); results stream
//! in. Enter on a result goes to it in the active panel ("Go to file"),
//! F3/F4 view or edit it, "Feed to panel" shows all results there as a
//! flat view (upstream "Feed to listbox").

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use dc_config::search::{Duplicates, PluginCondition, SearchTemplate, SizeUnit, TimeUnit};
use dc_core::Control;
use dc_plugins::{
    dsx::DsxPlugin,
    wdx::{FieldKind, WdxField},
};
use dc_vfs_local::search::{
    DuplicateQuery, FileIndex, SearchEvent, SearchQuery, Searcher, TextQuery,
};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    AnyWindowHandle, App, AppContext as _, ClickEvent, Context, Entity, FocusHandle, Focusable,
    KeyDownEvent, Render, SharedString, Subscription, UniformListScrollHandle, WeakEntity, Window,
    div, prelude::*, px, size, uniform_list,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, IndexPath, Root, TitleBar,
    button::Button,
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    select::{Select, SelectState},
};

use crate::{
    buttons::{ButtonIcon, ButtonRow, icon_button},
    config::Config,
    content,
    dialog::button,
    history::Typed,
    i18n::{tr, trf},
    location::Location,
    search_tree::PlaceTree,
    workspace::Workspace,
};

/// "Subfolders" choices: `None` for all, else levels below the start.
const DEPTHS: [&str; 11] = [
    "All (unlimited)",
    "Current folder only",
    "1 level",
    "2 levels",
    "3 levels",
    "4 levels",
    "5 levels",
    "6 levels",
    "7 levels",
    "8 levels",
    "9 levels",
];
/// In the order of [`TimeUnit::ALL`].
const AGE_UNITS: [&str; 7] = [
    "seconds", "minutes", "hours", "days", "weeks", "months", "years",
];
/// In the order of [`SizeUnit::ALL`].
const SIZE_UNITS: [&str; 5] = ["bytes", "KiB", "MiB", "GiB", "TiB"];

/// The check boxes of the form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flag {
    PartialNames,
    RegexNames,
    FollowLinks,
    Archives,
    CaseSensitive,
    WholeWord,
    TextRegex,
    NotContaining,
    Hex,
    Office,
    Replace,
    Duplicates,
    DupName,
    DupSize,
    DupHash,
    DupContent,
    Plugins,
    SearchPlugin,
    CheckFound,
}

const FLAGS: [(Flag, &str); 19] = [
    (Flag::PartialNames, "Partial name"),
    (Flag::RegexNames, "Regular expressions"),
    (Flag::FollowLinks, "Follow links"),
    (Flag::Archives, "Search in archives"),
    (Flag::CaseSensitive, "Case sensitive"),
    (Flag::WholeWord, "Whole words"),
    (Flag::TextRegex, "Regular expression"),
    (Flag::NotContaining, "Not containing"),
    (Flag::Hex, "Hex"),
    (Flag::Office, "In Office files"),
    (Flag::Replace, "Replace with"),
    (Flag::Duplicates, "Only duplicates, by"),
    (Flag::DupName, "name"),
    (Flag::DupSize, "size"),
    (Flag::DupHash, "hash"),
    (Flag::DupContent, "content"),
    (
        Flag::Plugins,
        "Use content plugins, and find files that fulfil",
    ),
    (Flag::SearchPlugin, "Find files with"),
    (
        Flag::CheckFound,
        "Show only files that fit the rest of the form",
    ),
];

/// The locate database among the search plugins.
const LOCATE: &str = "locate (built in)";

/// Whether the search plugin `name` (its file is `path`) is the locate
/// database. Upstream's own plugin for it is never run: it hangs on many
/// files (ADR-000073).
fn is_locate(name: &str, path: Option<&str>) -> bool {
    cfg!(unix)
        && (name == LOCATE
            || path
                .and_then(|path| std::path::Path::new(path).file_stem())
                .is_some_and(|stem| stem.eq_ignore_ascii_case("dsxlocate")))
}

/// What there is to find files with: the plugins, and the locate database.
fn search_plugins(cx: &App) -> Vec<String> {
    let plugins = &Config::get(cx).settings.plugins;
    let mut names: Vec<String> = plugins.enabled_search().map(|p| p.label()).collect();
    if cfg!(unix)
        && !plugins
            .enabled_search()
            .any(|p| is_locate("", Some(&p.path)))
    {
        names.push(LOCATE.into());
    }
    names
}

type Choice = Entity<SelectState<Vec<SharedString>>>;

/// The input fields that keep a history (upstream `glsMaskHistory`,
/// `glsSearchDirectories`, …), shared by all Find windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Start,
    Masks,
    ExcludeFiles,
    ExcludeDirs,
    Text,
    Replace,
}

impl Field {
    /// Its list.
    fn list(self, all: &mut dc_config::Histories) -> &mut Vec<String> {
        let search = &mut all.search;
        match self {
            Self::Start => &mut search.start,
            Self::Masks => &mut search.masks,
            Self::ExcludeFiles => &mut search.exclude_files,
            Self::ExcludeDirs => &mut search.exclude_dirs,
            Self::Text => &mut search.text,
            Self::Replace => &mut search.replace,
        }
    }
}

/// One result: a file, or an entry inside an archive.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Hit {
    path: PathBuf,
    /// The path inside the archive at `path`.
    inner: Option<String>,
    /// The duplicate group.
    group: Option<u32>,
    /// As listed.
    size: u64,
    modified: Option<SystemTime>,
}

impl Hit {
    /// What the list shows of a hit of a search from `start`.
    fn label(&self, start: &Location) -> String {
        let mut text = match self.group {
            Some(group) => format!("[{group}] "),
            None => String::new(),
        };
        match start {
            Location::Local(_) => text.push_str(&self.path.display().to_string()),
            start => text.push_str(&start.at(self.path.clone()).to_string()),
        }
        if let Some(inner) = &self.inner {
            text.push('/');
            text.push_str(inner);
        }
        text
    }
}

/// The two pages of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Search,
    /// Upstream "Plugins".
    Plugins,
    /// Upstream "Load/Save".
    Templates,
}

/// A condition on a plugin's field (upstream `TPluginPanel`,
/// `doublecmd/src/usearchcontent.pas`).
struct PluginRow {
    /// All but the value.
    condition: PluginCondition,
    value: Entity<InputState>,
}

/// What can be chosen in a [`PluginRow`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowPart {
    Plugin,
    Field,
    Unit,
    Operator,
    Value,
}

impl PluginRow {
    /// The field, if its plugin is there and running.
    fn field(&self) -> Option<WdxField> {
        let info = content::plugin(&self.condition.plugin)?
            .session
            .known_info()?;
        let index = info.field_index(&self.condition.field)?;
        Some(info.fields[index].clone())
    }

    /// What there is to choose, and a text for each.
    fn choices(&self, part: RowPart) -> Vec<String> {
        let field = self.field();
        let units = || field.as_ref().map(|f| f.units.clone()).unwrap_or_default();
        match (part, field.as_ref().map(|f| f.kind)) {
            (RowPart::Plugin, _) => content::plugins().iter().map(|p| p.name.clone()).collect(),
            (RowPart::Field, _) => content::plugin(&self.condition.plugin)
                .and_then(|p| p.session.known_info())
                .map(|info| info.fields.iter().map(|f| f.name.clone()).collect())
                .unwrap_or_default(),
            (RowPart::Operator, Some(kind)) => (content::operators(kind).iter())
                .map(|&n| operator_text(kind, n).to_owned())
                .collect(),
            (RowPart::Value, Some(FieldKind::Choice)) => units(),
            (RowPart::Value, Some(FieldKind::Bool)) => vec!["true".into(), "false".into()],
            (RowPart::Unit, Some(kind)) if kind != FieldKind::Choice => units(),
            _ => Vec::new(),
        }
    }

    fn choose(&mut self, part: RowPart, index: usize, window: &mut Window, cx: &mut App) {
        let Some(text) = self.choices(part).get(index).cloned() else {
            return;
        };
        let c = &mut self.condition;
        match part {
            RowPart::Plugin => {
                c.plugin = text;
                c.field.clear();
                // Upstream takes the first field.
                return self.choose(RowPart::Field, 0, window, cx);
            }
            RowPart::Field => c.field = text,
            RowPart::Unit => {
                c.unit = text;
                return;
            }
            RowPart::Operator => {
                if let Some(field) = self.field() {
                    self.condition.compare = content::operators(field.kind)[index] as i64;
                }
                return;
            }
            RowPart::Value => return FindWindow::set(&self.value, text, window, cx),
        }
        // Another field: the rest anew (upstream `FieldChange`).
        let Some(field) = self.field() else {
            return;
        };
        self.condition.compare = content::operators(field.kind)[0] as i64;
        self.condition.field_type = content::field_type(field.kind);
        self.condition.unit = match field.kind {
            FieldKind::Choice => String::new(),
            _ => field.units.first().cloned().unwrap_or_default(),
        };
        let value = self.choices(RowPart::Value).first().cloned();
        FindWindow::set(&self.value, value.unwrap_or_default(), window, cx);
        let hint = match field.kind {
            FieldKind::Date => tr("YYYY-MM-DD"),
            FieldKind::Time => tr("HH:MM[:SS]"),
            FieldKind::DateTime => tr("YYYY-MM-DD [HH:MM[:SS]]"),
            FieldKind::Int | FieldKind::Float => "number",
            _ => "text",
        };
        self.value
            .update(cx, |input, cx| input.set_placeholder(hint, window, cx));
    }

    fn text(&self, part: RowPart) -> String {
        let c = &self.condition;
        match part {
            RowPart::Plugin => c.plugin.clone(),
            RowPart::Field => c.field.clone(),
            RowPart::Unit => c.unit.clone(),
            RowPart::Operator => {
                let kind = self.field().map_or(FieldKind::Text, |f| f.kind);
                let index = usize::try_from(c.compare).unwrap_or(usize::MAX);
                operator_text(kind, index).to_owned()
            }
            RowPart::Value => String::new(),
        }
    }
}

/// How the operator is called for fields of `kind`.
fn operator_text(kind: FieldKind, index: usize) -> &'static str {
    let text = matches!(kind, FieldKind::Text | FieldKind::FullText);
    match content::OPERATORS.get(index) {
        Some((_, name)) if text => name,
        Some((sign, _)) => sign,
        None => "?",
    }
}

/// A Find Files window.
pub struct FindWindow {
    focus: FocusHandle,
    list_focus: FocusHandle,
    workspace: WeakEntity<Workspace>,
    main_window: AnyWindowHandle,
    start: Entity<InputState>,
    masks: Entity<InputState>,
    exclude_files: Entity<InputState>,
    exclude_dirs: Entity<InputState>,
    text: Entity<InputState>,
    replace: Entity<InputState>,
    encodings: Entity<InputState>,
    date_from: Entity<InputState>,
    date_to: Entity<InputState>,
    age: Entity<InputState>,
    size_min: Entity<InputState>,
    size_max: Entity<InputState>,
    attributes: Entity<InputState>,
    template_name: Entity<InputState>,
    depth: Choice,
    age_unit: Choice,
    size_unit: Choice,
    flags: Vec<Flag>,
    page: Page,
    /// The "Plugins" page.
    plugin_rows: Vec<PluginRow>,
    /// All of them must hold, or any.
    plugins_all: bool,
    /// The search plugin, by the name it has in templates; empty for none.
    search_plugin: String,
    /// The selected template.
    template: Option<usize>,
    /// The running search.
    control: Option<Control>,
    /// The folder the shown results were searched in.
    results_start: Location,
    results: Vec<Hit>,
    cursor: usize,
    scroll: UniformListScrollHandle,
    status: SharedString,
    _subscriptions: Vec<Subscription>,
}

/// Opens a Find Files window searching `start` (Alt+F7).
pub fn open(
    (workspace, main_window): (WeakEntity<Workspace>, AnyWindowHandle),
    start: Location,
    template: Option<&str>,
    cx: &mut App,
) -> Option<(AnyWindowHandle, WeakEntity<FindWindow>)> {
    let bounds = gpui::Bounds::centered(None, size(px(900.0), px(760.0)), cx);
    let mut made = None;
    let opened = cx.open_window(
        crate::chrome::window_options(bounds, size(px(600.0), px(460.0))),
        |window, cx| {
            window.set_window_title(tr("Find files — RR Commander"));
            let view = cx.new(|cx| FindWindow::new(workspace, main_window, start, window, cx));
            let focus = view.read(cx).masks.clone();
            focus.update(cx, |input, cx| input.focus(window, cx));
            if let Some(name) = template {
                view.update(cx, |this, cx| this.use_template(name, window, cx));
            }
            made = Some(view.downgrade());
            cx.new(|cx| Root::new(view, window, cx))
        },
    );
    match opened {
        Ok(handle) => made.map(|view| (handle.into(), view)),
        Err(err) => {
            tracing::error!("cannot open the Find Files window: {err:#}");
            None
        }
    }
}

fn parse_date(text: &str, end_of_day: bool) -> Result<Option<SystemTime>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let tz = jiff::tz::TimeZone::system();
    let parsed = if let Ok(datetime) = jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M", text) {
        datetime
    } else {
        let date = jiff::civil::Date::strptime("%Y-%m-%d", text)
            .map_err(|_| format!("{text}: use YYYY-MM-DD or YYYY-MM-DD HH:MM"))?;
        if end_of_day {
            date.at(23, 59, 59, 999_999_999)
        } else {
            date.at(0, 0, 0, 0)
        }
    };
    let zoned = parsed.to_zoned(tz).map_err(|err| err.to_string())?;
    Ok(Some(SystemTime::from(zoned.timestamp())))
}

/// "Not older than `n` `unit`" as the earliest modification time.
fn age_limit(n: i64, unit: TimeUnit) -> Result<SystemTime, String> {
    let span = match unit {
        TimeUnit::Second => jiff::Span::new().seconds(n),
        TimeUnit::Minute => jiff::Span::new().minutes(n),
        TimeUnit::Hour => jiff::Span::new().hours(n),
        TimeUnit::Day => jiff::Span::new().days(n),
        TimeUnit::Week => jiff::Span::new().weeks(n),
        TimeUnit::Month => jiff::Span::new().months(n),
        TimeUnit::Year => jiff::Span::new().years(n),
    };
    let now = jiff::Zoned::now();
    let from = now.checked_sub(span).map_err(|err| err.to_string())?;
    Ok(SystemTime::from(from.timestamp()))
}

/// What `template` says about names, dates, sizes and attributes, for a
/// check of single files (upstream `TSearchTemplate.CheckFile`).
pub(crate) fn template_query(template: &SearchTemplate) -> Result<SearchQuery, String> {
    let size = |n: Option<u64>| match n {
        Some(n) => parse_size(&n.to_string(), template.size_unit),
        None => Ok(None),
    };
    let modified_from = match template.newer_than {
        Some(n) => Some(age_limit(n.into(), template.newer_than_unit)?),
        None => parse_date(&template.date_from, false)?,
    };
    Ok(SearchQuery {
        masks: template.masks.clone(),
        exclude_files: template.exclude_files.clone(),
        regex_names: template.regex_names,
        partial_names: template.partial_names,
        attributes: template.attributes.clone(),
        modified_from,
        modified_to: parse_date(&template.date_to, true)?,
        size_min: size(template.size_from)?,
        size_max: size(template.size_to)?,
        ..SearchQuery::default()
    })
}

fn parse_size(text: &str, unit: SizeUnit) -> Result<Option<u64>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let n: u64 = text
        .parse()
        .map_err(|_| format!("{text}: not a whole number"))?;
    let factor = 1u64 << (10 * unit.index() as u32);
    n.checked_mul(factor)
        .map(Some)
        .ok_or_else(|| format!("{text}: too large"))
}

/// Upstream's check box rules (`chkDuplicate*Change`, `chkHexChange`,
/// `cbFindInArchiveChange`) after `flag` was switched to `on`.
fn apply_rules(flags: &mut Vec<Flag>, flag: Flag, on: bool) {
    let set = |flags: &mut Vec<Flag>, f: Flag, value: bool| {
        flags.retain(|&x| x != f);
        if value {
            flags.push(f);
        }
    };
    match (flag, on) {
        (Flag::DupContent, true) => {
            set(flags, Flag::DupSize, true);
            set(flags, Flag::DupHash, false);
        }
        (Flag::DupHash, true) => {
            set(flags, Flag::DupSize, true);
            set(flags, Flag::DupContent, false);
        }
        (Flag::DupSize, false) => {
            set(flags, Flag::DupHash, false);
            set(flags, Flag::DupContent, false);
        }
        (Flag::Duplicates, true)
            if !flags.contains(&Flag::DupName) && !flags.contains(&Flag::DupSize) =>
        {
            set(flags, Flag::DupName, true);
        }
        // Replace is for plain files containing the text (ours: also not
        // with "not containing").
        (Flag::Archives | Flag::Hex | Flag::NotContaining, true) => {
            set(flags, Flag::Replace, false);
        }
        // A search plugin only names files on the disk.
        (Flag::SearchPlugin, true) => {
            set(flags, Flag::Replace, false);
            set(flags, Flag::Archives, false);
        }
        _ => {}
    }
}

/// Whether `flag` can be switched now.
fn enabled(flags: &[Flag], flag: Flag) -> bool {
    match flag {
        Flag::Replace => ![
            Flag::Archives,
            Flag::Hex,
            Flag::NotContaining,
            Flag::SearchPlugin,
        ]
        .iter()
        .any(|f| flags.contains(f)),
        Flag::Archives => !flags.contains(&Flag::SearchPlugin),
        Flag::Office => !flags.contains(&Flag::Hex),
        Flag::CheckFound => flags.contains(&Flag::SearchPlugin),
        Flag::DupName | Flag::DupSize | Flag::DupHash | Flag::DupContent => {
            flags.contains(&Flag::Duplicates)
        }
        _ => true,
    }
}

impl FindWindow {
    fn new(
        workspace: WeakEntity<Workspace>,
        main_window: AnyWindowHandle,
        start: Location,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = Vec::new();
        let mut input = |text: &str, placeholder: &str, cx: &mut Context<Self>| {
            let state = cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(text.to_owned())
                    .placeholder(placeholder.to_owned())
            });
            subscriptions.push(cx.subscribe_in(
                &state,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        match this.page {
                            Page::Search | Page::Plugins => this.start_search(window, cx),
                            Page::Templates => this.save_template(false, cx),
                        }
                    }
                },
            ));
            state
        };
        let start_input = input(&start.to_string(), "", cx);
        let masks = input("*", "*.txt;*.md", cx);
        let exclude_files = input("", "masks", cx);
        let exclude_dirs = input("", "names or paths, ;-separated", cx);
        let text = input("", "text in files", cx);
        let replace = input("", "replacement ($1 with a regular expression)", cx);
        let encodings = input("utf-8", "utf-8|utf-16le|windows-1252", cx);
        let date_from = input("", tr("YYYY-MM-DD [HH:MM]"), cx);
        let date_to = input("", tr("YYYY-MM-DD [HH:MM]"), cx);
        let age = input("", "n", cx);
        let size_min = input("", "min", cx);
        let size_max = input("", "max", cx);
        let attributes = input("", "e.g. d+ or ux+", cx);
        let template_name = input("", "template name", cx);
        let choice = |items: &[&'static str],
                      selected: usize,
                      window: &mut Window,
                      cx: &mut Context<Self>| {
            let items: Vec<SharedString> =
                items.iter().map(|s| SharedString::from(tr(s))).collect();
            cx.new(|cx| SelectState::new(items, Some(IndexPath::new(selected)), window, cx))
        };
        let depth = choice(&DEPTHS, 0, window, cx);
        let age_unit = choice(&AGE_UNITS, TimeUnit::Day.index(), window, cx);
        let size_unit = choice(&SIZE_UNITS, SizeUnit::Kilo.index(), window, cx);
        Self {
            focus: cx.focus_handle(),
            list_focus: cx.focus_handle(),
            workspace,
            main_window,
            start: start_input,
            masks,
            exclude_files,
            exclude_dirs,
            text,
            replace,
            encodings,
            date_from,
            date_to,
            age,
            size_min,
            size_max,
            attributes,
            template_name,
            depth,
            age_unit,
            size_unit,
            // Upstream default: partial name search on (`gPartialNameSearch`).
            // Office files too, unlike upstream: their bytes say nothing.
            flags: vec![Flag::PartialNames, Flag::CheckFound, Flag::Office],
            page: Page::Search,
            plugin_rows: Vec::new(),
            plugins_all: true,
            search_plugin: search_plugins(cx).into_iter().next().unwrap_or_default(),
            template: None,
            control: None,
            results_start: start,
            results: Vec::new(),
            cursor: 0,
            scroll: UniformListScrollHandle::new(),
            status: SharedString::default(),
            _subscriptions: subscriptions,
        }
    }

    fn value(input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().to_string()
    }

    fn set(input: &Entity<InputState>, text: impl Into<String>, window: &mut Window, cx: &mut App) {
        let text: String = text.into();
        input.update(cx, |input, cx| input.set_value(text, window, cx));
    }

    fn selected(choice: &Choice, cx: &App) -> usize {
        choice
            .read(cx)
            .selected_index(cx)
            .map_or(0, |index| index.row)
    }

    fn select(choice: &Choice, index: usize, window: &mut Window, cx: &mut App) {
        choice.update(cx, |choice, cx| {
            choice.set_selected_index(Some(IndexPath::new(index)), window, cx)
        });
    }

    fn input(&self, field: Field) -> &Entity<InputState> {
        match field {
            Field::Start => &self.start,
            Field::Masks => &self.masks,
            Field::ExcludeFiles => &self.exclude_files,
            Field::ExcludeDirs => &self.exclude_dirs,
            Field::Text => &self.text,
            Field::Replace => &self.replace,
        }
    }

    fn has(&self, flag: Flag) -> bool {
        self.flags.contains(&flag)
    }

    fn toggle(&mut self, flag: Flag, window: &mut Window, cx: &mut Context<Self>) {
        let on = !self.has(flag);
        self.flags.retain(|&f| f != flag);
        if on {
            self.flags.push(flag);
        }
        apply_rules(&mut self.flags, flag, on);
        if flag == Flag::Plugins && on {
            self.show_plugins(window, cx);
        }
        cx.notify();
    }

    /// Starts the plugins, since the page needs their fields.
    fn show_plugins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ready = content::preload();
        cx.spawn_in(window, async move |this, cx| {
            ready.await;
            this.update_in(cx, |this, window, cx| {
                // Added before anything was known.
                for row in &mut this.plugin_rows {
                    if row.condition.field.is_empty() {
                        row.choose(RowPart::Field, 0, window, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn add_plugin_row(
        &mut self,
        condition: PluginCondition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = condition.value.clone();
        let value = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(text)
                .placeholder("value")
        });
        self._subscriptions.push(cx.subscribe_in(
            &value,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.start_search(window, cx);
                }
            },
        ));
        let mut row = PluginRow { condition, value };
        if row.condition.plugin.is_empty() {
            row.choose(RowPart::Plugin, 0, window, cx);
        }
        self.plugin_rows.push(row);
        cx.notify();
    }

    /// The "Plugins" page, if it is in use.
    fn plugin_conditions(&self, cx: &App) -> Option<Vec<PluginCondition>> {
        let condition = |row: &PluginRow| PluginCondition {
            value: Self::value(&row.value, cx),
            ..row.condition.clone()
        };
        self.has(Flag::Plugins)
            .then(|| self.plugin_rows.iter().map(condition).collect())
    }

    /// Whether the locate database is chosen as search plugin.
    fn uses_locate(&self, cx: &App) -> bool {
        let plugin = (Config::get(cx).settings.plugins).search_plugin(&self.search_plugin);
        is_locate(&self.search_plugin, plugin.map(|p| p.path.as_str()))
    }

    /// The search plugin, if one is used. The error is for the user.
    fn index(&self, cx: &App) -> Result<Option<Box<dyn FileIndex>>, String> {
        if !self.has(Flag::SearchPlugin) {
            return Ok(None);
        }
        #[cfg(unix)]
        if self.uses_locate(cx) {
            return Ok(Some(Box::new(dc_vfs_local::locate::Locate::default())));
        }
        let config = Config::get(cx);
        let Some(plugin) = config.settings.plugins.search_plugin(&self.search_plugin) else {
            return Err(trf!("There is no search plugin \"{}\"", self.search_plugin));
        };
        let path = config
            .with_path_vars(|vars| dc_config::hotlist::expand_path(&plugin.path, vars))
            .into();
        Ok(Some(Box::new(DsxPlugin::new(path, config.plugin_dir()))))
    }

    /// The form as a query.
    fn query(&self, cx: &App) -> Result<SearchQuery, String> {
        let place = self.start_location(cx)?;
        let start = place.source_path().to_owned();
        if place.needs_source() {
            let local = [
                Flag::Replace,
                Flag::Archives,
                Flag::FollowLinks,
                Flag::Plugins,
                Flag::SearchPlugin,
            ];
            if local
                .iter()
                .any(|&flag| self.has(flag) && enabled(&self.flags, flag))
            {
                return Err(tr(
                    "On servers, in plugins and in git versions there is no replacing, no search in archives \
                     or with plugins, and links are not followed: switch that off",
                )
                .into());
            }
        }
        let text = Self::value(&self.text, cx);
        let replace = self.has(Flag::Replace) && enabled(&self.flags, Flag::Replace);
        if replace && text.is_empty() {
            return Err(tr("Replace: give the text to find").into());
        }
        let text = (!text.is_empty()).then(|| TextQuery {
            text,
            case_sensitive: self.has(Flag::CaseSensitive),
            whole_word: self.has(Flag::WholeWord),
            regex: self.has(Flag::TextRegex),
            not_containing: self.has(Flag::NotContaining),
            hex: self.has(Flag::Hex),
            encodings: Self::value(&self.encodings, cx)
                .split('|')
                .map(str::trim)
                .filter(|label| !label.is_empty())
                .map(str::to_owned)
                .collect(),
            replace: replace.then(|| Self::value(&self.replace, cx)),
        });
        let mut modified_from = parse_date(&Self::value(&self.date_from, cx), false)?;
        let modified_to = parse_date(&Self::value(&self.date_to, cx), true)?;
        let age = Self::value(&self.age, cx);
        if !age.trim().is_empty() {
            let n: i64 = age
                .trim()
                .parse()
                .map_err(|_| trf!("Not older than: {age} is not a number", age))?;
            let unit = TimeUnit::ALL[Self::selected(&self.age_unit, cx).min(6)];
            modified_from = Some(age_limit(n, unit)?);
        }
        let unit = SizeUnit::ALL[Self::selected(&self.size_unit, cx).min(4)];
        let depth = match Self::selected(&self.depth, cx) {
            0 => None,
            n => Some(n as u32 - 1),
        };
        // Upstream drops the duplicates search without name or size.
        let duplicates = (self.has(Flag::Duplicates)
            && (self.has(Flag::DupName) || self.has(Flag::DupSize)))
        .then(|| DuplicateQuery {
            name: self.has(Flag::DupName),
            size: self.has(Flag::DupSize),
            hash: self.has(Flag::DupHash),
            content: self.has(Flag::DupContent),
        });
        Ok(SearchQuery {
            start,
            masks: Self::value(&self.masks, cx),
            exclude_files: Self::value(&self.exclude_files, cx),
            exclude_dirs: Self::value(&self.exclude_dirs, cx),
            regex_names: self.has(Flag::RegexNames),
            partial_names: self.has(Flag::PartialNames),
            depth,
            follow_links: self.has(Flag::FollowLinks),
            attributes: Self::value(&self.attributes, cx),
            modified_from,
            modified_to,
            size_min: parse_size(&Self::value(&self.size_min, cx), unit)?,
            size_max: parse_size(&Self::value(&self.size_max, cx), unit)?,
            text,
            archives: self.has(Flag::Archives),
            duplicates,
        })
    }

    /// Where to search: a local folder, a server's or a plugin's.
    fn start_location(&self, cx: &App) -> Result<Location, String> {
        let text = Self::value(&self.start, cx);
        let text = text.trim();
        if crate::location::is_url(text) {
            let place = Location::parse_url(text)?;
            if place.is_plugin_root() {
                return Err(tr("Search in: choose a plugin").into());
            }
            return Ok(place);
        }
        let path = PathBuf::from(text);
        if !path.is_absolute() {
            return Err(tr("Search in: give an absolute folder").into());
        }
        Ok(Location::Local(path))
    }

    /// Upstream `SaveHistory`: the fields go first in their histories.
    fn remember_fields(&self, cx: &mut App) {
        let mut values: Vec<(Field, String)> = [
            Field::Start,
            Field::Masks,
            Field::ExcludeFiles,
            Field::ExcludeDirs,
            Field::Text,
        ]
        .into_iter()
        .map(|field| (field, Self::value(self.input(field), cx)))
        .collect();
        if self.has(Flag::Replace) {
            values.push((Field::Replace, Self::value(&self.replace, cx)));
        }
        for (field, value) in values {
            Typed::add(|all| field.list(all), &value, cx);
        }
    }

    fn start_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel();
        // The windows differ in the desktop's list of them.
        window.set_window_title(&format!(
            "{}: {} — RR Commander",
            tr("Find files"),
            self.described(cx)
        ));
        let query = match self.query(cx) {
            Ok(query) => query,
            Err(message) => {
                self.status = message.into();
                return cx.notify();
            }
        };
        let place = match self.start_location(cx) {
            Ok(place) => place,
            Err(message) => {
                self.status = message.into();
                return cx.notify();
            }
        };
        let replacing = query.text.as_ref().is_some_and(|t| t.replace.is_some());
        let searcher = match Searcher::new(query) {
            Ok(searcher) => {
                let searcher = searcher.with_archives(Arc::new(crate::archives::Search::new()));
                match self.has(Flag::Office) {
                    true => searcher.with_documents(Arc::new(dc_vfs_archive::OfficeSearch)),
                    false => searcher,
                }
            }
            Err(err) => {
                self.status = err.to_string().into();
                return cx.notify();
            }
        };
        let index = match self.index(cx) {
            Ok(index) => index,
            Err(message) => {
                self.status = message.into();
                return cx.notify();
            }
        };
        // The database knows only names, and those of whole paths.
        let check = self.has(Flag::CheckFound) || self.uses_locate(cx);
        self.remember_fields(cx);
        self.results.clear();
        self.results_start = place.clone();
        self.cursor = 0;
        self.status = tr("Searching…").into();
        let control = Control::new();
        self.control = Some(control.clone());
        let conditions = self
            .plugin_conditions(cx)
            .filter(|c| !c.is_empty() && (index.is_none() || check));
        let all = self.plugins_all;
        let plugin_dir = Config::get(cx).plugin_dir();
        cx.notify();

        enum Message {
            Found(Vec<Hit>),
            /// The folder that a server answered with.
            Start(PathBuf),
            Directory(PathBuf),
            Done(String),
        }
        let (sender, mut receiver) = mpsc::unbounded::<Message>();
        std::thread::Builder::new()
            .name("find".into())
            .spawn(move || {
                let mut batch = Vec::new();
                let mut last = Instant::now();
                let tick = Duration::from_millis(100);
                let searcher = match conditions {
                    Some(list) => match content::Conditions::new(&list, all, &control) {
                        Ok(conditions) => searcher.with_condition(Arc::new(conditions)),
                        Err(message) => {
                            let _ = sender.unbounded_send(Message::Done(message));
                            return;
                        }
                    },
                    None => searcher,
                };
                let searcher = if place.needs_source() {
                    let tree = PlaceTree::open(place).map_err(|err| err.to_string());
                    let ready = tree.and_then(|tree| {
                        let start = tree.start(&control).map_err(|err| err.to_string())?;
                        Ok((tree, start))
                    });
                    match ready {
                        Ok((tree, start)) => {
                            let _ = sender.unbounded_send(Message::Start(start.clone()));
                            searcher.with_tree(Arc::new(tree), Some(start))
                        }
                        Err(message) => {
                            let _ = sender.unbounded_send(Message::Done(message));
                            return;
                        }
                    }
                } else {
                    searcher
                };
                let on_event = &mut |event| {
                    match event {
                        SearchEvent::Found {
                            path,
                            inner,
                            group,
                            entry,
                        } => batch.push(Hit {
                            path,
                            inner,
                            group,
                            size: entry.size,
                            modified: entry.modified,
                        }),
                        SearchEvent::Directory(dir) if last.elapsed() >= tick => {
                            let _ = sender.unbounded_send(Message::Directory(dir));
                        }
                        SearchEvent::Directory(_) => {}
                    }
                    if last.elapsed() >= tick {
                        last = Instant::now();
                        if !batch.is_empty() {
                            let _ =
                                sender.unbounded_send(Message::Found(std::mem::take(&mut batch)));
                        }
                    }
                };
                let result = match &index {
                    Some(plugin) => {
                        // Plugins expect the place for their settings.
                        if let Err(err) = std::fs::create_dir_all(&plugin_dir) {
                            tracing::warn!("plugin settings directory: {err}");
                        }
                        searcher.run_index(plugin.as_ref(), check, &control, on_event)
                    }
                    None => searcher.run(&control, on_event),
                };
                if !batch.is_empty() {
                    let _ = sender.unbounded_send(Message::Found(batch));
                }
                let summary = match result {
                    Ok(stats) => {
                        let mut text = trf!("Found {} of {} checked", stats.found, stats.scanned);
                        if replacing {
                            text.push_str(&format!(", text replaced in {}", stats.replaced));
                        }
                        if stats.errors > 0 {
                            text.push_str(&format!(", {} unreadable", stats.errors));
                        }
                        text
                    }
                    Err(err) => err.to_string(),
                };
                let _ = sender.unbounded_send(Message::Done(summary));
            })
            .ok();
        cx.spawn(async move |this, cx| {
            while let Some(message) = receiver.next().await {
                let alive = this.update(cx, |this, cx| {
                    match message {
                        Message::Found(hits) => this.results.extend(hits),
                        Message::Start(start) => this.results_start = this.results_start.at(start),
                        Message::Directory(dir) => {
                            this.status =
                                format!("{} found — {}", this.results.len(), dir.display()).into();
                        }
                        Message::Done(summary) => {
                            this.status = summary.into();
                            this.control = None;
                        }
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn cancel(&mut self) {
        if let Some(control) = self.control.take() {
            control.cancel();
        }
    }

    fn current(&self) -> Option<&Hit> {
        self.results.get(self.cursor)
    }

    /// Runs `f` on the main window's workspace, then brings that window
    /// to the front.
    fn with_workspace(
        &self,
        cx: &mut App,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
    ) {
        let workspace = self.workspace.clone();
        let _ = self.main_window.update(cx, |_, window, cx| {
            let _ = workspace.update(cx, |workspace, cx| f(workspace, window, cx));
            window.activate_window();
        });
    }

    /// "Go to file": the active panel shows the file's folder with the
    /// cursor on it; for an archive entry, its folder inside the archive.
    fn go_to_file(&mut self, cx: &mut Context<Self>) {
        let Some(hit) = self.current().cloned() else {
            return;
        };
        let start = self.results_start.clone();
        self.with_workspace(cx, |workspace, window, cx| match &hit.inner {
            Some(inner) => workspace.go_to_archive_entry(&hit.path, inner, window, cx),
            None => workspace.go_to_location(&start.at(hit.path.clone()), window, cx),
        });
    }

    /// Upstream `cm_AddToStash` of this window: everything found.
    fn add_to_stash(&mut self, cx: &mut Context<Self>) {
        if self.results_start.needs_source() {
            self.status = tr("Only local files can go into the stash").into();
            return cx.notify();
        }
        let files = self.results.iter().filter(|hit| hit.inner.is_none());
        let paths: Vec<PathBuf> = files.map(|hit| hit.path.clone()).collect();
        self.status = trf!("{} files were added to the stash", paths.len()).into();
        cx.notify();
        self.with_workspace(cx, |workspace, _, cx| workspace.stash_paths(paths, cx));
    }

    /// "Feed to panel": all results in the active panel. Archive entries
    /// cannot be shown in a flat view of the start folder; they are left
    /// out.
    fn feed_to_panel(&mut self, cx: &mut Context<Self>) {
        let start = self.results_start.clone();
        let mut skipped = 0;
        let mut results: Vec<PathBuf> = Vec::new();
        for hit in &self.results {
            if hit.inner.is_some() {
                skipped += 1;
                continue;
            }
            if let Ok(rel) = hit.path.strip_prefix(start.source_path())
                && !results.iter().any(|known| known == rel)
            {
                results.push(rel.to_owned());
            }
        }
        if skipped > 0 {
            self.status =
                format!("{skipped} entries inside archives are not fed to the panel").into();
            cx.notify();
        }
        self.with_workspace(cx, |workspace, window, cx| {
            workspace.show_results(start, results, window, cx)
        });
    }

    fn view_or_edit(&mut self, edit: bool, cx: &mut Context<Self>) {
        let Some(hit) = self.current().cloned() else {
            return;
        };
        if hit.inner.is_some() {
            self.status =
                tr("Files inside archives need to be extracted first (Go to file, F5)").into();
            return cx.notify();
        }
        if self.results_start.needs_source() {
            // The panel opens a copy, and looks after an edited one.
            let (Some(dir), Some(name)) = (hit.path.parent(), hit.path.file_name()) else {
                return;
            };
            let file = crate::copies::Original {
                dir: self.results_start.at(dir.to_owned()),
                name: name.to_owned(),
                size: hit.size,
                modified: hit.modified,
            };
            return self.with_workspace(cx, |workspace, window, cx| {
                workspace.view_or_edit_copy(file, edit, window, cx)
            });
        }
        let path = hit.path.clone();
        let tools = crate::toolbar::Tools::get(cx);
        let started = crate::location::off_ui(move || {
            tools
                .act(if edit { "edit" } else { "view" }, &path)
                .unwrap_or_else(|| tools.view_or_edit(&path, edit))
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Err(err)) = started.await {
                this.update(cx, |this, cx| {
                    this.status = format!("{}: {err}", hit.path.display()).into();
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    // --- templates (upstream "Load/Save" page) ------------------------------

    /// The form as a template (upstream `FillFindOptions`).
    fn to_template(&self, name: String, with_start: bool, cx: &App) -> SearchTemplate {
        let value = |input: &Entity<InputState>| Self::value(input, cx);
        let number = |input: &Entity<InputState>| value(input).trim().parse().ok();
        let text = value(&self.text);
        SearchTemplate {
            name,
            start_path: if with_start {
                value(&self.start)
            } else {
                String::new()
            },
            masks: value(&self.masks),
            exclude_files: value(&self.exclude_files),
            exclude_dirs: value(&self.exclude_dirs),
            depth: match Self::selected(&self.depth, cx) {
                0 => None,
                n => Some(n as u32 - 1),
            },
            partial_names: self.has(Flag::PartialNames),
            regex_names: self.has(Flag::RegexNames),
            follow_links: self.has(Flag::FollowLinks),
            archives: self.has(Flag::Archives),
            attributes: value(&self.attributes),
            date_from: value(&self.date_from).trim().to_owned(),
            date_to: value(&self.date_to).trim().to_owned(),
            newer_than: number(&self.age),
            newer_than_unit: TimeUnit::ALL[Self::selected(&self.age_unit, cx).min(6)],
            size_from: value(&self.size_min).trim().parse().ok(),
            size_to: value(&self.size_max).trim().parse().ok(),
            size_unit: SizeUnit::ALL[Self::selected(&self.size_unit, cx).min(4)],
            replace_text: (self.has(Flag::Replace) && !text.is_empty())
                .then(|| value(&self.replace)),
            find_text: (!text.is_empty()).then_some(text),
            hex: self.has(Flag::Hex),
            office_xml: self.has(Flag::Office),
            case_sensitive: self.has(Flag::CaseSensitive),
            whole_word: self.has(Flag::WholeWord),
            not_containing: self.has(Flag::NotContaining),
            text_regex: self.has(Flag::TextRegex),
            encodings: value(&self.encodings),
            duplicates: self.has(Flag::Duplicates).then(|| Duplicates {
                name: self.has(Flag::DupName),
                size: self.has(Flag::DupSize),
                hash: self.has(Flag::DupHash),
                content: self.has(Flag::DupContent),
            }),
            content_plugins: self.plugin_conditions(cx),
            content_plugins_all: self.plugins_all,
            search_plugin: if self.has(Flag::SearchPlugin) {
                self.search_plugin.clone()
            } else {
                String::new()
            },
            check_search_plugin: self.has(Flag::CheckFound),
        }
    }

    /// Upstream `LoadTemplate`: the template into the form; an empty start
    /// path keeps the window's folder.
    fn load_template(&mut self, t: &SearchTemplate, window: &mut Window, cx: &mut Context<Self>) {
        if !t.start_path.is_empty() {
            Self::set(&self.start, &t.start_path, window, cx);
        }
        Self::set(&self.masks, &t.masks, window, cx);
        Self::set(&self.exclude_files, &t.exclude_files, window, cx);
        Self::set(&self.exclude_dirs, &t.exclude_dirs, window, cx);
        Self::set(&self.attributes, &t.attributes, window, cx);
        Self::set(&self.date_from, &t.date_from, window, cx);
        Self::set(&self.date_to, &t.date_to, window, cx);
        let number = |n: Option<u64>| n.map(|n| n.to_string()).unwrap_or_default();
        Self::set(&self.age, number(t.newer_than.map(u64::from)), window, cx);
        Self::set(&self.size_min, number(t.size_from), window, cx);
        Self::set(&self.size_max, number(t.size_to), window, cx);
        Self::set(
            &self.text,
            t.find_text.clone().unwrap_or_default(),
            window,
            cx,
        );
        Self::set(
            &self.replace,
            t.replace_text.clone().unwrap_or_default(),
            window,
            cx,
        );
        let encodings = if t.encodings.trim().is_empty() {
            "utf-8"
        } else {
            &t.encodings
        };
        Self::set(&self.encodings, encodings, window, cx);
        let depth = t
            .depth
            .map_or(0, |d| (d as usize + 1).min(DEPTHS.len() - 1));
        Self::select(&self.depth, depth, window, cx);
        Self::select(&self.age_unit, t.newer_than_unit.index(), window, cx);
        Self::select(&self.size_unit, t.size_unit.index(), window, cx);
        let dups = t.duplicates.unwrap_or_default();
        if !t.search_plugin.is_empty() {
            // One that is gone is missed when the search starts.
            self.search_plugin = (Config::get(cx).settings.plugins)
                .search_plugin(&t.search_plugin)
                .map_or_else(|| t.search_plugin.clone(), |plugin| plugin.label());
        }
        self.flags = [
            (Flag::Plugins, t.content_plugins.is_some()),
            (Flag::SearchPlugin, !t.search_plugin.is_empty()),
            (Flag::CheckFound, t.check_search_plugin),
            (Flag::PartialNames, t.partial_names),
            (Flag::RegexNames, t.regex_names),
            (Flag::FollowLinks, t.follow_links),
            (Flag::Archives, t.archives),
            (Flag::CaseSensitive, t.case_sensitive),
            (Flag::WholeWord, t.whole_word),
            (Flag::TextRegex, t.text_regex),
            (Flag::NotContaining, t.not_containing),
            (Flag::Hex, t.hex),
            (Flag::Office, t.office_xml),
            (Flag::Replace, t.replace_text.is_some()),
            (Flag::Duplicates, t.duplicates.is_some()),
            (Flag::DupName, dups.name),
            (Flag::DupSize, dups.size),
            (Flag::DupHash, dups.hash),
            (Flag::DupContent, dups.content),
        ]
        .into_iter()
        .filter_map(|(flag, on)| on.then_some(flag))
        .collect();
        self.plugin_rows.clear();
        self.plugins_all = t.content_plugins_all;
        if let Some(conditions) = &t.content_plugins {
            self.show_plugins(window, cx);
            for condition in conditions {
                self.add_plugin_row(condition.clone(), window, cx);
            }
        }
        self.status = trf!("Template {} loaded", t.name).into();
        self.page = Page::Search;
        cx.notify();
    }

    fn templates(cx: &App) -> &[SearchTemplate] {
        &Config::get(cx).settings.search_templates
    }

    fn select_template(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.template = Some(index);
        if let Some(t) = Self::templates(cx).get(index) {
            let name = t.name.clone();
            Self::set(&self.template_name, name, window, cx);
        }
        cx.notify();
    }

    /// The search template `name`, for a window just opened.
    fn use_template(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let found = Self::templates(cx)
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(name))
            .cloned();
        match found {
            Some(template) => self.load_template(&template, window, cx),
            None => self.status = trf!("No search template \"{}\"", name).into(),
        }
    }

    /// What is searched for and where, and how far that is (for
    /// `cm_ViewSearches`).
    pub(crate) fn summary(&self, cx: &App) -> (String, String) {
        let found = match self.control.is_some() {
            true => trf!("{} found, searching", self.results.len()),
            false => trf!("{} found", self.results.len()),
        };
        (self.described(cx), found)
    }

    fn described(&self, cx: &App) -> String {
        let value = |input: &Entity<InputState>| Self::value(input, cx);
        let (masks, text) = (value(&self.masks), value(&self.text));
        let what = match text.trim().is_empty() {
            true => masks,
            false => format!("{masks} \"{text}\""),
        };
        trf!("{} in {}", what, value(&self.start))
    }

    fn load_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(t) = self
            .template
            .and_then(|index| Self::templates(cx).get(index))
            .cloned()
        else {
            self.status = tr("Choose a template first").into();
            return cx.notify();
        };
        self.load_template(&t, window, cx);
    }

    /// Upstream `SaveTemplate`: the form under the typed name; a template
    /// of that name is replaced.
    fn save_template(&mut self, with_start: bool, cx: &mut Context<Self>) {
        let name = Self::value(&self.template_name, cx).trim().to_owned();
        if name.is_empty() {
            self.status = tr("Give the template a name").into();
            return cx.notify();
        }
        let template = self.to_template(name.clone(), with_start, cx);
        let result = cx.update_global::<Config, _>(|config, _| {
            let index = dc_config::search::save(&mut config.settings.search_templates, template);
            config.save().map(|()| index)
        });
        match result {
            Ok(index) => {
                self.template = Some(index);
                self.status = trf!("Template {name} saved", name).into();
            }
            Err(err) => self.status = trf!("Template not saved: {err}", err).into(),
        }
        cx.notify();
    }

    fn delete_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.template else {
            return;
        };
        let result = cx.update_global::<Config, _>(|config, _| {
            let list = &mut config.settings.search_templates;
            if index < list.len() {
                list.remove(index);
            }
            let len = list.len();
            config.save().map(|()| len)
        });
        match result {
            // Upstream keeps the same row selected, or the new last one.
            Ok(0) => {
                self.template = None;
                Self::set(&self.template_name, "", window, cx);
            }
            Ok(len) => self.select_template(index.min(len - 1), window, cx),
            Err(err) => self.status = trf!("Templates not saved: {err}", err).into(),
        }
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let in_list = self.list_focus.is_focused(window);
        match key {
            "escape" => {
                if self.control.is_some() {
                    self.cancel();
                } else {
                    window.remove_window();
                }
            }
            "f3" if in_list => self.view_or_edit(false, cx),
            "f4" if in_list => self.view_or_edit(true, cx),
            "enter" if in_list => self.go_to_file(cx),
            "up" | "down" | "home" | "end" | "pageup" | "pagedown" if in_list => {
                let last = self.results.len().saturating_sub(1);
                self.cursor = match key {
                    "up" => self.cursor.saturating_sub(1),
                    "down" => (self.cursor + 1).min(last),
                    "home" => 0,
                    "end" => last,
                    "pageup" => self.cursor.saturating_sub(10),
                    _ => (self.cursor + 10).min(last),
                };
                self.scroll
                    .scroll_to_item(self.cursor, gpui::ScrollStrategy::Nearest);
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl FindWindow {
    /// Upstream's `cbUsePlugin` and `cmbPlugin`, with a switch to take the
    /// plugin at its word, as upstream does.
    fn search_plugin_rows(
        &self,
        used: Checkbox,
        check: Checkbox,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let theme = cx.theme();
        let rows = div().flex().flex_col().gap_2();
        let labels = search_plugins(cx);
        if labels.is_empty() {
            return rows
                .text_color(theme.muted_foreground)
                .child(tr("No search plugins (.dsx) are set up."));
        }
        let this = cx.entity().downgrade();
        let choice = Button::new("search-plugin")
            .label(self.search_plugin.clone())
            .compact()
            .outline()
            .disabled(!self.has(Flag::SearchPlugin))
            .dropdown_menu(move |mut menu, _, _| {
                for label in &labels {
                    let (this, text) = (this.clone(), label.clone());
                    menu =
                        menu.item(PopupMenuItem::new(label.clone()).on_click(move |_, _, cx| {
                            this.update(cx, |this, cx| {
                                this.search_plugin = text.clone();
                                cx.notify();
                            })
                            .ok();
                        }));
                }
                menu
            });
        let row = || div().flex().flex_row().items_center().gap_2();
        rows.child(row().child(used).child(choice))
            .child(row().pl_6().map(|row| {
                if self.uses_locate(cx) {
                    row.text_color(theme.muted_foreground).child(tr(
                        "Fast, but misses files that are newer than the database \
                         (updatedb), and folders it leaves out.",
                    ))
                } else {
                    row.child(check)
                }
            }))
    }

    /// Upstream's frame `TfrmSearchPlugin`
    /// (`doublecmd/src/frames/fsearchplugin.pas`).
    fn plugins_page(&self, used: Checkbox, cx: &mut Context<Self>) -> gpui::Div {
        let theme = cx.theme().clone();
        let page = div().flex().flex_col().gap_2();
        let row = || div().flex().flex_row().items_center().gap_2();
        if content::plugins().is_empty() {
            return page.text_color(theme.muted_foreground).child(tr(
                "No content plugins (.wdx) are set up. They are taken over from \
                 Double Commander, or listed in settings.toml under [plugins].",
            ));
        }
        let on = self.has(Flag::Plugins);
        let combine = |text: &'static str, all: bool, cx: &mut Context<Self>| {
            button(&theme, text.into(), text.into(), self.plugins_all == all).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    this.plugins_all = all;
                    cx.notify();
                },
            ))
        };
        let mut page = page.child(
            row()
                .child(used)
                .child(combine(tr("all"), true, cx))
                .child(combine(tr("any"), false, cx))
                .child("of these:"),
        );
        for (index, line) in self.plugin_rows.iter().enumerate() {
            let choice = |part: RowPart, cx: &mut Context<Self>| {
                let this = cx.entity().downgrade();
                let choices = line.choices(part);
                let text = match line.text(part) {
                    text if text.is_empty() && part == RowPart::Value => "▾".to_owned(),
                    text if text.is_empty() => "—".to_owned(),
                    text => text,
                };
                Button::new(SharedString::from(format!("{part:?}-{index}")))
                    .label(text)
                    .compact()
                    .outline()
                    .disabled(!on)
                    .dropdown_menu(move |mut menu, _, _| {
                        if choices.is_empty() {
                            return menu.label(tr("Nothing to choose (yet)"));
                        }
                        for (n, text) in choices.iter().enumerate() {
                            let this = this.clone();
                            menu = menu.item(PopupMenuItem::new(text.clone()).on_click(
                                move |_, window, cx| {
                                    this.update(cx, |this, cx| {
                                        if let Some(row) = this.plugin_rows.get_mut(index) {
                                            row.choose(part, n, window, cx);
                                        }
                                        cx.notify();
                                    })
                                    .ok();
                                },
                            ));
                        }
                        menu.scrollable(true).max_h(px(360.0))
                    })
            };
            let has_unit = !line.condition.unit.is_empty();
            let has_values = !line.choices(RowPart::Value).is_empty();
            page = page.child(
                row()
                    .child(choice(RowPart::Plugin, cx))
                    .child(choice(RowPart::Field, cx))
                    .when(has_unit, |row| row.child(choice(RowPart::Unit, cx)))
                    .child(choice(RowPart::Operator, cx))
                    .child(div().flex_1().child(Input::new(&line.value).disabled(!on)))
                    .when(has_values, |row| row.child(choice(RowPart::Value, cx)))
                    .child(
                        button(
                            &theme,
                            SharedString::from(format!("remove-{index}")),
                            tr("Remove").into(),
                            false,
                        )
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                if index < this.plugin_rows.len() {
                                    this.plugin_rows.remove(index);
                                }
                                cx.notify();
                            },
                        )),
                    ),
            );
        }
        page.child(
            row().child(
                button(
                    &theme,
                    "add-condition".into(),
                    tr("Add condition").into(),
                    false,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    if !this.has(Flag::Plugins) {
                        this.toggle(Flag::Plugins, window, cx);
                    }
                    this.add_plugin_row(PluginCondition::default(), window, cx);
                })),
            ),
        )
    }
}

impl Focusable for FindWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for FindWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let label = |text: &'static str| {
            div()
                .w(px(110.0))
                .flex_none()
                .text_color(theme.muted_foreground)
                .child(text)
        };
        let row = || div().flex().flex_row().items_center().gap_2();
        let field = |input: &Entity<InputState>| div().flex_1().child(Input::new(input));
        let narrow = |input: &Entity<InputState>, w: f32| div().w(px(w)).child(Input::new(input));
        let check = |flag: Flag, cx: &mut Context<Self>| {
            let text = FLAGS
                .iter()
                .find(|(f, _)| *f == flag)
                .map_or("", |(_, t)| tr(t));
            Checkbox::new(SharedString::from(format!("{flag:?}")))
                .label(text)
                .checked(self.has(flag))
                .disabled(!enabled(&self.flags, flag))
                .on_click(
                    cx.listener(move |this, _: &bool, window, cx| this.toggle(flag, window, cx)),
                )
        };
        // Upstream's combo boxes: the field's history in a drop-down.
        let history = |field: Field, cx: &mut Context<Self>| {
            let this = cx.entity().downgrade();
            Button::new(SharedString::from(format!("history-{field:?}")))
                .label("▾")
                .compact()
                .outline()
                .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |mut menu, _, cx| {
                    let items = std::mem::take(field.list(&mut Typed::get(cx)));
                    if items.is_empty() {
                        return menu.item(PopupMenuItem::new(tr("No history yet")).disabled(true));
                    }
                    for item in items {
                        let this = this.clone();
                        let text = item.clone();
                        menu =
                            menu.item(PopupMenuItem::new(item).on_click(move |_, window, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    let input = this.input(field).clone();
                                    Self::set(&input, text.clone(), window, cx);
                                    cx.notify();
                                });
                            }));
                    }
                    menu.scrollable(true).max_h(px(360.0))
                })
        };
        let with_history = |field: Field, input: &Entity<InputState>, cx: &mut Context<Self>| {
            div()
                .flex_1()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .child(div().flex_1().child(Input::new(input)))
                .child(history(field, cx))
        };
        let searching = self.control.is_some();
        let list_focused = self.list_focus.is_focused(window);
        let count = self.results.len();
        let font = crate::fonts::font(crate::fonts::Place::SearchResults, cx);
        let row_height = font.row_height() + 2.0;
        let results = uniform_list(
            "results",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                let theme = cx.theme();
                range
                    .map(|index| {
                        let current = index == this.cursor;
                        font.apply(div())
                            .id(index)
                            .h(px(row_height))
                            .w_full()
                            .px_2()
                            .flex()
                            .items_center()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .when(current && list_focused, |row| row.bg(theme.list_active))
                            .when(current && !list_focused, |row| {
                                row.border_1().border_color(theme.list_active_border)
                            })
                            .child(this.results[index].label(&this.results_start))
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                this.cursor = index;
                                window.focus(&this.list_focus, cx);
                                if event.click_count() == 2 {
                                    this.go_to_file(cx);
                                }
                                cx.notify();
                            }))
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1();
        let buttons = row().justify_end().child(
            ButtonRow::new()
                .accept(if searching {
                    icon_button(
                        &theme,
                        "cancel",
                        ButtonIcon::Cross,
                        tr("Cancel (Esc)"),
                        false,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.cancel();
                        cx.notify();
                    }))
                } else {
                    icon_button(
                        &theme,
                        "start",
                        ButtonIcon::Search,
                        tr("Start (Enter)"),
                        self.page != Page::Templates,
                    )
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            if this.page == Page::Templates {
                                this.page = Page::Search;
                            }
                            this.start_search(window, cx)
                        },
                    ))
                })
                .other(
                    icon_button(&theme, "goto", ButtonIcon::GoTo, tr("Go to file"), false)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.go_to_file(cx))),
                )
                .other(
                    icon_button(
                        &theme,
                        "feed",
                        ButtonIcon::Panel,
                        tr("Feed to panel"),
                        false,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.feed_to_panel(cx))),
                )
                .other(
                    icon_button(
                        &theme,
                        "stash",
                        ButtonIcon::Stash,
                        tr("Add to Stash"),
                        false,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.add_to_stash(cx))),
                )
                .cancel(
                    icon_button(&theme, "close", ButtonIcon::Cross, tr("Close"), false).on_click(
                        cx.listener(|this, _: &ClickEvent, window, _| {
                            this.cancel();
                            window.remove_window();
                        }),
                    ),
                ),
        );
        let template_count = Self::templates(cx).len();
        let tab = |page: Page, text: String, cx: &mut Context<Self>| {
            button(
                &theme,
                SharedString::from(format!("page-{page:?}")),
                text.into(),
                self.page == page,
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.page = page;
                if page == Page::Plugins {
                    this.show_plugins(window, cx);
                }
                cx.notify();
            }))
        };
        let tabs = row()
            .child(tab(Page::Search, tr("Search").into(), cx))
            .child(tab(
                Page::Plugins,
                match self.plugin_rows.len() * usize::from(self.has(Flag::Plugins))
                    + usize::from(self.has(Flag::SearchPlugin))
                {
                    0 => tr("Plugins").into(),
                    used => trf!("Plugins ({used})", used),
                },
                cx,
            ))
            .child(tab(
                Page::Templates,
                trf!("Templates ({template_count})", template_count),
                cx,
            ));
        let form = match self.page {
            Page::Search => div()
                .gap_2()
                .flex()
                .flex_col()
                .child(row().child(label(tr("Search in"))).child(with_history(
                    Field::Start,
                    &self.start,
                    cx,
                )))
                .child(
                    row()
                        .child(label(tr("File masks")))
                        .child(with_history(Field::Masks, &self.masks, cx))
                        .child(check(Flag::PartialNames, cx))
                        .child(check(Flag::RegexNames, cx)),
                )
                .child(
                    row()
                        .child(label(tr("Exclude files")))
                        .child(with_history(Field::ExcludeFiles, &self.exclude_files, cx))
                        .child(
                            div()
                                .text_color(theme.muted_foreground)
                                .child(tr("folders")),
                        )
                        .child(with_history(Field::ExcludeDirs, &self.exclude_dirs, cx)),
                )
                .child(
                    row()
                        .child(label(tr("Subfolders")))
                        .child(div().w(px(200.0)).child(Select::new(&self.depth)))
                        .child(check(Flag::FollowLinks, cx))
                        .child(check(Flag::Archives, cx)),
                )
                .child(row().child(label(tr("Find text"))).child(with_history(
                    Field::Text,
                    &self.text,
                    cx,
                )))
                .child(
                    row()
                        .flex_wrap()
                        .child(label(""))
                        .child(check(Flag::CaseSensitive, cx))
                        .child(check(Flag::WholeWord, cx))
                        .child(check(Flag::TextRegex, cx))
                        .child(check(Flag::NotContaining, cx))
                        .child(check(Flag::Hex, cx))
                        .child(check(Flag::Office, cx)),
                )
                .child(
                    row()
                        .child(
                            div()
                                .w(px(110.0))
                                .flex_none()
                                .child(check(Flag::Replace, cx)),
                        )
                        .child(with_history(Field::Replace, &self.replace, cx)),
                )
                .child(
                    row()
                        .child(label(tr("Encodings")))
                        .child(field(&self.encodings)),
                )
                .child(
                    row()
                        .child(label(tr("Modified")))
                        .child(narrow(&self.date_from, 170.0))
                        .child(tr("to"))
                        .child(narrow(&self.date_to, 170.0))
                        .child(tr("or newer than"))
                        .child(narrow(&self.age, 60.0))
                        .child(div().w(px(110.0)).child(Select::new(&self.age_unit))),
                )
                .child(
                    row()
                        .child(label(tr("Size")))
                        .child(narrow(&self.size_min, 110.0))
                        .child(tr("to"))
                        .child(narrow(&self.size_max, 110.0))
                        .child(div().w(px(100.0)).child(Select::new(&self.size_unit)))
                        .child(
                            div()
                                .text_color(theme.muted_foreground)
                                .child(tr("Attributes")),
                        )
                        .child(field(&self.attributes)),
                )
                .child(
                    row()
                        .child(label(""))
                        .child(check(Flag::Duplicates, cx))
                        .child(check(Flag::DupName, cx))
                        .child(check(Flag::DupSize, cx))
                        .child(check(Flag::DupHash, cx))
                        .child(check(Flag::DupContent, cx)),
                ),
            Page::Plugins => {
                let (used, checked) = (check(Flag::SearchPlugin, cx), check(Flag::CheckFound, cx));
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(self.search_plugin_rows(used, checked, cx))
                    .child(self.plugins_page(check(Flag::Plugins, cx), cx))
            }
            Page::Templates => {
                let selected = self.template;
                let names: Vec<String> =
                    Self::templates(cx).iter().map(|t| t.name.clone()).collect();
                let list = div()
                    .id("templates")
                    .h(px(220.0))
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.colors.list)
                    .children(names.into_iter().enumerate().map(|(index, name)| {
                        div()
                            .id(SharedString::from(format!("template-{index}")))
                            .h(px(22.0))
                            .px_2()
                            .flex()
                            .items_center()
                            .when(selected == Some(index), |row| row.bg(theme.list_active))
                            .child(name)
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                this.select_template(index, window, cx);
                                if event.click_count() == 2 {
                                    this.load_selected(window, cx);
                                }
                            }))
                    }))
                    .when(template_count == 0, |list| {
                        list.child(div().p_2().text_color(theme.muted_foreground).child(tr(
                            "No templates yet: fill in the search, name it below and save it.",
                        )))
                    });
                div()
                    .gap_2()
                    .flex()
                    .flex_col()
                    .child(list)
                    .child(
                        row()
                            .child(label(tr("Name")))
                            .child(field(&self.template_name))
                            .child(
                                button(&theme, "load".into(), tr("Load").into(), true).on_click(
                                    cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.load_selected(window, cx)
                                    }),
                                ),
                            )
                            .child(button(&theme, "save".into(), tr("Save").into(), false).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.save_template(false, cx)
                                }),
                            ))
                            .child(
                                button(
                                    &theme,
                                    "save-start".into(),
                                    tr("Save with folder").into(),
                                    false,
                                )
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.save_template(true, cx)
                                })),
                            )
                            .child(
                                button(&theme, "delete".into(), tr("Delete").into(), false)
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.delete_template(window, cx)
                                    })),
                            ),
                    )
                    .child(div().text_color(theme.muted_foreground).child(
                        tr("A template keeps the whole search form; \"Save with folder\" also keeps Search in. Imported from Double Commander's SearchTemplates."),
                    ))
            }
        };
        div()
            .id("find")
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
                    TitleBar::new().child(div().flex_1().text_center().child(tr("Find files"))),
                )
            })
            .child(
                div()
                    .p_3()
                    .gap_2()
                    .flex()
                    .flex_col()
                    .child(tabs)
                    .child(form)
                    .child(buttons),
            )
            .child(
                div()
                    .px_3()
                    .pb_1()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(theme.muted_foreground)
                    .child(self.status.clone()),
            )
            .child(
                div()
                    .id("results-box")
                    .track_focus(&self.list_focus)
                    .mx_3()
                    .mb_3()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.colors.list)
                    .child(results),
            )
    }
}

impl Drop for FindWindow {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn upstreams_locate_plugin_is_replaced() {
        assert!(is_locate(LOCATE, None));
        assert!(is_locate(
            "x",
            Some("%COMMANDER_PATH%/plugins/DSXLocate.dsx")
        ));
        assert!(!is_locate("locate", Some("/p/other.dsx")));
    }

    #[test]
    fn a_search_plugin_excludes_archives_and_replace() {
        let mut flags = vec![Flag::Archives, Flag::Replace, Flag::Plugins];
        assert!(!enabled(&flags, Flag::CheckFound));
        flags.push(Flag::SearchPlugin);
        apply_rules(&mut flags, Flag::SearchPlugin, true);
        assert_eq!(flags, [Flag::Plugins, Flag::SearchPlugin]);
        assert!(!enabled(&flags, Flag::Archives) && !enabled(&flags, Flag::Replace));
        assert!(enabled(&flags, Flag::CheckFound));
    }

    #[test]
    fn dates_and_sizes_parse() {
        let from = parse_date("2026-01-02", false).unwrap().unwrap();
        let to = parse_date("2026-01-02", true).unwrap().unwrap();
        assert_eq!(to.duration_since(from).unwrap().as_secs(), 86399);
        let at = parse_date("2026-01-02 10:30", false).unwrap().unwrap();
        assert_eq!(at.duration_since(from).unwrap().as_secs(), 10 * 3600 + 1800);
        assert_eq!(parse_date(" ", false).unwrap(), None);
        assert!(parse_date("02.01.2026", false).is_err());
        assert_eq!(parse_size("3", SizeUnit::Kilo).unwrap(), Some(3072));
        assert_eq!(parse_size("1", SizeUnit::Tera).unwrap(), Some(1 << 40));
        assert_eq!(parse_size("", SizeUnit::Bytes).unwrap(), None);
        assert!(parse_size("x", SizeUnit::Bytes).is_err());
        assert!(age_limit(2, TimeUnit::Day).unwrap() < SystemTime::now());
        assert!(age_limit(5, TimeUnit::Second).unwrap() < SystemTime::now());
    }
}
