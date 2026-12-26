// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The lasting helper of one content plugin, which columns, searches and
//! renaming share: one call each, in the order they asked (ADR-000071).

use std::{
    fmt, io,
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use dc_core::Control;

use crate::{
    helper::{Caller, Waiter},
    plugin::PluginError,
    turns::{self, Turns},
    wdx::{
        plugin::WdxPlugin,
        value::Value,
        wire::{FieldKind, WdxCall, WdxInfo, WdxReply},
    },
    wire::{FromHelper, RawText, ToHelper},
};

/// After so many failures in a row a plugin is switched off.
const MAX_FAILURES: u32 = 3;
/// How long a plugin may take to close the file of a full text.
const CLOSE_LIMIT: Duration = Duration::from_secs(1);

/// A content plugin in use. Clones share the helper process, which starts
/// with the first call, and again after it crashed or was ended. All calls
/// block: not for the UI thread.
///
/// A plugin that crashes, or cannot be started, three times in a row is
/// switched off: from then on calls fail with [`PluginError::SwitchedOff`]
/// and start nothing. A new session tries again. Being ended because it did
/// not stop after a cancel does not count.
#[derive(Clone)]
pub struct WdxSession {
    shared: Arc<Shared>,
}

struct Shared {
    plugin: WdxPlugin,
    turns: Turns<Own>,
}

#[derive(Default)]
struct Own {
    /// Once it was loaded; the same for as long as the session lives.
    info: Option<Arc<WdxInfo>>,
    /// Failures since it last gave an answer.
    failures: u32,
    /// The last one.
    failure: String,
}

/// The helper with the plugin loaded, for one caller.
struct Turn<'a> {
    shared: &'a Shared,
    turn: turns::Turn<'a, Own>,
    info: Arc<WdxInfo>,
    /// The plugin answered a question about a file.
    answered: bool,
    /// What went wrong after the caller had all it wanted.
    failure: Option<PluginError>,
}

impl Turn<'_> {
    fn call(&mut self, call: WdxCall, caller: &mut dyn Caller) -> Result<WdxReply, PluginError> {
        // Between two calls nothing has to be stopped, so nothing can hang.
        if caller.cancelled() {
            return Err(PluginError::Cancelled);
        }
        let Some(helper) = self.turn.helper.as_mut() else {
            unreachable!("there is one for the whole turn");
        };
        match helper.call(ToHelper::Wdx(call), caller)? {
            // The plugin may have been told to stop, and the value be wrong.
            FromHelper::Wdx(_) if caller.cancelled() => Err(PluginError::Cancelled),
            FromHelper::Wdx(WdxReply::Cancelled) => Err(PluginError::Cancelled),
            FromHelper::Wdx(reply) => {
                self.answered = true;
                Ok(reply)
            }
            other => Err(helper.unexpected(&other)),
        }
    }

    fn unexpected(&mut self, reply: WdxReply) -> PluginError {
        match self.turn.helper.as_mut() {
            Some(helper) => helper.unexpected(&FromHelper::Wdx(reply)),
            None => unreachable!("it just replied"),
        }
    }

    /// The index of `field` for the plugin, if it can be asked for it.
    fn check(&self, field: usize, unit: i32, full_text: bool) -> Result<i32, PluginError> {
        let wrong = |message: &str| PluginError::Failed {
            plugin: self.shared.plugin.name(),
            message: message.into(),
            kind: io::ErrorKind::InvalidInput,
        };
        let index = self.info.check(field, unit).map_err(wrong)?;
        if full_text && self.info.fields[field].kind != FieldKind::FullText {
            return Err(wrong("the field is not a full text"));
        }
        Ok(index)
    }

    /// The caller has enough of a full text. Takes no longer than the
    /// plugin needs to close a file, or else costs the helper.
    fn close_text(&mut self) {
        if !self.turn.is_ready() {
            return;
        }
        let start = Instant::now();
        let late = || start.elapsed() > CLOSE_LIMIT;
        if let Err(err) = self.call(WdxCall::CloseText, &mut Waiter(&late)) {
            tracing::debug!("the end of a full text: {err}");
            self.failure = Some(err);
        }
    }

    /// Starts the plugin if it does not run.
    fn load(&mut self, caller: &mut dyn Caller) -> Result<(), PluginError> {
        let known = self.shared.turns.state().own.info.clone();
        if self.turn.is_ready()
            && let Some(info) = known
        {
            self.info = info;
            return Ok(());
        }
        let plugin = &self.shared.plugin;
        let (helper, info) = plugin.load(caller)?;
        // Callers know the fields by their index.
        if known.as_ref().is_some_and(|k| k.fields != info.fields) {
            return Err(PluginError::Load {
                plugin: plugin.name(),
                reason: "it has other fields than before".into(),
            });
        }
        self.info = known.unwrap_or_else(|| Arc::new(info));
        let info = self.info.clone();
        self.turn.install(helper, |own| own.info = Some(info));
        Ok(())
    }

    /// Counts failures in a row. Before the turn ends: the next one must
    /// know.
    fn count(&mut self, failure: Option<&PluginError>) {
        let failure = failure.or(self.failure.as_ref());
        let own = &mut self.shared.turns.state().own;
        match failure {
            Some(
                err @ (PluginError::Crashed { .. }
                | PluginError::Start { .. }
                | PluginError::Load { .. }
                | PluginError::Io(_)),
            ) => {
                own.failures += 1;
                own.failure = err.to_string();
                if own.failures == MAX_FAILURES {
                    let plugin = self.shared.plugin.name();
                    tracing::warn!(plugin, "switched off after {MAX_FAILURES} failures");
                }
            }
            None if self.answered => own.failures = 0,
            _ => {}
        }
    }
}

impl Shared {
    /// Runs `work` in a turn of its own, with the plugin loaded.
    fn run<R>(
        &self,
        control: &Control,
        work: impl FnOnce(&mut Turn<'_>, &mut dyn Caller) -> Result<R, PluginError>,
    ) -> Result<R, PluginError> {
        let turn = self.turns.turn(&|| control.is_cancelled(), None)?;
        {
            let state = self.turns.state();
            if state.own.failures >= MAX_FAILURES {
                return Err(PluginError::SwitchedOff {
                    plugin: self.plugin.name(),
                    failure: state.own.failure.clone(),
                });
            }
        }
        let stop = turn.stop.clone();
        let cancelled = || stop.load(Ordering::Relaxed) || control.is_cancelled();
        let caller = &mut Waiter(&cancelled);
        let mut turn = Turn {
            shared: self,
            turn,
            info: Arc::default(),
            answered: false,
            failure: None,
        };
        let result = turn.load(caller).and_then(|()| work(&mut turn, caller));
        turn.count(result.as_ref().err());
        result
    }
}

impl fmt::Debug for WdxSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WdxSession")
            .field("plugin", &self.shared.plugin)
            .field("running", &self.is_running())
            .finish_non_exhaustive()
    }
}

impl WdxSession {
    /// For `plugin`; starts nothing yet. There should be one per plugin, as
    /// each has a helper of its own.
    pub fn new(plugin: WdxPlugin) -> Self {
        Self {
            shared: Arc::new(Shared {
                plugin,
                turns: Turns::default(),
            }),
        }
    }

    /// The plugin.
    pub fn plugin(&self) -> &WdxPlugin {
        &self.shared.plugin
    }

    /// Whether there is a helper process. Does not block.
    pub fn is_running(&self) -> bool {
        self.shared.turns.is_running()
    }

    /// What the plugin offers, if it was used already. Does not block.
    pub fn known_info(&self) -> Option<Arc<WdxInfo>> {
        self.shared.turns.state().own.info.clone()
    }

    /// What the plugin offers; starts it if it was not used yet.
    pub fn info(&self, control: &Control) -> Result<Arc<WdxInfo>, PluginError> {
        match self.known_info() {
            Some(info) => Ok(info),
            None => self.shared.run(control, |turn, _| Ok(turn.info.clone())),
        }
    }

    /// The value of a field (its index in [`WdxInfo::fields`]) for the local
    /// file `path`, in a unit of [`WdxField::unit_index`]. Whatever keeps
    /// the plugin from giving one, such as a file it cannot read, makes it
    /// [`Value::Empty`], as upstream; an error is a problem with the plugin.
    ///
    /// [`WdxField::unit_index`]: crate::wdx::WdxField::unit_index
    pub fn value(
        &self,
        path: &Path,
        field: usize,
        unit: i32,
        control: &Control,
    ) -> Result<Value, PluginError> {
        let values = self.values(path, &[(field, unit)], control)?;
        Ok(values.into_iter().next().unwrap_or_default())
    }

    /// [`Self::value`] for several fields and units of one file, in one go:
    /// as many values, in the same order.
    pub fn values(
        &self,
        path: &Path,
        fields: &[(usize, i32)],
        control: &Control,
    ) -> Result<Vec<Value>, PluginError> {
        if fields.is_empty() {
            return Ok(Vec::new());
        }
        let path = RawText::from_path(&std::path::absolute(path)?);
        self.shared.run(control, |turn, caller| {
            let fields = fields
                .iter()
                .map(|&(field, unit)| Ok((turn.check(field, unit, false)?, unit)))
                .collect::<Result<Vec<_>, PluginError>>()?;
            let count = fields.len();
            match turn.call(WdxCall::Values { path, fields }, caller)? {
                WdxReply::Values(values) if values.len() == count => {
                    Ok(values.into_iter().map(Value::from).collect())
                }
                other => Err(turn.unexpected(other)),
            }
        })
    }

    /// Reads a [`FieldKind::FullText`] of the local file `path`, giving it
    /// to `part` piece by piece until it ends or `part` returns `false`.
    /// Pieces are never empty and end between characters, but anywhere in
    /// words. A file without text gives none.
    ///
    /// Nobody else can use the plugin meanwhile, so `part` should be quick
    /// and must not call this session.
    pub fn full_text(
        &self,
        path: &Path,
        field: usize,
        control: &Control,
        part: &mut dyn FnMut(&str) -> bool,
    ) -> Result<(), PluginError> {
        let path = RawText::from_path(&std::path::absolute(path)?);
        self.shared.run(control, |turn, caller| {
            let field = turn.check(field, 0, true)?;
            let mut call = WdxCall::Text { path, field };
            loop {
                match turn.call(call, caller) {
                    Ok(WdxReply::Text { text, last }) => {
                        let more = text.is_empty() || part(&text);
                        if last {
                            return Ok(());
                        }
                        if !more {
                            turn.close_text();
                            return Ok(());
                        }
                    }
                    Ok(other) => return Err(turn.unexpected(other)),
                    Err(err) => {
                        if matches!(err, PluginError::Cancelled) {
                            turn.close_text();
                        }
                        return Err(err);
                    }
                }
                call = WdxCall::MoreText;
            }
        })
    }

    /// Ends the helper. The running call and the waiting ones are cancelled;
    /// later calls start a new helper. Waits for the helper to end.
    pub fn shutdown(&self) {
        let limit = 2 * self.plugin().grace() + CLOSE_LIMIT + Duration::from_secs(1);
        drop(self.shared.turns.shutdown(limit));
    }
}
