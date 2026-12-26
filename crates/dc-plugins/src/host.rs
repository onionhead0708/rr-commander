// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The helper process: loads one plugin and serves the calls of the app
//! (ADR-000068).
//!
//! The plugin runs on the main thread. A second thread reads what the app
//! sends, so that a cancel gets through while a call runs, and ends the
//! process when the app is gone.

use std::{
    ffi::OsStr,
    fs::File,
    io::{BufRead as _, BufReader, Write as _},
    path::Path,
    sync::{
        Condvar, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::ThreadId,
    time::{Duration, Instant},
};

use crate::{
    abi::{ArcHandle, E_EABORTED, E_SUCCESS, PK_OM_EXTRACT, PK_OM_LIST},
    dsx,
    module::Module,
    script, wdx,
    wfx::{self, abi::MSGTYPE_IMPORTANTERROR},
    wire::{Answer, Ask, Failure, FromHelper, Header, Message, RawText, Step, ToHelper, VERSION},
};

/// The first argument that makes the program a helper.
pub(crate) const ARGUMENT: &str = "--dc-plugin-host";

/// Progress calls closer together than this are added up.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(20);

/// Headers sent in one message.
pub(crate) const BATCH: usize = 256;

/// Set once the program can be started as a helper.
static PREPARED: AtomicBool = AtomicBool::new(false);

/// Serves as plugin helper and exits, if this process was started as one;
/// otherwise returns at once. Call it first in `main`, before anything else
/// starts: plugins run in this same program, started again.
pub fn run_if_requested() {
    PREPARED.store(true, Ordering::Relaxed);
    if std::env::args_os().nth(1).as_deref() == Some(OsStr::new(ARGUMENT)) {
        serve();
    }
}

/// Whether [`run_if_requested`] was called: otherwise starting this program
/// again would start a second app.
pub(crate) fn is_prepared() -> bool {
    PREPARED.load(Ordering::Relaxed)
}

/// What the callbacks need.
struct Host {
    out: Mutex<File>,
    /// The thread that makes the plugin's calls.
    main: ThreadId,
    /// Whether questions from other threads of the plugin are refused.
    main_only: AtomicBool,
    /// Held by the callback that waits for an answer: one at a time, as
    /// plugins may call from threads.
    asking: Mutex<()>,
    state: Mutex<State>,
    changed: Condvar,
    progress: Mutex<(Step, Option<Instant>)>,
    /// The last error message the plugin logged during this call.
    error: Mutex<Option<String>>,
}

/// Where the conversation stands. Whatever belongs to a call is sent while
/// this is locked, so that nothing follows the reply.
#[derive(Default)]
struct State {
    /// The running call; 0 between calls.
    call: u64,
    /// This call is cancelled, as are those before it.
    cancelled: u64,
    /// The last question; they count up over all calls.
    question: u64,
    /// The answer to it.
    answer: Option<Answer>,
}

impl State {
    /// Whether a callback would be of use now.
    fn is_open(&self) -> bool {
        self.call > self.cancelled
    }
}

static HOST: OnceLock<Host> = OnceLock::new();

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Ends the process without running exit handlers: the plugin's may hang.
fn exit(code: i32) -> ! {
    #[cfg(unix)]
    // SAFETY: ends the process; nothing here needs cleaning up.
    unsafe {
        libc::_exit(code)
    }
    #[cfg(windows)]
    // SAFETY: as above; `ExitProcess` would run the plugin's `DllMain`.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        TerminateProcess(GetCurrentProcess(), code as u32);
        std::process::abort()
    }
}

/// The app is gone: end now, also in the middle of a plugin's call, and take
/// along programs the plugin started. On Windows those end with the app's
/// handle ([`dc_core::windows::Tree`]).
fn abandoned() -> ! {
    #[cfg(unix)]
    // SAFETY: plain system calls. Only the group the app made for this
    // helper is killed, not the one of a shell it may have been started in.
    unsafe {
        if libc::getpgrp() == libc::getpid() {
            libc::kill(0, libc::SIGKILL);
        }
    }
    exit(1)
}

fn send(host: &Host, call: u64, body: FromHelper) {
    let mut line = serde_json::to_vec(&Message { call, body }).unwrap_or_default();
    line.push(b'\n');
    if lock(&host.out).write_all(&line).is_err() {
        abandoned();
    }
}

/// Sends a part of the reply to the running call.
pub(crate) fn send_part(part: FromHelper) {
    if let Some(host) = HOST.get() {
        let state = lock(&host.state);
        send(host, state.call, part);
    }
}

/// Sends a callback with the number it gets and waits for the answer. `None`
/// if there is no call or it is cancelled, also while waiting: the call may
/// return while another thread of the plugin asks.
fn call_back(host: &Host, message: impl FnOnce(u64) -> FromHelper) -> Option<Answer> {
    let _asking = lock(&host.asking);
    let mut state = lock(&host.state);
    if !state.is_open() {
        return None;
    }
    let call = state.call;
    state.question += 1;
    state.answer = None;
    send(host, call, message(state.question));
    loop {
        if let Some(answer) = state.answer.take() {
            return Some(answer);
        }
        state = host.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        if state.call != call || !state.is_open() {
            return None;
        }
    }
}

/// A question of the plugin. `None` if there is nobody to answer.
pub(crate) fn ask(ask: Ask) -> Option<Answer> {
    let host = HOST.get()?;
    if host.main_only.load(Ordering::Relaxed) && std::thread::current().id() != host.main {
        tracing::debug!("a question from another thread of the plugin");
        return None;
    }
    call_back(host, |question| FromHelper::Ask { question, ask })
}

/// From now on only the thread that makes the calls may ask.
pub(crate) fn refuse_other_threads() {
    if let Some(host) = HOST.get() {
        host.main_only.store(true, Ordering::Relaxed);
    }
}

/// A progress call of the plugin: whether to go on. `add` puts what it said
/// into what the app gets to see next.
pub(crate) fn progress(add: impl FnOnce(&mut Step)) -> bool {
    let Some(host) = HOST.get() else {
        return true;
    };
    if !lock(&host.state).is_open() {
        return false;
    }
    let mut progress = lock(&host.progress);
    let (step, last) = &mut *progress;
    add(step);
    if last.is_some_and(|last| last.elapsed() < PROGRESS_INTERVAL) {
        return true;
    }
    let step = std::mem::take(step);
    let answer = call_back(host, |question| FromHelper::Progress { question, step });
    *last = Some(Instant::now());
    answer == Some(Answer::Go(true))
}

/// Passes on a log message of the plugin, at any time and from any thread.
pub(crate) fn log(kind: i32, text: String) {
    let Some(host) = HOST.get() else { return };
    if kind == MSGTYPE_IMPORTANTERROR && !text.trim().is_empty() {
        *lock(&host.error) = Some(text.clone());
    }
    let state = lock(&host.state);
    send(host, state.call, FromHelper::Log { kind, text });
}

/// The last error message the plugin logged; it is forgotten by that.
pub(crate) fn take_error() -> Option<String> {
    lock(&HOST.get()?.error).take()
}

/// Whether the plugin logged an error since [`take_error`].
pub(crate) fn has_error() -> bool {
    HOST.get().is_some_and(|host| lock(&host.error).is_some())
}

/// Sends progress that was held back, before the call ends.
fn flush_progress(host: &Host) {
    let step = std::mem::take(&mut lock(&host.progress).0);
    if step != Step::default() {
        call_back(host, |question| FromHelper::Progress { question, step });
    }
}

pub(crate) fn is_cancelled() -> bool {
    HOST.get().is_some_and(|host| !lock(&host.state).is_open())
}

/// Whether this is the thread that makes the plugin's calls.
pub(crate) fn is_main_thread() -> bool {
    HOST.get()
        .is_some_and(|host| host.main == std::thread::current().id())
}

/// Waits until there is a call that is cancelled but has not ended.
pub(crate) fn wait_for_cancel() {
    let Some(host) = HOST.get() else { return };
    let mut state = lock(&host.state);
    while state.call == 0 || state.is_open() {
        state = host.changed.wait(state).unwrap_or_else(|e| e.into_inner());
    }
}

/// A call starts.
fn begin(host: &Host, call: u64) {
    // What other threads of the plugin reported since the last one.
    lock(&host.progress).0 = Step::default();
    lock(&host.error).take();
    lock(&host.state).call = call;
}

/// The call ends with `reply`.
fn end(host: &Host, reply: FromHelper) {
    flush_progress(host);
    let mut state = lock(&host.state);
    let call = std::mem::take(&mut state.call);
    // Threads of the plugin that still wait for an answer get none.
    host.changed.notify_all();
    send(host, call, reply);
}

/// Something the app sent that is not a call.
fn receive(host: &Host, message: Message<ToHelper>) {
    let mut state = lock(&host.state);
    match message.body {
        ToHelper::Cancel => state.cancelled = state.cancelled.max(message.call),
        // One that comes late is for a question nobody asks any more.
        ToHelper::Answer { question, answer } if question == state.question => {
            state.answer = Some(answer);
        }
        _ => {}
    }
    host.changed.notify_all();
}

/// Takes the pipes to the app off stdin and stdout, which plugins may use:
/// stdin is empty from now on, and output goes to stderr.
#[cfg(unix)]
fn take_pipes() -> std::io::Result<(File, File)> {
    use std::os::fd::{AsFd as _, AsRawFd as _};
    // Duplicates are closed in programs the plugin starts.
    let input = std::io::stdin().as_fd().try_clone_to_owned()?;
    let output = std::io::stdout().as_fd().try_clone_to_owned()?;
    let null = File::open("/dev/null")?;
    // SAFETY: plain system calls on open descriptors.
    let moved = unsafe { libc::dup2(null.as_raw_fd(), 0) >= 0 && libc::dup2(2, 1) >= 0 };
    if !moved {
        return Err(std::io::Error::last_os_error());
    }
    Ok((input.into(), output.into()))
}

/// The same on Windows, where there are two layers: the handles of the
/// process, which a C library of the plugin's own looks at when it is loaded,
/// and the descriptors of the C library we share with other plugins.
#[cfg(windows)]
fn take_pipes() -> std::io::Result<(File, File)> {
    use std::os::windows::io::{AsHandle as _, AsRawHandle as _, IntoRawHandle as _};
    use windows_sys::Win32::System::Console::{STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};
    // Duplicates are not inherited by programs the plugin starts.
    let input = std::io::stdin().as_handle().try_clone_to_owned()?;
    let output = std::io::stdout().as_handle().try_clone_to_owned()?;
    let open = || File::options().read(true).write(true).open("NUL");
    let null = open()?.into_raw_handle();
    // The app has no stderr when it was started from the desktop.
    let errors = match std::io::stderr().as_handle().try_clone_to_owned() {
        Ok(errors) if !errors.as_raw_handle().is_null() => errors.into_raw_handle(),
        _ => open()?.into_raw_handle(),
    };
    // SAFETY: plain calls with open handles, which stay open until the
    // process ends. The descriptors get duplicates of their own.
    unsafe {
        for (handle, descriptor) in [(null, 0), (errors, 1)] {
            let copy = std::os::windows::io::BorrowedHandle::borrow_raw(handle)
                .try_clone_to_owned()?
                .into_raw_handle();
            let opened = libc::open_osfhandle(copy as libc::intptr_t, 0);
            if opened < 0 || libc::dup2(opened, descriptor) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            libc::close(opened);
        }
        // Last: the C library may have set them to its own.
        if SetStdHandle(STD_INPUT_HANDLE, null) == 0 || SetStdHandle(STD_OUTPUT_HANDLE, errors) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok((input.into(), output.into()))
}

/// What plugins find in Double Commander's process: no message boxes of the
/// system about a crash or an empty drive, and COM on the main thread.
#[cfg(windows)]
fn prepare_system() {
    use windows_sys::Win32::System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx},
        Diagnostics::Debug::{
            SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
        },
    };
    // SAFETY: plain system calls at the start of the main thread.
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
        CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
    }
}

/// Serves the app until it is done.
fn serve() -> ! {
    #[cfg(target_os = "linux")]
    // SAFETY: a plain system call. A crash is reported by the app with the
    // plugin's name; it needs no core dump or crash report of the app.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0);
    }
    #[cfg(windows)]
    prepare_system();
    let (input, output) = match take_pipes() {
        Ok(pipes) => pipes,
        Err(err) => {
            eprintln!("plugin helper: {err}");
            exit(1);
        }
    };
    let (call, calls) = mpsc::channel();
    let host = HOST.get_or_init(|| Host {
        out: Mutex::new(output),
        main: std::thread::current().id(),
        main_only: AtomicBool::new(false),
        asking: Mutex::new(()),
        state: Mutex::default(),
        changed: Condvar::new(),
        progress: Mutex::default(),
        error: Mutex::default(),
    });
    let reader = std::thread::Builder::new()
        .name("plugin-helper-input".into())
        .spawn(move || {
            for line in BufReader::new(input).split(b'\n') {
                let Ok(message) = line
                    .map_err(|_| ())
                    .and_then(|line| serde_json::from_slice(&line).map_err(|_| ()))
                else {
                    break;
                };
                let message: Message<ToHelper> = message;
                match message.body {
                    ToHelper::Cancel | ToHelper::Answer { .. } => receive(host, message),
                    _ if call.send(message).is_err() => break,
                    _ => {}
                }
            }
            abandoned();
        });
    if reader.is_err() {
        exit(1);
    }
    send(host, 0, FromHelper::Hello { version: VERSION });
    let mut server = Server::default();
    for message in calls {
        match message.body {
            ToHelper::Quit => break,
            body => {
                begin(host, message.call);
                let reply = server.call(body).unwrap_or_else(FromHelper::Failed);
                end(host, reply);
            }
        }
    }
    server.finish();
    exit(0)
}

struct Open {
    handle: ArcHandle,
    /// How many headers were read.
    read: u64,
    /// The last header read still has to be processed.
    pending: bool,
}

#[derive(Default)]
struct Server {
    module: Option<Module>,
    open: Option<Open>,
    wfx: wfx::serve::Server,
    wdx: wdx::serve::Server,
    dsx: dsx::module::Server,
}

impl Server {
    /// Before the process ends.
    fn finish(&self) {
        if let Some(module) = &self.module {
            if let Some(open) = &self.open {
                module.close(open.handle);
            }
            module.finalize();
        }
        self.wfx.finish();
        self.wdx.finish();
        self.dsx.finish();
    }

    fn call(&mut self, message: ToHelper) -> Result<FromHelper, Failure> {
        if let ToHelper::Wfx(call) = message {
            let reply = self.wfx.call(call)?;
            return Ok(FromHelper::Wfx {
                reply,
                error: take_error(),
            });
        }
        if let ToHelper::Wdx(call) = message {
            return Ok(FromHelper::Wdx(self.wdx.call(call)?));
        }
        if let ToHelper::Dsx(call) = message {
            return Ok(FromHelper::Dsx(self.dsx.call(call)?));
        }
        if let ToHelper::Script(call) = message {
            return Ok(FromHelper::Script(script::window::run(call)));
        }
        if let ToHelper::Load { plugin, config_dir } = message {
            let module = Module::load(&plugin.into_path(), &config_dir.into_path())?;
            return Ok(FromHelper::Loaded(self.module.insert(module).loaded()));
        }
        let Some(module) = &mut self.module else {
            return Err(Failure::Load("no plugin was loaded".into()));
        };
        match message {
            ToHelper::CanHandle { file } => {
                Ok(FromHelper::CanHandle(module.can_handle(&file.into_path())?))
            }
            ToHelper::List { archive } => list(module, &archive.into_path()),
            ToHelper::Open { archive } => {
                if let Some(open) = self.open.take() {
                    module.close(open.handle);
                }
                let handle = module.open(&archive.into_path(), PK_OM_EXTRACT)?;
                self.open = Some(Open {
                    handle,
                    read: 0,
                    pending: false,
                });
                Ok(FromHelper::Opened)
            }
            ToHelper::Advance { to } => match &mut self.open {
                Some(open) => Ok(advance(module, open, to)),
                None => Err(not_open()),
            },
            ToHelper::Process { operation, dest } => match &mut self.open {
                Some(open) if open.pending => {
                    let dest = dest.map(RawText::into_path);
                    let code = module.process(open.handle, operation, dest.as_deref())?;
                    open.pending = false;
                    Ok(FromHelper::Processed { code })
                }
                _ => Err(not_open()),
            },
            ToHelper::Close => {
                if let Some(open) = self.open.take() {
                    module.close(open.handle);
                }
                Ok(FromHelper::Closed)
            }
            ToHelper::Pack(call) => Ok(FromHelper::Processed {
                code: module.pack(&call)?,
            }),
            ToHelper::Delete { archive, names } => Ok(FromHelper::Processed {
                code: module.delete(&archive, &names)?,
            }),
            // Handled by the caller or the reading thread.
            ToHelper::Load { .. }
            | ToHelper::Wfx(_)
            | ToHelper::Wdx(_)
            | ToHelper::Dsx(_)
            | ToHelper::Script(_)
            | ToHelper::Answer { .. }
            | ToHelper::Cancel
            | ToHelper::Quit => Err(not_open()),
        }
    }
}

/// A call out of order; the client never makes one.
fn not_open() -> Failure {
    Failure::Load("the archive is not open".into())
}

/// All headers (`TWcxArchiveFileSource.ReadArchiveImpl`).
fn list(module: &mut Module, archive: &Path) -> Result<FromHelper, Failure> {
    let handle = module.open(archive, PK_OM_LIST)?;
    let mut batch: Vec<Header> = Vec::new();
    let result = loop {
        if is_cancelled() {
            break Ok(E_EABORTED);
        }
        match module.read_header(handle) {
            Ok(header) => batch.push(header),
            Err(code) => break Ok(code),
        }
        if batch.len() >= BATCH {
            send_part(FromHelper::Entries(std::mem::take(&mut batch)));
        }
        match module.skip(handle) {
            E_SUCCESS => {}
            code => break Err(Failure::Code(code)),
        }
    };
    module.close(handle);
    let code = result?;
    if !batch.is_empty() {
        send_part(FromHelper::Entries(batch));
    }
    Ok(FromHelper::Listed { code })
}

/// Skips to the entry at position `to`.
fn advance(module: &mut Module, open: &mut Open, to: u64) -> FromHelper {
    loop {
        if open.pending {
            open.pending = false;
            let code = module.skip(open.handle);
            if code != E_SUCCESS {
                return FromHelper::SkipFailed {
                    position: open.read - 1,
                    code,
                };
            }
        }
        if is_cancelled() {
            return FromHelper::End { code: E_EABORTED };
        }
        match module.read_header(open.handle) {
            Ok(header) => {
                open.read += 1;
                open.pending = true;
                if open.read > to {
                    return FromHelper::Entry {
                        position: open.read - 1,
                        name: header.name,
                    };
                }
            }
            Err(code) => return FromHelper::End { code },
        }
    }
}
