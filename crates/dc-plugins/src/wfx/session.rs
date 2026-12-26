// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The lasting helper of one plugin, shared by panels and operations, which
//! take turns: one call each, in the order they asked (ADR-000070).

use std::{
    fmt, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use dc_core::Control;

use crate::{
    helper::{Caller, Helper, Log, Waiter},
    plugin::PluginError,
    prompts::{self, NoPrompts, PluginPrompts},
    turns::{self, Turns, lock},
    wdx::{Value, WdxInfo},
    wfx::{
        abi::*,
        entry::{Remote, plugin_path, wire_dir, wire_path},
        passwords::{self, PluginPasswords},
        plugin::WfxPlugin,
        wire::{RawIcon, WfxCall, WfxInfo, WfxReply},
    },
    wire::{Answer, Ask, FromHelper, Step, ToHelper},
};

/// How long a plugin may take over the end of an operation nobody waits for.
const END_LIMIT: Duration = Duration::from_secs(10);

/// What a log message of a plugin is about (`MSGTYPE_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogKind {
    /// Connected; a plugin that logs this can be disconnected.
    Connect,
    /// Disconnected.
    Disconnect,
    /// Not so important.
    Details,
    /// A transfer is complete.
    TransferComplete,
    /// An important error.
    Error,
    /// Another operation is complete.
    OperationComplete,
    /// A type that is not in the SDK, or not used any more.
    Other(i32),
}

impl From<i32> for LogKind {
    fn from(kind: i32) -> Self {
        match kind {
            MSGTYPE_CONNECT => Self::Connect,
            MSGTYPE_DISCONNECT => Self::Disconnect,
            MSGTYPE_DETAILS => Self::Details,
            MSGTYPE_TRANSFERCOMPLETE => Self::TransferComplete,
            MSGTYPE_IMPORTANTERROR => Self::Error,
            MSGTYPE_OPERATIONCOMPLETE => Self::OperationComplete,
            other => Self::Other(other),
        }
    }
}

/// Gets the log messages of a plugin, on a thread of its own. It must not
/// block: the plugin's answers come after its messages.
pub type LogSink = Arc<dyn Fn(LogKind, &str) + Send + Sync>;

/// What came of [`WfxSession::execute`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Executed {
    /// The plugin did it.
    Done,
    /// It could not; with its reason if it gave one.
    Failed(Option<String>),
    /// The app shall download the file and open it.
    OpenYourself,
    /// The app shall go to this directory of the plugin.
    GoTo(PathBuf),
}

/// The icon of an entry ([`WfxSession::icon`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Icon {
    /// The plugin has none: the usual one.
    Default,
    /// The plugin needs more time: the usual one, and ask again later.
    Delayed,
    /// A picture.
    Picture {
        /// The plugin's name for it, the same for all entries that share it;
        /// `None` if it gave none.
        name: Option<String>,
        /// A PNG or ICO file as the plugin gave it, not checked.
        data: Vec<u8>,
    },
    /// A picture in this local file; the path is absolute.
    File(PathBuf),
}

/// A plugin in use. Clones share the helper process, which starts with the
/// first call, and again after it crashed or was ended. All calls block.
#[derive(Clone)]
pub struct WfxSession {
    shared: Arc<Shared>,
    prompts: Arc<dyn PluginPrompts>,
}

struct Shared {
    plugin: WfxPlugin,
    passwords: Mutex<Option<Arc<dyn PluginPasswords>>>,
    log: Arc<Mutex<Option<LogSink>>>,
    turns: Turns<Own>,
}

#[derive(Default)]
struct Own {
    /// `FsStatusInfo` ends that could not be sent at once.
    ends: Vec<End>,
    /// What the plugin offers, once it was loaded.
    info: Option<WfxInfo>,
    /// The running helper has other content fields than `info` says.
    other_fields: bool,
}

impl Own {
    /// A new helper says `info`. Callers know the content fields by their
    /// index, so the first ones count.
    fn learn(&mut self, mut info: WfxInfo) {
        if let Some(known) = &self.info {
            let fields = |content: &Option<WdxInfo>| content.as_ref().map(|c| c.fields.clone());
            self.other_fields = fields(&known.content) != fields(&info.content);
            info.content = known.content.clone();
        }
        self.info = Some(info);
    }
}

/// The end of an operation that a helper was told of.
struct End {
    generation: u64,
    path: PathBuf,
    operation: i32,
}

/// An operation as a plugin sees it, between two `FsStatusInfo`. It starts
/// with its first call.
pub(crate) struct Scope {
    path: PathBuf,
    operation: i32,
    /// The helper that knows of it.
    started: Option<u64>,
    epoch: u64,
}

/// Puts a session's way to answer passwords, and to stop, around a caller.
struct TurnCaller<'a> {
    inner: &'a mut dyn Caller,
    stop: &'a AtomicBool,
    passwords: Option<Arc<dyn PluginPasswords>>,
}

impl Caller for TurnCaller<'_> {
    fn cancelled(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.inner.cancelled()
    }

    fn progress(&mut self, step: Step) -> bool {
        self.inner.progress(step)
    }

    fn ask(&mut self, ask: Ask) -> Answer {
        match ask {
            Ask::Password(request) => {
                let start = Instant::now();
                let passwords = self.passwords.as_deref();
                let outcome = passwords::answer(passwords, &request, &self.inner.control());
                self.inner.waited(start.elapsed());
                Answer::Password(outcome)
            }
            ask => self.inner.ask(ask),
        }
    }

    fn patience(&self) -> Duration {
        if self.stop.load(Ordering::Relaxed) {
            return Duration::ZERO;
        }
        self.inner.patience()
    }

    fn control(&self) -> Control {
        self.inner.control()
    }
}

/// A caller outside an operation.
struct User<'a> {
    plugin: String,
    prompts: &'a dyn PluginPrompts,
    control: &'a Control,
}

impl Caller for User<'_> {
    fn cancelled(&self) -> bool {
        self.control.is_cancelled()
    }

    fn ask(&mut self, ask: Ask) -> Answer {
        prompts::answer(self.prompts, &self.plugin, ask, self.control)
    }

    fn control(&self) -> Control {
        self.control.clone()
    }
}

/// A user's call that may only take so long. The time starts with its turn,
/// and stands still while a question of the plugin is open.
struct Limited<'a> {
    user: User<'a>,
    limit: Duration,
    start: Option<Instant>,
}

impl Caller for Limited<'_> {
    fn cancelled(&self) -> bool {
        self.user.cancelled() || self.start.is_some_and(|start| start.elapsed() > self.limit)
    }

    fn ask(&mut self, ask: Ask) -> Answer {
        let start = Instant::now();
        let answer = self.user.ask(ask);
        self.waited(start.elapsed());
        answer
    }

    fn waited(&mut self, time: Duration) {
        self.limit = self.limit.saturating_add(time);
    }

    /// Whoever asked may have left the folder: no reason to end the helper
    /// and its connections before the time is up.
    fn patience(&self) -> Duration {
        self.start.map_or(Duration::ZERO, |start| {
            self.limit.saturating_sub(start.elapsed())
        })
    }

    fn control(&self) -> Control {
        self.user.control()
    }
}

impl Shared {
    fn caller<'a>(&self, inner: &'a mut dyn Caller, stop: &'a AtomicBool) -> TurnCaller<'a> {
        TurnCaller {
            inner,
            stop,
            passwords: lock(&self.passwords).clone(),
        }
    }
}

/// The right to use the helper; passed on when dropped.
struct Turn<'a> {
    shared: &'a Shared,
    turn: turns::Turn<'a, Own>,
}

impl Shared {
    /// Waits for a turn. `epoch` is that of the operation it is for: none
    /// after a shutdown.
    fn turn(&self, caller: &dyn Caller, epoch: Option<u64>) -> Result<Turn<'_>, PluginError> {
        let turn = self.turns.turn(&|| caller.cancelled(), epoch)?;
        Ok(self.wrap(turn))
    }

    fn wrap<'a>(&'a self, turn: turns::Turn<'a, Own>) -> Turn<'a> {
        Turn { shared: self, turn }
    }
}

impl Turn<'_> {
    /// Starts a helper if there is none.
    fn start(&mut self, caller: &mut dyn Caller) -> Result<(), PluginError> {
        let stop = self.turn.stop.clone();
        self.helper(&mut self.shared.caller(caller, &stop))
            .map(|_| ())
    }

    /// The helper, a new one if there is none.
    fn helper(&mut self, caller: &mut dyn Caller) -> Result<&mut Helper, PluginError> {
        if !self.turn.is_ready() {
            let sink = self.shared.log.clone();
            let log: Log = Box::new(move |kind, text| {
                let sink = lock(&sink).clone();
                if let Some(sink) = sink {
                    sink(kind.into(), &text);
                }
            });
            let passwords = lock(&self.shared.passwords).clone();
            let plugin = &self.shared.plugin;
            let (helper, info) = plugin.load(true, passwords.is_some(), Some(log), caller)?;
            self.turn.install(helper, |own| own.learn(info));
        }
        let Some(helper) = &mut self.turn.helper else {
            unreachable!("just started");
        };
        Ok(helper)
    }

    /// Makes a call, with the last error message the plugin logged during
    /// it. `part` gets the entries of a listing.
    fn call(
        &mut self,
        call: WfxCall,
        caller: &mut dyn Caller,
        part: &mut dyn FnMut(FromHelper),
    ) -> Result<(WfxReply, Option<String>), PluginError> {
        let stop = self.turn.stop.clone();
        let caller = &mut self.shared.caller(caller, &stop);
        let helper = self.helper(caller)?;
        let reply = helper.call_with(ToHelper::Wfx(call), caller, part)?;
        match reply {
            // A cancelled call may look like a success or a failure.
            FromHelper::Wfx { .. } if caller.cancelled() => Err(PluginError::Cancelled),
            FromHelper::Wfx { reply, error } => Ok((reply, error)),
            other => Err(helper.unexpected(&other)),
        }
    }

    /// Tells the plugin of operations that ended meanwhile.
    fn send_ends(&mut self) {
        loop {
            let ends = std::mem::take(&mut self.shared.turns.state().own.ends);
            if ends.is_empty() {
                return;
            }
            for end in ends {
                if self.turn.helper.as_ref().is_none_or(Helper::is_gone)
                    || end.generation != self.turn.generation
                {
                    continue;
                }
                let start = Instant::now();
                let late = || start.elapsed() > END_LIMIT;
                let result = self.call(
                    status(&end.path, true, end.operation),
                    &mut Waiter(&late),
                    &mut |_| {},
                );
                if let Err(err) = result {
                    tracing::debug!("the end of an operation: {err}");
                }
            }
        }
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.send_ends();
    }
}

fn status(path: &Path, end: bool, operation: i32) -> WfxCall {
    WfxCall::Status {
        path: wire_dir(path),
        end,
        operation,
    }
}

impl fmt::Debug for WfxSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WfxSession")
            .field("plugin", &self.shared.plugin)
            .field("running", &self.is_running())
            .finish_non_exhaustive()
    }
}

impl WfxSession {
    /// For `plugin`; starts nothing yet. There should be one per plugin, as
    /// each has a helper of its own.
    pub fn new(plugin: WfxPlugin) -> Self {
        Self {
            shared: Arc::new(Shared {
                plugin,
                passwords: Mutex::default(),
                log: Arc::default(),
                turns: Turns::default(),
            }),
            prompts: Arc::new(NoPrompts),
        }
    }

    /// Who answers the plugin's questions during calls through this handle
    /// and its clones; default: nobody. Other handles of the session keep
    /// theirs.
    pub fn with_prompts(mut self, prompts: Arc<dyn PluginPrompts>) -> Self {
        self.prompts = prompts;
        self
    }

    /// Where the plugin's passwords are kept; default: nowhere. For all
    /// handles; to be set before the first call, as the plugin is told once
    /// whether there is a place.
    pub fn set_passwords(&self, passwords: Arc<dyn PluginPasswords>) {
        *lock(&self.shared.passwords) = Some(passwords);
    }

    /// Who gets the plugin's log messages, for all handles.
    pub fn set_log(&self, log: LogSink) {
        *lock(&self.shared.log) = Some(log);
    }

    /// The plugin.
    pub fn plugin(&self) -> &WfxPlugin {
        &self.shared.plugin
    }

    /// Whether there is a helper process. Does not block.
    pub fn is_running(&self) -> bool {
        self.shared.turns.is_running()
    }

    /// What the plugin offers, if it was used already. Does not block.
    pub fn known_info(&self) -> Option<WfxInfo> {
        self.shared.turns.state().own.info.clone()
    }

    /// What the plugin offers; starts it if it was not used yet.
    pub fn info(&self, control: &Control) -> Result<WfxInfo, PluginError> {
        self.info_for(&mut self.user(control), None)
    }

    pub(crate) fn info_for(
        &self,
        caller: &mut dyn Caller,
        scope: Option<&Scope>,
    ) -> Result<WfxInfo, PluginError> {
        if let Some(info) = self.known_info() {
            return Ok(info);
        }
        let mut turn = self.shared.turn(caller, scope.map(|scope| scope.epoch))?;
        turn.start(caller)?;
        drop(turn);
        Ok(self.known_info().unwrap_or_default())
    }

    fn user<'a>(&'a self, control: &'a Control) -> User<'a> {
        User {
            plugin: self.plugin().name(),
            prompts: &*self.prompts,
            control,
        }
    }

    pub(crate) fn prompts(&self) -> &dyn PluginPrompts {
        &*self.prompts
    }

    /// An operation (`FS_STATUS_OP_*`) in `path`.
    pub(crate) fn scope(&self, path: &Path, operation: i32) -> Scope {
        Scope {
            path: path.to_owned(),
            operation,
            started: None,
            epoch: self.shared.turns.state().epoch,
        }
    }

    /// Makes one call in a turn of its own.
    pub(crate) fn call(
        &self,
        call: WfxCall,
        caller: &mut dyn Caller,
        scope: Option<&mut Scope>,
    ) -> Result<(WfxReply, Option<String>), PluginError> {
        self.call_with(call, caller, scope, &mut |_| {})
    }

    fn call_with(
        &self,
        call: WfxCall,
        caller: &mut dyn Caller,
        scope: Option<&mut Scope>,
        part: &mut dyn FnMut(FromHelper),
    ) -> Result<(WfxReply, Option<String>), PluginError> {
        let mut turn = self
            .shared
            .turn(caller, scope.as_ref().map(|scope| scope.epoch))?;
        if let Some(scope) = scope {
            // Has its number only once it runs.
            turn.start(caller)?;
            if scope.started != Some(turn.turn.generation) {
                // Also if it fails: the plugin may have seen it.
                scope.started = Some(turn.turn.generation);
                turn.call(
                    status(&scope.path, false, scope.operation),
                    caller,
                    &mut |_| {},
                )?;
            }
        }
        turn.call(call, caller, part)
    }

    /// The operation is over. Does not wait for anything once the caller is
    /// cancelled, except for a plugin that is idle to take note.
    pub(crate) fn end(&self, scope: Scope, caller: &mut dyn Caller) {
        let Some(generation) = scope.started else {
            return;
        };
        if !caller.cancelled()
            && let Ok(mut turn) = self.shared.turn(caller, Some(scope.epoch))
        {
            if turn.turn.generation == generation
                && turn.turn.helper.as_ref().is_some_and(|h| !h.is_gone())
            {
                let end = status(&scope.path, true, scope.operation);
                if let Err(err) = turn.call(end, caller, &mut |_| {}) {
                    tracing::debug!("the end of an operation: {err}");
                }
            }
            return;
        }
        let mut state = self.shared.turns.state();
        state.own.ends.push(End {
            generation,
            path: scope.path,
            operation: scope.operation,
        });
        // Otherwise whoever has the turn does it.
        let turn = self.shared.turns.turn_if_idle(state);
        drop(turn.map(|turn| self.shared.wrap(turn)));
    }

    /// The entries of `path`, and how many were left out because of their
    /// names. With `status` the plugin is told that this is a listing.
    pub(crate) fn list(
        &self,
        path: &Path,
        status: bool,
        caller: &mut dyn Caller,
        scope: Option<&mut Scope>,
    ) -> Result<Listed, PluginError> {
        let mut listed = Listed::default();
        let call = WfxCall::List {
            path: wire_path(path),
            status: status.then(|| wire_dir(path)),
        };
        let (reply, error) = self.call_with(call, caller, scope, &mut |part| {
            if let FromHelper::Found(batch) = part {
                for found in batch {
                    match Remote::new(found) {
                        Some(remote) => listed.entries.push(remote),
                        None => listed.dropped += 1,
                    }
                }
            }
        })?;
        match reply {
            WfxReply::Listed { broken: true, .. } => {
                Err(self.failed(error, "the folder cannot be read"))
            }
            WfxReply::Listed { found, .. } => {
                listed.found = found;
                if listed.dropped > 0 {
                    tracing::warn!(
                        plugin = self.plugin().name(),
                        "{} entries with unusable names",
                        listed.dropped
                    );
                }
                Ok(listed)
            }
            _ => Err(self.unexpected()),
        }
    }

    /// [`Self::list`] for a panel.
    pub(crate) fn list_for_user(
        &self,
        path: &Path,
        control: &Control,
    ) -> Result<Listed, PluginError> {
        self.list(path, true, &mut self.user(control), None)
    }

    /// The plugin could not do something: because of the `error` it logged.
    pub(crate) fn failed(&self, error: Option<String>, otherwise: &str) -> PluginError {
        self.failure(error, otherwise, io::ErrorKind::Other)
    }

    pub(crate) fn failure(
        &self,
        error: Option<String>,
        otherwise: &str,
        kind: io::ErrorKind,
    ) -> PluginError {
        PluginError::Failed {
            plugin: self.plugin().name(),
            message: error.map_or_else(|| otherwise.to_owned(), |error| error.trim().to_owned()),
            kind,
        }
    }

    /// The plugin does not have a function.
    pub(crate) fn missing(&self, what: &str) -> PluginError {
        let message = format!("the plugin cannot {what}");
        self.failure(None, &message, io::ErrorKind::Unsupported)
    }

    pub(crate) fn unexpected(&self) -> PluginError {
        self.failed(None, "unexpected reply of the plugin helper")
    }

    /// The result of a function that only says whether it worked.
    pub(crate) fn done(
        &self,
        (reply, error): (WfxReply, Option<String>),
        what: &str,
    ) -> Result<(), PluginError> {
        match reply {
            WfxReply::Done(true) => Ok(()),
            WfxReply::Done(false) => {
                Err(self.failed(error, &format!("the plugin could not {what}")))
            }
            WfxReply::Missing => Err(self.missing(what)),
            _ => Err(self.unexpected()),
        }
    }

    /// Has the plugin open, run or show something (`FsExecuteFile`): `verb`
    /// is `open`, `properties`, `chmod …` or `quote …`, the last with a
    /// directory as `path`.
    pub fn execute(
        &self,
        path: &Path,
        verb: &str,
        control: &Control,
    ) -> Result<Executed, PluginError> {
        let path = super::entry::normalize(path);
        let quote = verb.starts_with("quote ");
        let dir = if quote {
            &path
        } else {
            path.parent().unwrap_or(&path)
        };
        let call = WfxCall::Execute {
            path: if quote {
                wire_dir(&path)
            } else {
                wire_path(&path)
            },
            verb: verb.to_owned(),
            dir: wire_dir(dir),
        };
        let (reply, error) = self.call(call, &mut self.user(control), None)?;
        Ok(match reply {
            WfxReply::Executed { code, path } => match code {
                FS_EXEC_OK => Executed::Done,
                FS_EXEC_YOURSELF => Executed::OpenYourself,
                FS_EXEC_SYMLINK => Executed::GoTo(plugin_path(path)),
                _ => Executed::Failed(error),
            },
            WfxReply::Missing if verb == "open" => Executed::OpenYourself,
            WfxReply::Missing => return Err(self.missing("do this")),
            _ => return Err(self.unexpected()),
        })
    }

    /// The local file behind `path` (`FsGetLocalName`), if there is one.
    pub fn local_name(
        &self,
        path: &Path,
        control: &Control,
    ) -> Result<Option<PathBuf>, PluginError> {
        if self.known_info().is_some_and(|info| !info.local_names) {
            return Ok(None);
        }
        let call = WfxCall::LocalName {
            path: wire_path(&super::entry::normalize(path)),
        };
        match self.call(call, &mut self.user(control), None)?.0 {
            WfxReply::LocalName(name) => Ok(name
                .map(|name| name.into_path())
                .filter(|path| path.is_absolute())),
            WfxReply::Missing => Ok(None),
            _ => Err(self.unexpected()),
        }
    }

    /// Makes a call that may take `limit` once it is its turn. `call` is
    /// asked for it when the plugin runs. If the plugin does not stop in
    /// time its helper ends, and that is [`PluginError::Cancelled`] too.
    fn call_limited(
        &self,
        limit: Duration,
        control: &Control,
        call: impl FnOnce() -> Result<WfxCall, PluginError>,
    ) -> Result<WfxReply, PluginError> {
        let caller = &mut Limited {
            user: self.user(control),
            limit,
            start: None,
        };
        let mut turn = self.shared.turn(caller, None)?;
        caller.start = Some(Instant::now());
        let result = turn.start(caller).and_then(|()| {
            let call = call()?;
            // Nothing has to be stopped yet, so nothing can hang.
            if caller.cancelled() {
                return Err(PluginError::Cancelled);
            }
            turn.call(call, caller, &mut |_| {})
        });
        match result {
            Ok((WfxReply::Cancelled, _)) | Err(PluginError::Hung { .. }) => {
                Err(PluginError::Cancelled)
            }
            result => result.map(|(reply, _)| reply),
        }
    }

    /// The values of content fields (their index in [`WfxInfo::content`] and
    /// a unit of [`WdxField::unit_index`]) for `path` in the plugin: as many,
    /// in the same order. Whatever keeps the plugin from giving one makes it
    /// [`Value::Empty`]; an error is a problem with the plugin.
    ///
    /// The plugin may take `limit` for all of them, from the moment it is
    /// their turn, so not while a transfer runs. After that they are
    /// [`PluginError::Cancelled`]. Cancelled earlier, the plugin is told to
    /// stop, but its helper only ends if it has not when the time is up.
    ///
    /// [`WdxField::unit_index`]: crate::wdx::WdxField::unit_index
    pub fn values(
        &self,
        path: &Path,
        fields: &[(usize, i32)],
        limit: Duration,
        control: &Control,
    ) -> Result<Vec<Value>, PluginError> {
        if fields.is_empty() {
            return Ok(Vec::new());
        }
        let reply = self.call_limited(limit, control, || {
            let state = self.shared.turns.state();
            let Some(content) = state.own.info.as_ref().and_then(|i| i.content.as_ref()) else {
                return Err(self.missing("give values"));
            };
            if state.own.other_fields {
                return Err(PluginError::Load {
                    plugin: self.plugin().name(),
                    reason: "it has other fields than before".into(),
                });
            }
            let wrong = |message| self.failure(None, message, io::ErrorKind::InvalidInput);
            let fields = fields
                .iter()
                .map(|&(field, unit)| Ok((content.check(field, unit).map_err(wrong)?, unit)))
                .collect::<Result<_, PluginError>>()?;
            let path = wire_path(&super::entry::normalize(path));
            Ok(WfxCall::Values { path, fields })
        })?;
        match reply {
            WfxReply::Values(values) if values.len() == fields.len() => {
                Ok(values.into_iter().map(Value::from).collect())
            }
            _ => Err(self.unexpected()),
        }
    }

    /// The plugin's icon for `path` (`FsExtractCustomIcon`), best of `size`
    /// pixels; it may have any other. `limit` is that of [`Self::values`].
    pub fn icon(
        &self,
        path: &Path,
        is_dir: bool,
        size: u32,
        limit: Duration,
        control: &Control,
    ) -> Result<Icon, PluginError> {
        if self.known_info().is_some_and(|info| !info.icons) {
            return Ok(Icon::Default);
        }
        let path = super::entry::normalize(path);
        let path = if is_dir {
            wire_dir(&path)
        } else {
            wire_path(&path)
        };
        match self.call_limited(limit, control, || Ok(WfxCall::Icon { path, size }))? {
            WfxReply::Icon(icon) => Ok(match icon {
                RawIcon::Default => Icon::Default,
                RawIcon::Delayed => Icon::Delayed,
                RawIcon::Picture { name, data } => Icon::Picture {
                    name: name.map(|name| name.display()),
                    data: data.0,
                },
                RawIcon::File(path) => Icon::File(path.into_path()),
            }),
            WfxReply::Missing => Ok(Icon::Default),
            _ => Err(self.unexpected()),
        }
    }

    /// Ends the connection that `path` belongs to (`FsDisconnect`) and then
    /// the helper. Waits for its turn. Nothing to do if there is no helper.
    pub fn disconnect(&self, path: &Path, control: &Control) -> Result<(), PluginError> {
        let caller = &mut self.user(control);
        let mut turn = self.shared.turn(caller, None)?;
        if turn.turn.helper.as_ref().is_none_or(Helper::is_gone) {
            return Ok(());
        }
        let call = WfxCall::Disconnect {
            path: wire_path(&super::entry::normalize(path)),
        };
        let result = turn.call(call, caller, &mut |_| {});
        self.shared.turns.state().epoch += 1;
        turn.turn.stop.store(true, Ordering::Relaxed);
        result.map(|_| ())
    }

    /// Ends the helper. A running call and the waiting ones are cancelled,
    /// and so is the rest of operations that were started before; later
    /// calls start a new helper. Waits for the helper to end, but not for a
    /// question that is still open: cancel operations first.
    pub fn shutdown(&self) {
        let limit = 2 * self.plugin().grace() + Duration::from_secs(1);
        let turn = self.shared.turns.shutdown(limit);
        drop(turn.map(|turn| self.shared.wrap(turn)));
    }
}

/// A listing.
#[derive(Debug, Default)]
pub(crate) struct Listed {
    pub entries: Vec<Remote>,
    /// Entries left out because of their names.
    pub dropped: usize,
    /// The plugin knows the folder. Otherwise it is empty or not there.
    pub found: bool,
}
