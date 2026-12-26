// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Content (WDX) plugins in the app (ADR-000071): which there are, their
//! fields in column functions, and the values of a panel's files, fetched on
//! a thread of its own.

use std::{
    collections::{HashSet, VecDeque},
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::RecvTimeoutError,
    },
    time::{Duration, SystemTime},
};

use dc_config::search::PluginCondition;
use dc_core::{Control, EntryKind, FileEntry};
use dc_plugins::{
    PluginError,
    wdx::{
        Date, DetectString, FieldKind, FileFacts, Time, Value, WdxField, WdxInfo, WdxPlugin,
        WdxSession,
    },
};
use dc_vfs_local::search::{ConditionError, FileCondition};
use futures::channel::mpsc;
use regex::Regex;

pub mod menu;

use crate::{
    columns::{ColumnLayout, Part},
    config::Config,
    i18n::{tr, trf},
    model::{Row, RowRef},
};

/// How long a column waits for one file. Longer than any value takes that is
/// worth a column, and a file that never ends must not block the others.
pub const PATIENCE: Duration = Duration::from_secs(30);

/// A configured plugin.
pub struct Content {
    /// Its name in functions.
    pub name: String,
    /// The plugin.
    pub session: WdxSession,
    path: PathBuf,
    /// Where it keeps its settings.
    config_dir: PathBuf,
    /// The detect string of the settings; empty asks the plugin.
    detect: String,
    /// The files it is for, once it is known; `None` fits nothing.
    files: OnceLock<Option<DetectString>>,
    /// The user was told that it does not work.
    reported: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

static PLUGINS: Mutex<Vec<Arc<Content>>> = Mutex::new(Vec::new());

/// Takes the plugins of `config` from now on.
pub fn configure(config: &Config) {
    let config_dir = config.plugin_dir();
    let mut plugins = Vec::new();
    config.with_path_vars(|vars| {
        for plugin in config.settings.plugins.enabled_content() {
            let path = PathBuf::from(dc_config::hotlist::expand_path(&plugin.path, vars));
            plugins.push(Arc::new(Content {
                name: plugin.name.clone(),
                session: WdxSession::new(WdxPlugin::new(path.clone(), config_dir.clone())),
                path,
                config_dir: config_dir.clone(),
                detect: plugin.detect.clone(),
                files: OnceLock::new(),
                reported: AtomicBool::new(false),
            }));
        }
    });
    let mut known = lock(&PLUGINS);
    for plugin in &mut plugins {
        let same = |old: &&Arc<Content>| {
            (&old.name, &old.path, &old.detect) == (&plugin.name, &plugin.path, &plugin.detect)
        };
        if let Some(old) = known.iter().find(same) {
            *plugin = old.clone();
        }
    }
    let old = std::mem::replace(&mut *known, plugins);
    // Those no longer used end here, which may take seconds.
    if !old.is_empty() {
        std::thread::spawn(move || drop(old));
    }
}

/// All plugins, in the order of the settings.
pub fn plugins() -> Vec<Arc<Content>> {
    lock(&PLUGINS).clone()
}

/// The plugin `name`, in any case.
pub fn plugin(name: &str) -> Option<Arc<Content>> {
    let name = name.to_lowercase();
    plugins()
        .into_iter()
        .find(|p| p.name.to_lowercase() == name)
}

/// Starts all plugins to learn their fields. Returns at once; what it
/// returns ends when they are known.
pub fn preload() -> impl Future<Output = ()> + use<> {
    let starting: Vec<_> = plugins()
        .into_iter()
        .filter(|plugin| plugin.session.known_info().is_none())
        .map(|plugin| {
            crate::location::off_ui(move || {
                if let Err(err) = plugin.info(&Control::new()) {
                    tracing::warn!(plugin = plugin.name, "{err}");
                }
            })
        })
        .collect();
    async move {
        futures::future::join_all(starting).await;
    }
}

/// Ends the plugins that run, side by side. Blocking.
pub fn shut_down() {
    std::thread::scope(|scope| {
        for plugin in plugins() {
            if plugin.session.is_running() {
                scope.spawn(move || plugin.session.shutdown());
            }
        }
    });
}

/// Whether there is something to end before the program does.
pub fn any_running() -> bool {
    plugins().iter().any(|p| p.session.is_running())
}

impl Content {
    /// What the plugin offers. Blocking, the first time.
    pub fn info(&self, control: &Control) -> Result<Arc<WdxInfo>, PluginError> {
        if let Some(info) = self.session.known_info() {
            return Ok(info);
        }
        if let Err(err) = std::fs::create_dir_all(&self.config_dir) {
            tracing::warn!("plugin settings directory: {err}");
        }
        self.session.info(control)
    }

    /// Whether the plugin is for this file. May read the file.
    fn fits(&self, facts: &FileFacts, control: &Control) -> Result<bool, PluginError> {
        let files = match self.files.get() {
            Some(files) => files,
            None => {
                let text = match self.detect.as_str() {
                    "" => self.info(control)?.detect.clone(),
                    text => text.to_owned(),
                };
                self.files.get_or_init(|| match DetectString::parse(&text) {
                    Ok(files) => Some(files),
                    Err(err) => {
                        tracing::warn!(plugin = self.name, "{err}");
                        None
                    }
                })
            }
        };
        Ok(files.as_ref().is_some_and(|files| files.matches(facts)))
    }

    /// The values of `fields` (name and unit) for the local file `path`,
    /// empty where there are none. Blocking.
    pub fn values(
        &self,
        path: &Path,
        facts: &FileFacts,
        fields: &[(&str, &str)],
        control: &Control,
    ) -> Result<Vec<Value>, PluginError> {
        let mut values = vec![Value::Empty; fields.len()];
        if !self.fits(facts, control)? {
            return Ok(values);
        }
        let info = self.info(control)?;
        let (mut places, mut wanted) = (Vec::new(), Vec::new());
        for (place, (field, unit)) in fields.iter().enumerate() {
            if let Some(index) = info.field_index(field) {
                places.push(place);
                wanted.push((index, info.fields[index].unit_index(unit)));
            }
        }
        let found = self.session.values(path, &wanted, control)?;
        for (place, value) in places.into_iter().zip(found) {
            values[place] = value;
        }
        Ok(values)
    }

    /// The value of a field by the numbers of field and unit, for scripts.
    /// Blocking.
    pub fn value_at(
        &self,
        path: &Path,
        facts: &FileFacts,
        field: usize,
        unit: i32,
        control: &Control,
    ) -> Result<Value, PluginError> {
        if !self.fits(facts, control)? || field >= self.info(control)?.fields.len() {
            return Ok(Value::Empty);
        }
        self.session.value(path, field, unit, control)
    }

    /// The text for the user if `err` means that the plugin does not work at
    /// all; only once.
    pub fn report(&self, err: &PluginError) -> Option<String> {
        if matches!(err, PluginError::Cancelled) {
            return None;
        }
        tracing::warn!(plugin = self.name, "{err}");
        let broken = !matches!(err, PluginError::Crashed { .. } | PluginError::Path { .. });
        (broken && !err.is_cancelled() && !self.reported.swap(true, Ordering::Relaxed))
            .then(|| trf!("Plugin {}: {err}", self.name, err))
    }
}

/// `entry` of `dir` for detect strings; `None` for what plugins must not
/// open: opening a FIFO or device can wait for ever. Looks at the target of
/// links.
pub fn facts(dir: &Path, entry: &FileEntry) -> Option<(PathBuf, FileFacts)> {
    let path = dir.join(&entry.name);
    let size = match &entry.kind {
        EntryKind::File => entry.size,
        EntryKind::Dir => 0,
        EntryKind::Symlink { .. } => {
            let target = path.metadata().ok()?;
            if !target.is_file() && !target.is_dir() {
                return None;
            }
            target.len()
        }
        EntryKind::Special => return None,
    };
    let facts = FileFacts::new(&path, size, entry.is_dir_like());
    Some((path, facts))
}

/// For display; moments in local time.
pub fn text(value: &Value) -> String {
    match value {
        Value::DateTime(time) => crate::format::time(Some(*time)),
        value => value.to_text(),
    }
}

/// Fields that columns and names can show.
pub fn is_short(field: &WdxField) -> bool {
    field.kind != FieldKind::FullText
}

// --- fields in functions --------------------------------------------------------

/// A plugin's field and unit as a column names them, by a number that stays
/// the same while the program runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PluginField(u32);

/// What a [`PluginField`] stands for.
#[derive(Debug, PartialEq, Eq)]
pub struct FieldName {
    /// The plugin.
    pub plugin: String,
    /// The field.
    pub field: String,
    /// The unit, or empty.
    pub unit: String,
}

static FIELDS: Mutex<Vec<Arc<FieldName>>> = Mutex::new(Vec::new());

impl PluginField {
    /// The number for these names.
    pub fn new(plugin: &str, field: &str, unit: &str) -> Self {
        let name = FieldName {
            plugin: plugin.to_owned(),
            field: field.to_owned(),
            unit: unit.to_owned(),
        };
        let mut fields = lock(&FIELDS);
        let index = fields.iter().position(|f| **f == name).unwrap_or_else(|| {
            fields.push(Arc::new(name));
            fields.len() - 1
        });
        Self(index as u32)
    }

    /// Its names.
    pub fn name(self) -> Arc<FieldName> {
        lock(&FIELDS)[self.0 as usize].clone()
    }

    /// Whether the plugin wants the largest first, if that is known.
    pub fn descending(self) -> bool {
        let name = self.name();
        plugin(&name.plugin)
            .and_then(|p| p.session.known_info())
            .and_then(|info| Some(info.fields[info.field_index(&name.field)?].descending))
            .unwrap_or(false)
    }
}

impl std::fmt::Display for FieldName {
    /// The column function, as upstream writes it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            plugin,
            field,
            unit,
        } = self;
        write!(f, "[Plugin({plugin}).{field}{{{unit}}}]")
    }
}

// --- a panel's values -----------------------------------------------------------

/// Tells whether a file is still the one a value was read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp(EntryKind, u64, Option<SystemTime>);

impl Stamp {
    /// Of `entry`. The access time changes when a plugin reads the file.
    pub fn of(entry: &FileEntry) -> Self {
        Self(entry.kind.clone(), entry.size, entry.modified)
    }
}

/// A file whose values are wanted.
#[derive(Clone, Debug)]
pub struct Job {
    /// Where its row was.
    pub index: usize,
    /// The file.
    pub entry: FileEntry,
    /// The fields it has no values of yet.
    pub fields: Vec<PluginField>,
}

/// A folder whose files a [`Loader`] asks plugins about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// A local one, for content plugins.
    Local(PathBuf),
    /// One of a file system plugin, which is asked itself, whatever plugin
    /// the columns name (upstream `GetVariantFileProperty`,
    /// `doublecmd/src/ufilefunctions.pas`).
    Plugin {
        /// The plugin.
        name: String,
        /// The folder in it.
        dir: PathBuf,
    },
}

/// What a [`Loader`] sends.
pub enum Loaded {
    /// The values of a file.
    Values {
        /// The job's.
        index: usize,
        /// The file.
        name: OsString,
        /// The state it was listed in.
        stamp: Stamp,
        /// One for each field of the job.
        values: Vec<(PluginField, Value)>,
    },
    /// For the user.
    Problem(String),
}

#[derive(Default)]
struct Queue {
    /// The rows on the screen, first.
    visible: VecDeque<Job>,
    /// All others that are needed, for sorting.
    rest: VecDeque<Job>,
    /// Those done since `rest` was set.
    done: HashSet<OsString>,
    /// Those asked for whose values are not in the panel yet.
    busy: HashSet<OsString>,
    /// Stops the file being read.
    current: Control,
    running: bool,
}

impl Queue {
    fn next(&mut self) -> Option<Job> {
        loop {
            let job = match self.visible.pop_front() {
                Some(job) => job,
                None => {
                    let job = self.rest.pop_front()?;
                    if self.done.contains(&job.entry.name) {
                        continue;
                    }
                    job
                }
            };
            if self.busy.insert(job.entry.name.clone()) {
                return Some(job);
            }
        }
    }
}

/// Fetches the values for one folder in a panel. Dropping it stops it.
#[derive(Default)]
pub struct Loader {
    queue: Arc<Mutex<Queue>>,
    control: Control,
}

/// See [`Loader::id`].
pub struct LoaderId(Control);

impl LoaderId {
    /// Whether the folder was left: what comes now is about other files,
    /// maybe of the same names.
    pub fn is_over(&self) -> bool {
        self.0.is_cancelled()
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        self.control.cancel();
        lock(&self.queue).current.cancel();
    }
}

impl Loader {
    /// Wants the values of `visible` next, instead of those wanted before,
    /// and then of `rest`, if given. There is a receiver if a thread had to
    /// be started.
    pub fn want(
        &self,
        place: &Place,
        visible: Vec<Job>,
        rest: Option<Vec<Job>>,
    ) -> Option<mpsc::UnboundedReceiver<Loaded>> {
        let mut queue = lock(&self.queue);
        queue.visible = visible.into();
        if let Some(rest) = rest {
            queue.rest = rest.into();
            queue.done.clear();
        }
        if queue.running || (queue.visible.is_empty() && queue.rest.is_empty()) {
            return None;
        }
        queue.running = true;
        drop(queue);
        let (sender, receiver) = mpsc::unbounded();
        let (queue, control, place) = (self.queue.clone(), self.control.clone(), place.clone());
        drop(crate::location::off_ui(move || {
            work(&place, &queue, &control, &sender)
        }));
        Some(receiver)
    }

    /// What tells it from the loaders of other folders.
    pub fn id(&self) -> LoaderId {
        LoaderId(self.control.clone())
    }

    /// The values of `name` have arrived.
    pub fn arrived(&self, name: &OsString) {
        lock(&self.queue).busy.remove(name);
    }
}

fn work(
    place: &Place,
    queue: &Mutex<Queue>,
    control: &Control,
    sender: &mpsc::UnboundedSender<Loaded>,
) {
    // Stops what takes too long.
    let (watch, started) = std::sync::mpsc::channel::<Option<Control>>();
    let watcher = move || {
        let mut current: Option<Control> = None;
        loop {
            current = match started.recv_timeout(PATIENCE) {
                Ok(next) => next,
                Err(RecvTimeoutError::Timeout) => {
                    if let Some(control) = current {
                        control.cancel();
                    }
                    None
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    };
    let name = "content-time".to_owned();
    if let Err(err) = std::thread::Builder::new().name(name).spawn(watcher) {
        tracing::warn!("no time limit for plugins: {err}");
    }
    loop {
        let (job, current) = {
            let mut queue = lock(queue);
            let job = queue.next().filter(|_| !control.is_cancelled());
            let Some(job) = job else {
                queue.running = false;
                return;
            };
            queue.current = Control::new();
            (job, queue.current.clone())
        };
        let dir = match place {
            Place::Local(dir) => dir,
            Place::Plugin { name, dir } => {
                if let Some(loaded) = plugin_values(name, dir, job, &current) {
                    if let Loaded::Values { name, .. } = &loaded {
                        lock(queue).done.insert(name.clone());
                    }
                    let _ = sender.unbounded_send(loaded);
                }
                continue;
            }
        };
        let _ = watch.send(Some(current.clone()));
        let mut values = Vec::with_capacity(job.fields.len());
        let facts = facts(dir, &job.entry);
        // One call for all fields of a plugin.
        let mut left: Vec<(PluginField, Arc<FieldName>)> =
            job.fields.iter().map(|f| (*f, f.name())).collect();
        while let Some((_, first)) = left.first() {
            let name = first.plugin.clone();
            let (these, others) = left.into_iter().partition(|(_, f)| f.plugin == name);
            left = others;
            let these: Vec<(PluginField, Arc<FieldName>)> = these;
            let mut found = Vec::new();
            if let (Some((path, facts)), Some(plugin)) = (&facts, plugin(&name)) {
                let fields: Vec<(&str, &str)> =
                    (these.iter().map(|(_, f)| (&*f.field, &*f.unit))).collect();
                match plugin.values(path, facts, &fields, &current) {
                    Ok(values) => found = values,
                    Err(err) => {
                        if let Some(problem) = plugin.report(&err) {
                            let _ = sender.unbounded_send(Loaded::Problem(problem));
                        }
                    }
                }
            }
            found.resize(these.len(), Value::Empty);
            values.extend(these.into_iter().map(|(field, _)| field).zip(found));
        }
        let _ = watch.send(None);
        // Values after a cancel are none.
        if control.is_cancelled() {
            continue;
        }
        if current.is_cancelled() {
            tracing::warn!(file = %dir.join(&job.entry.name).display(), "plugin took too long");
        }
        let name = job.entry.name.clone();
        lock(queue).done.insert(name.clone());
        let _ = sender.unbounded_send(Loaded::Values {
            index: job.index,
            stamp: Stamp::of(&job.entry),
            name,
            values,
        });
    }
}

/// The values of a file of the file system plugin `name`. `None` if there is
/// nothing to tell: cancelled, or the plugin does not run any more.
fn plugin_values(name: &str, dir: &Path, job: Job, control: &Control) -> Option<Loaded> {
    let names: Vec<Arc<FieldName>> = job.fields.iter().map(|f| f.name()).collect();
    let fields: Vec<(&str, &str)> = names.iter().map(|f| (&*f.field, &*f.unit)).collect();
    let mut values = match crate::file_systems::values(name, dir, &job.entry, &fields, control) {
        Ok(values) => values?,
        Err(_) if control.is_cancelled() => return None,
        Err(PluginError::Cancelled) => {
            let file = dir.join(&job.entry.name);
            tracing::warn!(plugin = name, file = %file.display(), "plugin took too long");
            Vec::new()
        }
        Err(err) => {
            tracing::warn!(plugin = name, "{err}");
            return Some(Loaded::Problem(trf!("Plugin {name}: {err}", name, err)));
        }
    };
    values.resize(job.fields.len(), Value::Empty);
    Some(Loaded::Values {
        index: job.index,
        stamp: Stamp::of(&job.entry),
        name: job.entry.name,
        values: job.fields.into_iter().zip(values).collect(),
    })
}

// --- renaming --------------------------------------------------------------------

/// The text of the column function `function` (without brackets) for a local
/// file, as in a column. Blocking.
pub fn function_text(
    function: &str,
    path: &Path,
    control: &Control,
) -> Result<String, PluginError> {
    let mut row = Row::new(dc_vfs_local::stat_entry(path)?);
    let layout = ColumnLayout::new(&dc_config::Column {
        title: String::new(),
        func: format!("[{function}]"),
        width: 0,
        align: dc_config::Align::Left,
    });
    if let [Part::Plugin(field)] = layout.parts.as_slice() {
        let name = field.name();
        let dir = path.parent().unwrap_or(Path::new("/"));
        let Some(plugin) = plugin(&name.plugin) else {
            return Ok(String::new());
        };
        if let Some((path, facts)) = facts(dir, &row.entry) {
            let values = plugin.values(&path, &facts, &[(&name.field, &name.unit)], control)?;
            row.values = vec![*field].into_iter().zip(values).collect();
        }
    }
    Ok(layout.text(RowRef::Entry(&row)))
}

// --- Find Files --------------------------------------------------------------------

/// What can be asked in Find Files (upstream `TPluginOperator`, in its
/// order): as it is called for numbers and dates, and for text.
pub const OPERATORS: [(&str, &str); 14] = [
    ("=", "equals (match case)"),
    ("≠", "does not equal (match case)"),
    (">", ">"),
    ("<", "<"),
    ("≥", "≥"),
    ("≤", "≤"),
    ("=", "equals"),
    ("≠", "does not equal"),
    ("contains", "contains (match case)"),
    ("does not contain", "does not contain (match case)"),
    ("contains", "contains"),
    ("does not contain", "does not contain"),
    ("matches", "matches the regular expression"),
    ("does not match", "does not match the regular expression"),
];
const EQUAL: usize = 0;
const NOT_EQUAL: usize = 1;
const MORE: usize = 2;
const LESS: usize = 3;
const MORE_EQUAL: usize = 4;
const LESS_EQUAL: usize = 5;
const CI_EQUAL: usize = 6;
const CI_NOT_EQUAL: usize = 7;
const CONTAINS: usize = 8;
const NOT_CONTAINS: usize = 9;
const CI_CONTAINS: usize = 10;
const CI_NOT_CONTAINS: usize = 11;
const REGEX: usize = 12;
const NOT_REGEX: usize = 13;

/// The operators for fields of `kind`, the usual one first (upstream
/// `TPluginPanel.FieldChange`, `doublecmd/src/usearchcontent.pas`).
pub fn operators(kind: FieldKind) -> &'static [usize] {
    match kind {
        FieldKind::Bool => &[EQUAL],
        FieldKind::Choice => &[EQUAL, NOT_EQUAL],
        FieldKind::FullText => &[CI_CONTAINS, CI_NOT_CONTAINS, CONTAINS, NOT_CONTAINS],
        FieldKind::Text => &[
            CI_EQUAL,
            CI_NOT_EQUAL,
            EQUAL,
            NOT_EQUAL,
            CI_CONTAINS,
            CI_NOT_CONTAINS,
            CONTAINS,
            NOT_CONTAINS,
            REGEX,
            NOT_REGEX,
        ],
        _ => &[EQUAL, NOT_EQUAL, MORE, LESS, MORE_EQUAL, LESS_EQUAL],
    }
}

/// Upstream's number for a kind of field (`ft_*`), for templates.
pub fn field_type(kind: FieldKind) -> i64 {
    match kind {
        FieldKind::Int => 2,
        FieldKind::Float => 3,
        FieldKind::Date => 4,
        FieldKind::Time => 5,
        FieldKind::Bool => 6,
        FieldKind::Choice => 7,
        FieldKind::Text => 8,
        FieldKind::FullText => 9,
        FieldKind::DateTime => 10,
        FieldKind::Other(n) => n.into(),
    }
}

/// `text` as a value to compare with fields of `kind`.
fn wanted(kind: FieldKind, text: &str) -> Result<Value, String> {
    let trimmed = text.trim();
    let date = |text: &str| {
        let date = jiff::civil::Date::strptime("%Y-%m-%d", text).ok()?;
        Some(Value::Date(Date {
            year: u16::try_from(date.year()).ok()?,
            month: date.month() as u8,
            day: date.day() as u8,
        }))
    };
    let time = |text: &str| {
        let time = ["%H:%M:%S", "%H:%M"]
            .iter()
            .find_map(|format| jiff::civil::Time::strptime(format, text).ok())?;
        Some(Value::Time(Time {
            hour: time.hour() as u8,
            minute: time.minute() as u8,
            second: time.second() as u8,
        }))
    };
    let moment = |text: &str| {
        let moment = ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"]
            .iter()
            .find_map(|format| jiff::civil::DateTime::strptime(format, text).ok())
            .or_else(|| {
                let date = jiff::civil::Date::strptime("%Y-%m-%d", text).ok()?;
                Some(date.at(0, 0, 0, 0))
            })?;
        let moment = moment.to_zoned(jiff::tz::TimeZone::system()).ok()?;
        Some(Value::DateTime(moment.timestamp().into()))
    };
    let (value, hint) = match kind {
        FieldKind::Int | FieldKind::Float => {
            // Upstream's templates have the decimal sign of the language.
            let number = trimmed.replace(',', ".");
            let value = match number.parse::<i64>() {
                Ok(n) => Some(Value::Int(n)),
                Err(_) => (number.parse::<f64>().ok())
                    .filter(|n| n.is_finite())
                    .map(|value| Value::Float { value, text: None }),
            };
            (value, "a number")
        }
        FieldKind::Date => (date(trimmed), tr("YYYY-MM-DD")),
        FieldKind::Time => (time(trimmed), tr("HH:MM or HH:MM:SS")),
        FieldKind::DateTime => (moment(trimmed), tr("YYYY-MM-DD or YYYY-MM-DD HH:MM:SS")),
        FieldKind::Bool => {
            let value = match trimmed.to_lowercase().as_str() {
                "true" | "yes" | "1" | "-1" => Some(true),
                "false" | "no" | "0" => Some(false),
                _ => None,
            };
            (value.map(Value::Bool), "yes or no")
        }
        _ => (Some(Value::Text(text.to_owned())), ""),
    };
    value.ok_or_else(|| trf!("\"{text}\" should be {hint}", text, hint))
}

/// Whether `value` relates to `wanted` as the operator says. An empty value
/// never does.
fn holds(operator: usize, value: &Value, wanted: &Value, regex: Option<&Regex>) -> bool {
    if value.is_empty() {
        return false;
    }
    let text = || (value.to_text(), wanted.to_text());
    let lower = || {
        (
            value.to_text().to_lowercase(),
            wanted.to_text().to_lowercase(),
        )
    };
    let order = || match (value, wanted) {
        (Value::Text(a), Value::Text(b)) => a.cmp(b),
        (Value::DateTime(a), Value::DateTime(b)) => {
            let seconds = |t: &SystemTime| jiff::Timestamp::try_from(*t).map(|t| t.as_second());
            seconds(a).ok().cmp(&seconds(b).ok())
        }
        _ => value.cmp_for_sort(wanted),
    };
    match operator {
        EQUAL => order().is_eq(),
        NOT_EQUAL => order().is_ne(),
        MORE => order().is_gt(),
        LESS => order().is_lt(),
        MORE_EQUAL => order().is_ge(),
        LESS_EQUAL => order().is_le(),
        CI_EQUAL => lower().0 == lower().1,
        CI_NOT_EQUAL => lower().0 != lower().1,
        CONTAINS => text().0.contains(&text().1),
        NOT_CONTAINS => !text().0.contains(&text().1),
        CI_CONTAINS => lower().0.contains(&lower().1),
        CI_NOT_CONTAINS => !lower().0.contains(&lower().1),
        REGEX => regex.is_some_and(|r| r.is_match(&text().0)),
        NOT_REGEX => regex.is_some_and(|r| !r.is_match(&text().0)),
        _ => false,
    }
}

/// Finds a text that may begin in one part and end in a later one.
struct PartSearch {
    needle: String,
    lower: bool,
    tail: String,
    any: bool,
    found: bool,
}

impl PartSearch {
    fn new(needle: &str, lower: bool) -> Self {
        Self {
            needle: if lower {
                needle.to_lowercase()
            } else {
                needle.to_owned()
            },
            lower,
            tail: String::new(),
            any: false,
            found: false,
        }
    }

    /// Whether to go on.
    fn part(&mut self, text: &str) -> bool {
        self.any = true;
        if self.lower {
            self.tail.push_str(&text.to_lowercase());
        } else {
            self.tail.push_str(text);
        }
        self.found = self.tail.contains(&self.needle);
        let mut keep = self.tail.len().saturating_sub(self.needle.len());
        while !self.tail.is_char_boundary(keep) {
            keep -= 1;
        }
        self.tail.drain(..keep);
        !self.found
    }
}

struct Condition {
    plugin: Arc<Content>,
    field: usize,
    unit: i32,
    kind: FieldKind,
    operator: usize,
    text: String,
    wanted: Value,
    regex: Option<Regex>,
}

impl Condition {
    fn new(condition: &PluginCondition, control: &Control) -> Result<Self, String> {
        let PluginCondition {
            plugin: name,
            field,
            unit,
            compare,
            value,
            ..
        } = condition;
        let plugin = plugin(name).ok_or_else(|| trf!("There is no plugin \"{name}\"", name))?;
        let info = (plugin.info(control)).map_err(|err| trf!("Plugin {name}: {err}", name, err))?;
        let index = (info.field_index(field))
            .ok_or_else(|| trf!("Plugin {name} has no field \"{field}\"", name, field))?;
        let about = &info.fields[index];
        let operator = usize::try_from(*compare)
            .ok()
            .filter(|n| *n < OPERATORS.len())
            .ok_or_else(|| format!("{field}: unknown comparison {compare}"))?;
        if about.kind == FieldKind::FullText {
            if !operators(about.kind).contains(&operator) {
                return Err(format!("{field} can only be searched for text"));
            }
            if value.is_empty() {
                return Err(format!("{field}: no text to look for"));
            }
        }
        // Text comparisons also work with numbers.
        let kind = if operator > LESS_EQUAL {
            FieldKind::Text
        } else {
            about.kind
        };
        let regex = matches!(operator, REGEX | NOT_REGEX)
            .then(|| Regex::new(value))
            .transpose()
            .map_err(|err| format!("{field}: {err}"))?;
        Ok(Self {
            unit: about.unit_index(unit),
            kind: about.kind,
            wanted: wanted(kind, value).map_err(|err| format!("{field}: {err}"))?,
            field: index,
            text: value.clone(),
            plugin,
            operator,
            regex,
        })
    }

    fn check(
        &self,
        path: &Path,
        facts: &FileFacts,
        control: &Control,
    ) -> Result<bool, PluginError> {
        if !self.plugin.fits(facts, control)? {
            return Ok(false);
        }
        if self.kind != FieldKind::FullText {
            let value = (self.plugin.session).value(path, self.field, self.unit, control)?;
            let regex = self.regex.as_ref();
            return Ok(holds(self.operator, &value, &self.wanted, regex));
        }
        let lower = matches!(self.operator, CI_CONTAINS | CI_NOT_CONTAINS);
        let mut search = PartSearch::new(&self.text, lower);
        (self.plugin.session)
            .full_text(path, self.field, control, &mut |part| search.part(part))?;
        let contains = matches!(self.operator, CI_CONTAINS | CONTAINS);
        Ok(search.any && search.found == contains)
    }
}

/// Conditions of a search (upstream `CheckPlugin`,
/// `doublecmd/src/ufindfiles.pas`).
pub struct Conditions {
    list: Vec<Condition>,
    all: bool,
}

impl Conditions {
    /// `all` must hold, or any. Asks the plugins for their fields, so it
    /// blocks. The error is for the user.
    pub fn new(
        conditions: &[PluginCondition],
        all: bool,
        control: &Control,
    ) -> Result<Self, String> {
        let list = conditions.iter().map(|c| Condition::new(c, control));
        Ok(Self {
            list: list.collect::<Result<_, _>>()?,
            all,
        })
    }
}

impl FileCondition for Conditions {
    fn matches(
        &self,
        path: &Path,
        entry: &FileEntry,
        control: &Control,
    ) -> Result<bool, ConditionError> {
        let dir = path.parent().unwrap_or(Path::new("/"));
        let Some((path, facts)) = facts(dir, entry) else {
            return Ok(false);
        };
        for condition in &self.list {
            let holds = condition.check(&path, &facts, control).map_err(|err| {
                let text = trf!("Plugin {}: {err}", condition.plugin.name, err);
                match err {
                    PluginError::SwitchedOff { .. } | PluginError::Load { .. } => {
                        ConditionError::All(text)
                    }
                    _ => ConditionError::File(text),
                }
            })?;
            if holds != self.all {
                return Ok(holds);
            }
        }
        Ok(self.all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(name: &str) -> Job {
        Job {
            index: 0,
            entry: FileEntry {
                name: name.into(),
                kind: EntryKind::File,
                size: 1,
                modified: None,
                accessed: None,
                created: None,
                mode: None,
                uid: None,
                gid: None,
                attributes: None,
            },
            fields: vec![PluginField::new("none", "f", "")],
        }
    }

    #[test]
    fn conditions_compare_by_kind() {
        let check = |kind, operator, value: &Value, text: &str| {
            let regex = Regex::new(text).ok();
            let kind = if operator > LESS_EQUAL {
                FieldKind::Text
            } else {
                kind
            };
            holds(
                operator,
                value,
                &wanted(kind, text).unwrap(),
                regex.as_ref(),
            )
        };
        let seven = Value::Int(7);
        assert!(check(FieldKind::Int, MORE, &seven, "6,5"));
        assert!(check(FieldKind::Int, EQUAL, &seven, " 7 "));
        assert!(!check(FieldKind::Int, LESS, &seven, "7"));
        assert!(check(FieldKind::Int, LESS_EQUAL, &seven, "7"));
        let date = wanted(FieldKind::Date, "2026-03-01").unwrap();
        assert!(check(FieldKind::Date, MORE_EQUAL, &date, "2026-02-28"));
        assert!(!check(FieldKind::Date, EQUAL, &date, "2026-02-28"));
        let moment = match wanted(FieldKind::DateTime, "2026-03-01 10:30").unwrap() {
            Value::DateTime(time) => Value::DateTime(time + Duration::from_millis(5)),
            other => panic!("{other:?}"),
        };
        assert!(check(
            FieldKind::DateTime,
            EQUAL,
            &moment,
            "2026-03-01 10:30:00"
        ));
        assert!(check(FieldKind::DateTime, MORE, &moment, "2026-03-01"));
        assert!(check(FieldKind::Bool, EQUAL, &Value::Bool(true), "True"));

        let text = Value::Text("Björk Live".into());
        assert!(check(FieldKind::Text, CI_EQUAL, &text, "BJÖRK live"));
        assert!(!check(FieldKind::Text, EQUAL, &text, "björk live"));
        assert!(check(FieldKind::Text, CI_CONTAINS, &text, "JÖR"));
        assert!(check(FieldKind::Text, NOT_CONTAINS, &text, "JÖR"));
        assert!(check(FieldKind::Text, REGEX, &text, "^B.+e$"));
        assert!(check(FieldKind::Text, NOT_REGEX, &text, "^L"));
        // Nothing is known, so nothing is different either.
        assert!(!check(FieldKind::Text, NOT_EQUAL, &Value::Empty, "x"));
        assert!(!check(FieldKind::Text, NOT_CONTAINS, &Value::Empty, "x"));

        assert!(wanted(FieldKind::Int, "x").is_err());
        assert!(wanted(FieldKind::Date, "1.2.2026").is_err());
        assert!(wanted(FieldKind::Time, "10:30").is_ok());
        assert!(wanted(FieldKind::Bool, "").is_err());
    }

    #[test]
    fn text_is_found_across_parts() {
        let find = |parts: &[&str], needle: &str, lower| {
            let mut search = PartSearch::new(needle, lower);
            for part in parts {
                if !search.part(part) {
                    break;
                }
            }
            (search.any, search.found)
        };
        assert_eq!(find(&["abc", "de", "f"], "cdef", false), (true, true));
        assert_eq!(find(&["abä", "Öx"], "ÄÖ", true), (true, true));
        assert_eq!(find(&["abä", "Öx"], "ÄÖ", false), (true, false));
        assert_eq!(find(&["aaa", "bbb"], "ba", false), (true, false));
        assert_eq!(find(&[], "x", false), (false, false));
    }

    #[test]
    fn unknown_plugins_are_reported() {
        let condition = PluginCondition {
            plugin: "no such plugin".into(),
            ..PluginCondition::default()
        };
        let result = Conditions::new(&[condition], true, &Control::new());
        assert_eq!(
            result.err().unwrap(),
            "There is no plugin \"no such plugin\""
        );
        // Not a plugin function: as in a column.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "x").unwrap();
        let text = |function| function_text(function, &path, &Control::new()).unwrap();
        assert_eq!(text("DC().GETFILEEXT{}"), "txt");
        assert_eq!(text("Plugin(no such plugin).x{}"), "");
    }

    #[test]
    fn visible_files_come_first_and_none_twice() {
        let mut queue = Queue {
            visible: vec![job("b")].into(),
            rest: vec![job("a"), job("b"), job("c")].into(),
            ..Queue::default()
        };
        let mut next = || queue.next().map(|j| j.entry.name.into_string().unwrap());
        assert_eq!(next().as_deref(), Some("b"));
        assert_eq!(next().as_deref(), Some("a"));
        // `b` is on its way.
        assert_eq!(next().as_deref(), Some("c"));
        assert_eq!(next(), None);
        let loader = Loader::default();
        let id = loader.id();
        assert!(!id.is_over());
        drop(loader);
        assert!(id.is_over());
        // Once they have arrived they can be asked for again, unless they
        // were done for this round.
        queue.busy.clear();
        queue.done.insert("a".into());
        queue.rest = vec![job("a"), job("b")].into();
        assert_eq!(queue.next().unwrap().entry.name, "b");
        assert!(queue.next().is_none());
    }

    #[test]
    fn files_without_a_plugin_get_empty_values() {
        let loader = Loader::default();
        let none = Place::Local("/none".into());
        let receiver = loader.want(&none, vec![job("a"), job("b")], None);
        let got: Vec<_> = futures::executor::block_on_stream(receiver.unwrap())
            .map(|loaded| match loaded {
                Loaded::Values { name, values, .. } => (name, values),
                Loaded::Problem(text) => panic!("{text}"),
            })
            .collect();
        let field = PluginField::new("none", "f", "");
        assert_eq!(
            got,
            ["a", "b"].map(|name| (name.into(), vec![(field, Value::Empty)]))
        );
        // Not asked again before they have arrived.
        let receiver = loader.want(&none, vec![job("a")], None);
        assert_eq!(
            futures::executor::block_on_stream(receiver.unwrap()).count(),
            0
        );
        assert!(loader.want(&none, vec![], None).is_none());
    }

    #[test]
    fn plugins_must_not_open_special_files() {
        let mut special = job("x").entry;
        special.kind = EntryKind::Special;
        assert!(facts(Path::new("/none"), &special).is_none());
        special.kind = EntryKind::Symlink {
            target: "/dev/zero".into(),
            target_is_dir: Some(false),
        };
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/dev/zero", dir.path().join("x")).unwrap();
        assert!(facts(dir.path(), &special).is_none());
    }
}
