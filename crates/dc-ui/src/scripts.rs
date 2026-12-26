// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Lua scripts as commands (`cm_ExecuteScript`, ADR-000112; upstream
//! `TMainCommands.cm_ExecuteScript`, `doublecmd/src/umaincommands.pas`).
//!
//! A script is an operation, so it can be cancelled and never holds up the
//! window. What it wants from the window goes there as a [`Job`]; the
//! script waits for the reply on its own thread.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Weak, mpsc as std_mpsc},
    time::{Duration, SystemTime},
};

use dc_core::{
    Control,
    operation::{OpContext, OpError, OpOutcome, Operation},
    params::{self, Interact, ParamContext, PrepareOptions},
};
use dc_plugins::{
    PluginError, PluginPrompts,
    prompts::{Button, Icon, InputPrompt, MessagePrompt},
    script::{ChooseList, FieldOf, Script, ScriptValue, ScriptWindow},
    wdx::{FileFacts, Value},
};
use futures::{
    StreamExt as _,
    channel::{mpsc, oneshot},
};
use gpui::{AsyncWindowContext, ClipboardItem, Context, WeakEntity, Window};

use crate::{
    archives::prompts,
    dialog::Dialog,
    i18n::{tr, trf},
    location::Location,
    ops::Planned,
    toolbar::{active_dir, implemented, temp_name, write_temp},
    workspace::{SideId, Workspace},
};

/// How often a waiting script looks for a cancel, and a waiting window
/// whether it is ready.
const WATCH: Duration = Duration::from_millis(20);

/// Something for the window to do.
enum Wish {
    Clipboard(std_mpsc::Sender<Option<String>>),
    SetClipboard(Option<String>, std_mpsc::Sender<()>),
    Choose(ChooseList, std_mpsc::Sender<Option<usize>>),
    Panel(Option<i64>, std_mpsc::Sender<i64>),
    Command(String, Vec<String>, std_mpsc::Sender<bool>),
    Context(std_mpsc::Sender<ParamContext>),
    GoTo(PathBuf, bool, std_mpsc::Sender<()>),
}

struct Job {
    wish: Wish,
    /// Gone once the script does not wait any more.
    waiting: Weak<()>,
}

/// The main window, for the thread that runs a script.
struct MainWindow {
    script: String,
    jobs: mpsc::UnboundedSender<Job>,
}

impl MainWindow {
    /// `None` if it was cancelled or the window is gone.
    fn ask<T>(
        &self,
        wish: impl FnOnce(std_mpsc::Sender<T>) -> Wish,
        control: &Control,
    ) -> Option<T> {
        let (reply, receiver) = std_mpsc::channel();
        let here = Arc::new(());
        let job = Job {
            wish: wish(reply),
            waiting: Arc::downgrade(&here),
        };
        self.jobs.unbounded_send(job).ok()?;
        loop {
            match receiver.recv_timeout(WATCH) {
                Ok(reply) => return Some(reply),
                Err(std_mpsc::RecvTimeoutError::Timeout) if !control.is_cancelled() => {}
                Err(_) => return None,
            }
        }
    }

    /// `PrepareParameter` for a parameter of the command; `None` if a
    /// question in it was cancelled.
    fn prepare(&self, text: &str, tilde: bool, control: &Control) -> Option<String> {
        self.with_variables(control, |context, interact| {
            let options = PrepareOptions {
                replace_tilde: tilde,
                normalize_separators: false,
            };
            let env = |name: &str| std::env::var(name).ok();
            let home = crate::location::home_dir();
            params::prepare(text, context, options, &env, home.as_deref(), interact)
        })
    }

    fn with_variables(
        &self,
        control: &Control,
        expand: impl FnOnce(&ParamContext, &mut dyn Interact) -> params::Expanded,
    ) -> Option<String> {
        let context = self.ask(Wish::Context, control)?;
        let mut asker = Asker {
            script: &self.script,
            dir: active_dir(&context),
            control,
        };
        let expanded = expand(&context, &mut asker);
        (!expanded.aborted).then_some(expanded.text)
    }
}

/// What percent variables need from outside, done at once: this is not the
/// UI thread.
struct Asker<'a> {
    script: &'a str,
    dir: PathBuf,
    control: &'a Control,
}

impl Asker<'_> {
    fn write(&self, path: &Path, contents: &[u8]) {
        if let Err(err) = write_temp(path, contents) {
            tracing::warn!("{}: {}: {err}", self.script, path.display());
        }
    }
}

impl Interact for Asker<'_> {
    fn echo(&mut self, message: &str) {
        let prompt = MessagePrompt {
            plugin: self.script.to_owned(),
            caption: String::new(),
            text: message.to_owned(),
            icon: Icon::None,
            buttons: vec![Button::Ok],
            default: Button::Ok,
            on_close: Button::Ok,
        };
        prompts().message(prompt, self.control);
    }

    fn ask(&mut self, message: &str, default: &str) -> Option<String> {
        let prompt = InputPrompt {
            plugin: self.script.to_owned(),
            caption: String::new(),
            prompt: match message {
                "" => tr("Please enter the parameter").to_owned(),
                message => message.to_owned(),
            },
            masked: false,
            value: default.to_owned(),
        };
        prompts().input(prompt, self.control)
    }

    fn console(&mut self, command: &str) -> String {
        let path = temp_name("Output", ".txt");
        self.write(&path, b"");
        let text = path.to_string_lossy().into_owned();
        let line = format!("{command} > {}", params::quote(&text));
        let mut shell = dc_core::host::shell(&line);
        shell.current_dir(&self.dir);
        let status = dc_core::host::command(shell, dc_core::host::Lifetime::Ours)
            .stdin(std::process::Stdio::null())
            .spawn()
            .and_then(|mut child| {
                loop {
                    if child.try_wait()?.is_some() {
                        return Ok(());
                    }
                    if self.control.is_cancelled() {
                        child.kill()?;
                        child.wait()?;
                        return Ok(());
                    }
                    std::thread::sleep(WATCH);
                }
            });
        if let Err(err) = status {
            tracing::warn!("{}: {command}: {err}", self.script);
        }
        text
    }

    fn list_file(&mut self, contents: &[u8]) -> String {
        let path = temp_name("Filelist", ".lst");
        self.write(&path, contents);
        path.to_string_lossy().into_owned()
    }
}

impl PluginPrompts for MainWindow {
    fn input(&self, prompt: InputPrompt, control: &Control) -> Option<String> {
        prompts().input(prompt, control)
    }

    fn message(&self, prompt: MessagePrompt, control: &Control) -> Button {
        prompts().message(prompt, control)
    }
}

impl ScriptWindow for MainWindow {
    fn clipboard(&self, control: &Control) -> Option<String> {
        self.ask(Wish::Clipboard, control).flatten()
    }

    fn set_clipboard(&self, text: Option<String>, control: &Control) {
        self.ask(|reply| Wish::SetClipboard(text, reply), control);
    }

    fn choose(&self, list: ChooseList, control: &Control) -> Option<usize> {
        if list.items.is_empty() {
            return None;
        }
        self.ask(|reply| Wish::Choose(list, reply), control)
            .flatten()
    }

    fn panel(&self, activate: Option<i64>, control: &Control) -> i64 {
        self.ask(|reply| Wish::Panel(activate, reply), control)
            .unwrap_or_default()
    }

    fn command(&self, name: &str, params: Vec<String>, control: &Control) -> bool {
        self.ask(
            |reply| Wish::Command(name.to_owned(), params, reply),
            control,
        )
        .unwrap_or_default()
    }

    fn expand(&self, text: &str, control: &Control) -> String {
        self.with_variables(control, |context, interact| {
            params::expand(text, context, interact)
        })
        .unwrap_or_default()
    }

    fn plugin_field(&self, field: FieldOf, control: &Control) -> ScriptValue {
        let Some(plugin) = crate::content::plugin(&field.plugin) else {
            return ScriptValue::Nil;
        };
        // Reading anything else (a pipe, a device) may never end.
        let Some(metadata) = std::fs::metadata(&field.path)
            .ok()
            .filter(|metadata| metadata.is_file() || metadata.is_dir())
        else {
            return ScriptValue::Nil;
        };
        let size = if metadata.is_dir() { 0 } else { metadata.len() };
        let facts = FileFacts::new(&field.path, size, metadata.is_dir());
        match plugin.value_at(&field.path, &facts, field.field, field.unit, control) {
            Ok(value) => script_value(value),
            Err(err) => {
                tracing::warn!("{}: {err}", self.script);
                ScriptValue::Nil
            }
        }
    }

    fn go_to(&self, path: PathBuf, active: bool, control: &Control) {
        self.ask(|reply| Wish::GoTo(path, active, reply), control);
    }
}

/// As `luaGetPluginField` gives it: moments and dates are seconds since
/// 1970.
fn script_value(value: Value) -> ScriptValue {
    let seconds = |time: SystemTime| match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => after.as_secs() as i64,
        Err(before) => -(before.duration().as_secs() as i64),
    };
    match value {
        Value::Empty => ScriptValue::Nil,
        Value::Int(value) => ScriptValue::Int(value),
        Value::Float { value, .. } => ScriptValue::Float(value),
        Value::Bool(value) => ScriptValue::Bool(value),
        Value::DateTime(time) => ScriptValue::Int(seconds(time)),
        Value::Date(date) => {
            jiff::civil::Date::new(date.year as i16, date.month as i8, date.day as i8)
                .and_then(|date| date.to_zoned(jiff::tz::TimeZone::system()))
                .map_or(ScriptValue::Nil, |time| {
                    ScriptValue::Int(time.timestamp().as_second())
                })
        }
        value => ScriptValue::Text(value.to_text()),
    }
}

/// `cm_ExecuteScript` with its parameters as they were given.
struct RunScript {
    window: MainWindow,
    params: Vec<String>,
}

impl Operation for RunScript {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        let control = ctx.control();
        let mut words = Vec::new();
        for (i, param) in self.params.iter().enumerate() {
            let word = self.window.prepare(param, i == 0, control);
            words.push(word.ok_or(OpError::Aborted)?);
        }
        let path = PathBuf::from(words.remove(0));
        if !path.is_file() {
            return Err(OpError::Invalid(trf!("File not found: {}", path.display())));
        }
        match Script::new(path).run(words, &self.window, control) {
            Ok(()) => Ok(OpOutcome { complete: true }),
            Err(PluginError::Cancelled) => Err(OpError::Aborted),
            Err(err) => Err(OpError::Invalid(err.to_string())),
        }
    }
}

impl Workspace {
    /// `cm_ExecuteScript`: the first parameter is the script, the others
    /// are its arguments. All may hold percent variables.
    pub(crate) fn execute_script(
        &mut self,
        params: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(script) = params.first().filter(|script| !script.trim().is_empty()) else {
            // Upstream does nothing, which looks like a broken button.
            return self.show_message(
                "cm_ExecuteScript needs a script file as its first parameter".into(),
                cx,
            );
        };
        let name = Path::new(script.trim())
            .file_name()
            .map_or_else(|| script.clone(), |name| name.to_string_lossy().into());
        let (jobs, mut receiver) = mpsc::unbounded::<Job>();
        // Ends with the script.
        cx.spawn_in(window, async move |this, cx| {
            while let Some(job) = receiver.next().await {
                if serve(&this, job, cx).await.is_none() {
                    break;
                }
            }
        })
        .detach();
        let operation = RunScript {
            window: MainWindow {
                script: name.clone(),
                jobs,
            },
            params: params.to_vec(),
        };
        let planned = Planned {
            name: trf!("Script {name}", name),
            operation: Box::new(operation),
        };
        // It has no files to show, and may open dialogs.
        self.start_in_panel(planned, cx);
    }
}

/// Fulfils a wish. `None` if the window is gone.
async fn serve(this: &WeakEntity<Workspace>, job: Job, cx: &mut AsyncWindowContext) -> Option<()> {
    let Job { wish, waiting } = job;
    let wanted = || waiting.strong_count() > 0;
    if !wanted() {
        return Some(());
    }
    // A script that does not wait any more needs no reply.
    match wish {
        Wish::Clipboard(reply) => {
            let text = this
                .update(cx, |_, cx| cx.read_from_clipboard())
                .ok()?
                .and_then(|item| item.text());
            let _ = reply.send(text);
        }
        Wish::SetClipboard(text, reply) => {
            let item = ClipboardItem::new_string(text.unwrap_or_default());
            this.update(cx, |_, cx| cx.write_to_clipboard(item)).ok()?;
            let _ = reply.send(());
        }
        Wish::Context(reply) => {
            let context = this.update(cx, |this, cx| this.param_context(cx)).ok()?;
            let _ = reply.send(context);
        }
        Wish::Panel(activate, reply) => {
            let before = this
                .update_in(cx, |this, window, cx| {
                    let before = this.active as i64;
                    let side = match activate {
                        Some(0) => Some(SideId::Left),
                        Some(1) => Some(SideId::Right),
                        _ => None,
                    };
                    if let Some(side) = side {
                        this.activate_side(side, window, cx);
                    }
                    before
                })
                .ok()?;
            let _ = reply.send(before);
        }
        Wish::Command(name, params, reply) => {
            let known = implemented(&name);
            if known {
                this.update_in(cx, |this, window, cx| {
                    this.run_tool_command(&name, &params, window, cx)
                })
                .ok()?;
                settle(this, &wanted, cx).await?;
            }
            let _ = reply.send(known);
        }
        Wish::GoTo(path, active, reply) => {
            this.update_in(cx, |this, _, cx| this.show_path(&path, active, cx))
                .ok()?;
            settle(this, &wanted, cx).await?;
            let _ = reply.send(());
        }
        Wish::Choose(list, reply) => {
            // Another dialog comes first.
            while wanted() && this.update(cx, |this, _| this.dialog.is_some()).ok()? {
                cx.background_executor().timer(WATCH).await;
            }
            let (sender, mut chosen) = oneshot::channel();
            this.update_in(cx, |this, window, cx| {
                this.choose_for_script(list, sender, window, cx)
            })
            .ok()?;
            let choice = loop {
                match chosen.try_recv() {
                    Ok(Some(row)) => break Some(row),
                    // Closed.
                    Err(_) => break None,
                    Ok(None) if wanted() => cx.background_executor().timer(WATCH).await,
                    Ok(None) => {
                        this.update_in(cx, |this, window, cx| {
                            if matches!(this.dialog, Some(Dialog::Choose { .. })) {
                                this.cancel_dialog(window, cx);
                            }
                        })
                        .ok()?;
                        break None;
                    }
                }
            };
            let _ = reply.send(choice);
        }
    }
    Some(())
}

/// Waits until the dialogs a command opened are closed and the panels have
/// their files, so that the next line of the script sees what the last one
/// did (upstream runs commands to their end before it goes on). Operations
/// go on in the background, as upstream.
async fn settle(
    this: &WeakEntity<Workspace>,
    wanted: &impl Fn() -> bool,
    cx: &mut AsyncWindowContext,
) -> Option<()> {
    loop {
        // First of all, the command itself is only on its way.
        cx.background_executor().timer(WATCH).await;
        let busy = this
            .update(cx, |this, cx| {
                this.dialog.is_some()
                    || [SideId::Left, SideId::Right]
                        .iter()
                        .any(|side| this.side_panel(*side).read(cx).is_loading())
            })
            .ok()?;
        if !busy || !wanted() {
            return Some(());
        }
    }
}

/// The folder of `path` and the name in it (`ExtractFilePath`,
/// `ExtractFileName`): a path that ends with a separator is the folder.
fn folder_and_name(path: &Path) -> (PathBuf, Option<std::ffi::OsString>) {
    if path.as_os_str().as_encoded_bytes().ends_with(b"/") {
        return (path.to_owned(), None);
    }
    let dir = path.parent().map(Path::to_owned).unwrap_or_default();
    (dir, path.file_name().map(ToOwned::to_owned))
}

impl Workspace {
    /// `DC.GoToFile`.
    fn show_path(&mut self, path: &Path, active: bool, cx: &mut Context<Self>) {
        let (dir, name) = folder_and_name(path);
        if !dir.is_absolute() {
            return;
        }
        let panel = match active {
            true => self.active_panel().clone(),
            false => self.other_panel().clone(),
        };
        panel.update(cx, |panel, cx| {
            panel.navigate(Location::Local(dir), name, cx)
        });
    }

    fn choose_for_script(
        &mut self,
        list: ChooseList,
        chosen: oneshot::Sender<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title: Vec<&str> = [list.caption.trim(), list.prompt.trim()]
            .into_iter()
            .filter(|text| !text.is_empty())
            .collect();
        let title = match &title[..] {
            [] => list.script.clone(),
            title => title.join(" – "),
        };
        // A row called `-` would be a line.
        let rows = list
            .items
            .into_iter()
            .map(|item| match item.as_str() {
                "-" => ("- ".to_owned(), String::new()),
                _ => (item, String::new()),
            })
            .collect();
        let chosen = std::cell::Cell::new(Some(chosen));
        window.activate_window();
        self.open_menu_with(
            title,
            rows,
            list.selected.unwrap_or(0),
            None,
            false,
            Box::new(move |_, row, _, _| {
                if let Some(chosen) = chosen.take() {
                    let _ = chosen.send(row);
                }
            }),
            window,
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_and_names() {
        let split = |path: &str| folder_and_name(Path::new(path));
        assert_eq!(split("/a/b"), ("/a".into(), Some("b".into())));
        assert_eq!(split("/a/b/"), ("/a/b/".into(), None));
        assert_eq!(split("/"), ("/".into(), None));
        assert_eq!(split("b"), ("".into(), Some("b".into())));
    }

    #[test]
    fn values_for_scripts() {
        let text = |text: &str| Value::Text(text.into());
        assert_eq!(script_value(Value::Empty), ScriptValue::Nil);
        assert_eq!(script_value(text("a")), ScriptValue::Text("a".into()));
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(90);
        assert_eq!(script_value(Value::DateTime(time)), ScriptValue::Int(90));
        let before = SystemTime::UNIX_EPOCH - Duration::from_secs(90);
        assert_eq!(script_value(Value::DateTime(before)), ScriptValue::Int(-90));
    }

    /// Nobody answers: a cancel ends the wait.
    #[test]
    fn a_cancel_ends_the_wait() {
        let (jobs, mut receiver) = mpsc::unbounded();
        let window = MainWindow {
            script: "x.lua".into(),
            jobs,
        };
        let control = Control::new();
        control.cancel();
        assert_eq!(window.clipboard(&control), None);
        let job = futures::executor::block_on(receiver.next()).unwrap();
        assert_eq!(job.waiting.strong_count(), 0);
        drop(receiver);
        assert_eq!(window.panel(None, &Control::new()), 0);
    }
}
