// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The app's side of a helper process: starts it, makes calls, answers the
//! callbacks meanwhile, and makes sure it ends.

use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    time::{Duration, Instant},
};

use dc_core::Control;

use crate::{
    host,
    plugin::{Ending, PluginError, PluginFile},
    wire::{Answer, Ask, Failure, FromHelper, Message, Step, ToHelper, VERSION},
};

/// Gets the log messages of a plugin (`MSGTYPE_*` and the text).
pub(crate) type Log = Box<dyn Fn(i32, String) + Send>;

/// How often a waiting call looks whether it was cancelled.
const POLL: Duration = Duration::from_millis(25);

/// How long a helper may take to say hello. It does so before it loads the
/// plugin, so only a wrong program takes longer.
const HELLO: Duration = Duration::from_secs(20);

/// Who makes a call: answers its callbacks and can cancel it.
pub(crate) trait Caller {
    fn cancelled(&self) -> bool;
    /// Whether to go on.
    fn progress(&mut self, _: Step) -> bool {
        !self.cancelled()
    }
    fn ask(&mut self, ask: Ask) -> Answer;
    /// The call stood still for this long because of somebody else, such as
    /// a keyring that has to be unlocked.
    fn waited(&mut self, _: Duration) {}
    /// How much longer a cancelled call may go on, if that is longer than
    /// the grace period.
    fn patience(&self) -> Duration {
        Duration::ZERO
    }
    /// For what waits on its own while the call runs.
    fn control(&self) -> Control {
        let control = Control::new();
        if self.cancelled() {
            control.cancel();
        }
        control
    }
}

/// A caller that can only cancel.
pub(crate) struct Waiter<'a>(pub &'a dyn Fn() -> bool);

impl Caller for Waiter<'_> {
    fn cancelled(&self) -> bool {
        (self.0)()
    }

    fn ask(&mut self, ask: Ask) -> Answer {
        // The plugin's name only matters for showing the question.
        crate::prompts::answer(&crate::prompts::NoPrompts, "", ask, &self.control())
    }
}

/// A running helper.
pub(crate) struct Helper {
    child: Child,
    /// The helper and the programs the plugin starts.
    #[cfg(windows)]
    tree: Option<dc_core::windows::Tree>,
    input: ChildStdin,
    messages: Receiver<Message<FromHelper>>,
    plugin: String,
    grace: Duration,
    /// Whether its output is still open.
    alive: Arc<AtomicBool>,
    /// The number of the running call, or the last one.
    last_call: u64,
    /// A call did not return: the helper can only be killed.
    busy: bool,
    reaped: Option<ExitStatus>,
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The folder of the Double Commander or Total Commander that the plugin at
/// `path` came with. Its plugins use libraries that are beside the program,
/// such as `7z.dll`.
#[cfg(windows)]
fn commander_dir(path: &std::path::Path) -> Option<&std::path::Path> {
    path.ancestors().skip(1).take(5).find(|dir| {
        ["doublecmd.exe", "totalcmd64.exe"]
            .iter()
            .any(|program| dir.join(program).is_file())
    })
}

/// The program to start as helper: this one.
fn own_program() -> std::io::Result<Command> {
    let program = std::env::current_exe()?;
    // The running program itself, even after an update replaced the file.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt as _;
        let mut command = Command::new("/proc/self/exe");
        command.arg0(program);
        Ok(command)
    }
    #[cfg(not(target_os = "linux"))]
    Ok(Command::new(program))
}

impl Helper {
    /// Starts a helper for `file`. `log` gets the plugin's log messages, on a
    /// thread of its own.
    pub fn start(
        file: &PluginFile,
        log: Option<Log>,
        caller: &mut dyn Caller,
    ) -> Result<Self, PluginError> {
        let name = file.name();
        let failed = |reason: String| PluginError::Start {
            plugin: name.clone(),
            reason,
        };
        let mut command = match &file.helper {
            Some(program) => Command::new(program),
            None if host::is_prepared() => own_program().map_err(|e| failed(e.to_string()))?,
            None => {
                return Err(failed(
                    "this program does not call run_if_requested".to_owned(),
                ));
            }
        };
        command
            .arg(host::ARGUMENT)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        // A group of its own, to end programs the plugin starts with it.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        #[cfg(windows)]
        if let Some(dir) = commander_dir(&file.path) {
            command.env(crate::module::COMMANDER_PATH, dir);
        }
        // Programs for the console that the plugin starts show no window.
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
        let mut child = command.spawn().map_err(|e| failed(e.to_string()))?;
        #[cfg(windows)]
        let tree = dc_core::windows::Tree::of(&child);
        let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            unreachable!("both are piped");
        };
        let (sender, messages) = mpsc::channel();
        let mut session = Self {
            child,
            #[cfg(windows)]
            tree,
            input,
            messages,
            plugin: name.clone(),
            grace: file.grace,
            alive: Arc::new(AtomicBool::new(true)),
            last_call: 0,
            busy: true,
            reaped: None,
        };
        let alive = session.alive.clone();
        let max_message = file.max_message;
        // Ends with the pipe, so with the helper.
        std::thread::Builder::new()
            .name("plugin-helper-output".into())
            .spawn(move || {
                let mut output = BufReader::new(output);
                let mut line = Vec::new();
                loop {
                    line.clear();
                    let mut limited = output.by_ref().take(max_message);
                    if limited.read_until(b'\n', &mut line).is_err() || line.is_empty() {
                        break;
                    }
                    if line.pop() != Some(b'\n') {
                        tracing::warn!("plugin helper: a message is cut off or too long");
                        break;
                    }
                    let message: Message<FromHelper> = match serde_json::from_slice(&line) {
                        Ok(message) => message,
                        // Its text may quote the message.
                        Err(err) => {
                            tracing::warn!("plugin helper: {:?}", err.classify());
                            break;
                        }
                    };
                    if let FromHelper::Log { kind, text } = message.body {
                        if let Some(log) = &log {
                            log(kind, text);
                        }
                    } else if sender.send(message).is_err() {
                        break;
                    }
                }
                alive.store(false, Ordering::Relaxed);
            })
            .map_err(|e| failed(e.to_string()))?;
        session.wait_for_hello(caller)?;
        session.busy = false;
        Ok(session)
    }

    fn wait_for_hello(&mut self, caller: &mut dyn Caller) -> Result<(), PluginError> {
        let start = Instant::now();
        let reason = loop {
            match self.messages.recv_timeout(POLL) {
                Ok(Message {
                    body: FromHelper::Hello { version: VERSION },
                    ..
                }) => return Ok(()),
                Ok(_) => break "it is another version".to_owned(),
                Err(RecvTimeoutError::Disconnected) => {
                    break format!("it ended at once ({})", self.ending());
                }
                Err(RecvTimeoutError::Timeout) if caller.cancelled() => {
                    return Err(PluginError::Cancelled);
                }
                Err(RecvTimeoutError::Timeout) if start.elapsed() > HELLO => {
                    break "it does not answer".to_owned();
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        };
        Err(PluginError::Start {
            plugin: self.plugin.clone(),
            reason,
        })
    }

    /// The helper broke the protocol.
    pub fn unexpected(&mut self, message: &FromHelper) -> PluginError {
        // It can only be killed.
        self.busy = true;
        tracing::error!(plugin = self.plugin, ?message, "unexpected reply");
        PluginError::Io(std::io::Error::other(format!(
            "{}: unexpected reply of the plugin helper",
            self.plugin
        )))
    }

    fn send(&mut self, body: ToHelper) -> Result<(), PluginError> {
        let call = self.last_call;
        let mut line = serde_json::to_vec(&Message { call, body }).map_err(std::io::Error::from)?;
        line.push(b'\n');
        match self.input.write_all(&line) {
            Ok(()) => Ok(()),
            Err(_) => Err(self.crashed()),
        }
    }

    /// Makes a call and waits for its reply, answering callbacks. After a
    /// cancel the plugin has the grace period to return; then the helper is
    /// killed. When this returns an error other than the plugin's own, the
    /// helper is gone and writes to no file any more.
    pub fn call(
        &mut self,
        message: ToHelper,
        caller: &mut dyn Caller,
    ) -> Result<FromHelper, PluginError> {
        self.call_with(message, caller, &mut |_| {})
    }

    /// [`Self::call`] for a reply in several parts; `part` gets all but the
    /// last.
    pub fn call_with(
        &mut self,
        message: ToHelper,
        caller: &mut dyn Caller,
        part: &mut dyn FnMut(FromHelper),
    ) -> Result<FromHelper, PluginError> {
        self.busy = true;
        self.last_call += 1;
        self.send(message)?;
        let mut cancelled: Option<Instant> = None;
        loop {
            let answer = match self.messages.recv_timeout(POLL) {
                Ok(message) if message.call != self.last_call => None,
                Ok(message) => match message.body {
                    FromHelper::Progress { question, step } => {
                        Some((question, Answer::Go(caller.progress(step))))
                    }
                    FromHelper::Ask { question, ask } => Some((question, caller.ask(ask))),
                    body @ (FromHelper::Entries(_)
                    | FromHelper::Found(_)
                    | FromHelper::DsxFound(_)) => {
                        part(body);
                        None
                    }
                    FromHelper::Failed(failure) => {
                        self.busy = false;
                        return Err(self.failure(failure));
                    }
                    reply => {
                        self.busy = false;
                        return Ok(reply);
                    }
                },
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return Err(self.crashed()),
            };
            // Before the answer, so that the plugin cannot go on with the
            // next callback's "yes" in between.
            if cancelled.is_none() && caller.cancelled() {
                cancelled = Some(Instant::now());
                self.send(ToHelper::Cancel)?;
            }
            if let Some((question, answer)) = answer {
                self.send(ToHelper::Answer { question, answer })?;
            }
            if cancelled.is_some_and(|at| at.elapsed() >= self.grace) && caller.patience().is_zero()
            {
                self.kill();
                tracing::warn!(plugin = self.plugin, "did not stop when cancelled; killed");
                return Err(PluginError::Hung {
                    plugin: self.plugin.clone(),
                });
            }
        }
    }

    fn failure(&self, failure: Failure) -> PluginError {
        let plugin = self.plugin.clone();
        match failure {
            Failure::Load(reason) => PluginError::Load { plugin, reason },
            Failure::Code(code) => PluginError::Code { plugin, code },
            Failure::Path(path) => PluginError::Path {
                plugin,
                path: path.display(),
            },
        }
    }

    /// The pipe broke during a call.
    fn crashed(&mut self) -> PluginError {
        let ending = self.ending();
        tracing::warn!(plugin = self.plugin, %ending, "plugin crashed");
        PluginError::Crashed {
            plugin: self.plugin.clone(),
            ending,
        }
    }

    /// Whether the helper cannot take another call: it ended, or a call did
    /// not return.
    pub fn is_gone(&self) -> bool {
        let ended = self.reaped.is_some() || self.has_ended();
        ended || self.busy || !self.alive.load(Ordering::Relaxed)
    }

    /// Turns `false` when the helper is gone.
    pub fn alive(&self) -> Arc<AtomicBool> {
        self.alive.clone()
    }

    /// The plugin's file name.
    pub fn plugin(&self) -> &str {
        &self.plugin
    }

    /// Whether the helper ended, without reaping it.
    #[cfg(unix)]
    fn has_ended(&self) -> bool {
        // SAFETY: zero is a valid value of this plain structure.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        // SAFETY: a plain system call about our own child, which is not
        // reaped yet, with a valid structure to fill in.
        unsafe {
            libc::waitid(libc::P_PID, self.child.id(), &mut info, options) != 0
                || info.si_pid() != 0
        }
    }

    /// Whether the helper ended.
    #[cfg(windows)]
    fn has_ended(&self) -> bool {
        use std::os::windows::io::AsRawHandle as _;
        use windows_sys::Win32::{
            Foundation::WAIT_TIMEOUT, System::Threading::WaitForSingleObject,
        };
        // SAFETY: the handle is open as long as `child` lives.
        unsafe { WaitForSingleObject(self.child.as_raw_handle(), 0) != WAIT_TIMEOUT }
    }

    /// Waits for a helper whose pipe closed. Programs the plugin started are
    /// ended: they may still write to files that nobody wants any more.
    fn ending(&mut self) -> Ending {
        #[cfg(unix)]
        if self.reaped.is_none() {
            let start = Instant::now();
            while !self.has_ended() && start.elapsed() < self.grace {
                std::thread::sleep(Duration::from_millis(1));
            }
            // SAFETY: as in `kill`: not reaped yet.
            unsafe {
                libc::kill(-(self.child.id() as i32), libc::SIGKILL);
            }
        }
        if !self.wait(self.grace) {
            self.kill();
        }
        #[cfg(windows)]
        drop(self.tree.take());
        let status = self.reaped;
        #[cfg(unix)]
        let signal = status.and_then(|s| std::os::unix::process::ExitStatusExt::signal(&s));
        #[cfg(not(unix))]
        let signal = None;
        Ending {
            signal,
            code: status.and_then(|s| s.code()),
        }
    }

    /// Waits up to `limit` for the helper to end.
    fn wait(&mut self, limit: Duration) -> bool {
        let start = Instant::now();
        let mut pause = Duration::from_micros(200);
        while self.reaped.is_none() {
            match self.child.try_wait() {
                Ok(Some(status)) => self.reaped = Some(status),
                Ok(None) if start.elapsed() < limit => {
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(Duration::from_millis(10));
                }
                _ => return false,
            }
        }
        true
    }

    /// Ends the helper, and the programs the plugin started, and reaps it.
    fn kill(&mut self) {
        if self.reaped.is_some() {
            return;
        }
        #[cfg(unix)]
        // SAFETY: a plain system call. The child is not reaped yet, so its
        // id, which is also that of its group, still belongs to it.
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        // The helper itself is one of them.
        #[cfg(windows)]
        if let Some(tree) = self.tree.take() {
            tree.end();
        }
        let _ = self.child.kill();
        self.reaped = self.child.wait().ok();
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        if self.reaped.is_some() {
            return;
        }
        // Between calls the helper can be asked; the plugin may want to
        // save something.
        if !self.busy && self.send(ToHelper::Quit).is_ok() && self.wait(self.grace) {
            // What the plugin opened for the user stays.
            #[cfg(windows)]
            if let Some(tree) = self.tree.take() {
                tree.release();
            }
            return;
        }
        self.kill();
    }
}
