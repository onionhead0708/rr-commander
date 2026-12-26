// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Windows' preview handlers, which Explorer's preview pane shows too: PDF
//! files, Office documents if Office is installed, and so on (ADR-000151).
//!
//! The handlers draw into a window. A child of ours would be under what GPUI
//! draws, so it is a window without a frame that we own, kept over its place.
//! A handler can take seconds to start: it and its window live on a thread
//! of their own.

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicIsize, Ordering},
        mpsc,
    },
};

use futures::channel::mpsc::UnboundedSender;
use raw_window_handle::RawWindowHandle;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, S_FALSE, WPARAM},
        Graphics::Gdi::{COLOR_WINDOW, ClientToScreen, HBRUSH},
        System::{
            Com::{
                CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize, IStream, STGM_READ, STGM_SHARE_DENY_NONE,
            },
            LibraryLoader::GetModuleHandleW,
            Ole::IObjectWithSite,
        },
        UI::{
            Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{GetKeyState, SetFocus, VK_CONTROL, VK_ESCAPE, VK_Q, VK_TAB},
            Shell::{
                ASSOCSTR_SHELLEXTENSION, IInitializeWithItem, IPreviewHandler,
                IPreviewHandlerFrame, IPreviewHandlerFrame_Impl, IShellItem,
                PREVIEWHANDLERFRAMEINFO,
                PropertiesSystem::{IInitializeWithFile, IInitializeWithStream},
                SHCreateItemFromParsingName, SHCreateMemStream, SHCreateStreamOnFileEx,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
                EVENT_OBJECT_LOCATIONCHANGE, GetForegroundWindow, GetMessageW,
                GetWindowThreadProcessId, IsIconic, MSG, OBJID_WINDOW, PostMessageW,
                RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW,
                SetForegroundWindow, SetWindowPos, ShowWindow, TranslateMessage,
                WINEVENT_OUTOFCONTEXT, WM_APP, WM_KEYDOWN, WNDCLASSW, WS_CLIPCHILDREN,
                WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
            },
        },
    },
    core::{Error, GUID, Interface as _, PCWSTR, Result, implement, w},
};

use crate::shell_windows::{association, wide};

/// Larger files are read by the handler as it needs them, and cannot be
/// deleted meanwhile.
const MAX_IN_MEMORY: u64 = 64 * 1024 * 1024;

/// The handler registered for files such as `path`.
fn handler_of(path: &Path) -> Option<GUID> {
    let kind = format!("{{{:?}}}", IPreviewHandler::IID);
    let id = association(path, ASSOCSTR_SHELLEXTENSION, &kind)?;
    let id = u128::from_str_radix(&id.trim_matches(['{', '}']).replace('-', ""), 16).ok()?;
    Some(GUID::from_u128(id))
}

/// What the thread is to do.
enum Job {
    Show(PathBuf),
    /// Left, top, width and height in pixels, in our window.
    Place([i32; 4]),
    Hide(bool),
    Quit,
}

/// A place in one of our windows where Windows shows a file.
pub struct PreviewView {
    ours: isize,
    /// The window on the thread; 0 until it is there.
    host: Arc<AtomicIsize>,
    jobs: mpsc::Sender<Job>,
    place: Cell<[i32; 4]>,
    hidden: Cell<bool>,
}

impl PreviewView {
    /// Over the window `ours`. What could not be shown comes back in
    /// `failed`.
    pub fn new(ours: RawWindowHandle, failed: UnboundedSender<PathBuf>) -> Option<Self> {
        let RawWindowHandle::Win32(ours) = ours else {
            return None;
        };
        let ours = ours.hwnd.get();
        let host = Arc::new(AtomicIsize::new(0));
        let (jobs, queue) = mpsc::channel();
        let shared = host.clone();
        std::thread::Builder::new()
            .name("preview".into())
            .spawn(move || {
                if let Err(err) = run(ours, &shared, &queue, &failed) {
                    tracing::warn!("preview: {err}");
                }
            })
            .ok()?;
        Some(Self {
            ours,
            host,
            jobs,
            place: Cell::default(),
            hidden: Cell::new(false),
        })
    }

    /// Whether Windows has something to show such a file with. Blocking.
    /// Pictures are better drawn by ourselves.
    pub fn can_show(path: &Path) -> bool {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let kind = crate::apps::mime_for_name(&name, false);
        if kind.starts_with("image/") && kind != "image/svg+xml" {
            return false;
        }
        handler_of(path).is_some()
    }

    fn send(&self, job: Job) {
        let _ = self.jobs.send(job);
        // The thread looks at its jobs once the window is there.
        let host = self.host.load(Ordering::SeqCst);
        if host != 0 {
            wake(HWND(host as _));
        }
    }

    /// Shows the file at `path`.
    pub fn show(&self, path: &Path) {
        self.send(Job::Show(path.to_owned()));
    }

    /// Its place in our window in logical pixels, from the top left.
    pub fn set_frame(&self, x: f64, y: f64, width: f64, height: f64) {
        // SAFETY: a question about a window; 0 if it is gone.
        let dpi = unsafe { GetDpiForWindow(HWND(self.ours as _)) };
        let scale = f64::from(dpi.max(96)) / 96.0;
        let place = [x, y, width, height].map(|n| (n * scale).round() as i32);
        if self.place.replace(place) != place {
            self.send(Job::Place(place));
        }
    }

    /// Hides it, as it would be over what we draw, such as a dialog.
    pub fn set_hidden(&self, hidden: bool) {
        if self.hidden.replace(hidden) != hidden {
            if hidden {
                self.give_back_focus();
            }
            self.send(Job::Hide(hidden));
        }
    }

    /// Keys go to our own window again, if the preview has them.
    pub fn give_back_focus(&self) {
        // SAFETY: a plain question.
        let front = unsafe { GetForegroundWindow() }.0 as isize;
        let host = self.host.load(Ordering::SeqCst);
        if front != 0 && (front == host || front == self.ours) {
            take_keys(HWND(self.ours as _));
        }
    }
}

impl Drop for PreviewView {
    fn drop(&mut self) {
        self.give_back_focus();
        self.send(Job::Quit);
    }
}

fn wake(host: HWND) {
    // SAFETY: a message without pointers; fails if the window is gone.
    let _ = unsafe { PostMessageW(Some(host), WM_APP, WPARAM(0), LPARAM(0)) };
}

fn take_keys(ours: HWND) {
    // SAFETY: plain calls, which fail if the window is gone. Threads of
    // windows that own each other share the focus.
    unsafe {
        let _ = SetForegroundWindow(ours);
        let _ = SetFocus(Some(ours));
    }
}

/// Where the handler asks about keys it has no use for.
#[implement(IPreviewHandlerFrame)]
struct Frame {
    ours: HWND,
}

impl IPreviewHandlerFrame_Impl for Frame_Impl {
    fn GetWindowContext(&self) -> Result<PREVIEWHANDLERFRAMEINFO> {
        // No table: it then asks about every key.
        Ok(PREVIEWHANDLERFRAMEINFO::default())
    }

    fn TranslateAccelerator(&self, message: *const MSG) -> Result<()> {
        let not_ours = || Err(Error::from_hresult(S_FALSE));
        // SAFETY: null, or a message that lives as long as this call.
        let Some(message) = (unsafe { message.as_ref() }) else {
            return not_ours();
        };
        if message.message != WM_KEYDOWN {
            return not_ours();
        }
        let key = message.wParam.0 as u16;
        // SAFETY: a plain question.
        let control = unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0;
        if key == VK_ESCAPE.0 || key == VK_TAB.0 {
            take_keys(self.ours);
        } else if control && key == VK_Q.0 {
            take_keys(self.ours);
            // SAFETY: a key message holds no pointers.
            let _ = unsafe {
                PostMessageW(Some(self.ours), WM_KEYDOWN, message.wParam, message.lParam)
            };
        } else {
            return not_ours();
        }
        Ok(())
    }
}

/// The handler at work.
struct Shown {
    handler: IPreviewHandler,
}

impl Shown {
    fn open(path: &Path, host: HWND, ours: HWND, area: &RECT) -> Result<Self> {
        let id = handler_of(path).ok_or_else(|| Error::from_hresult(S_FALSE))?;
        let name = wide(path);
        // SAFETY: the texts end in zero, `area` lives until each call
        // returns, and the rest are calls of valid objects. The handler runs
        // in a process of its own.
        unsafe {
            let handler: IPreviewHandler = CoCreateInstance(&id, None, CLSCTX_LOCAL_SERVER)?;
            // From here on it is unloaded, whatever happens.
            let shown = Self { handler };
            let handler = &shown.handler;
            if let Ok(with_stream) = handler.cast::<IInitializeWithStream>() {
                with_stream.Initialize(&stream(path)?, STGM_READ.0)?;
            } else if let Ok(with_item) = handler.cast::<IInitializeWithItem>() {
                let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None)?;
                with_item.Initialize(&item, STGM_READ.0)?;
            } else {
                handler
                    .cast::<IInitializeWithFile>()?
                    .Initialize(PCWSTR(name.as_ptr()), STGM_READ.0)?;
            }
            if let Ok(with_site) = handler.cast::<IObjectWithSite>() {
                let frame: IPreviewHandlerFrame = Frame { ours }.into();
                let _ = with_site.SetSite(&frame);
            }
            handler.SetWindow(host, area)?;
            handler.SetRect(area)?;
            handler.DoPreview()?;
            Ok(shown)
        }
    }

    fn resize(&self, area: &RECT) {
        // SAFETY: `area` lives until the call returns.
        let _ = unsafe { self.handler.SetRect(area) };
    }
}

impl Drop for Shown {
    fn drop(&mut self) {
        // SAFETY: calls of a valid object, in the order asked for.
        unsafe {
            let _ = self.handler.Unload();
            if let Ok(with_site) = self.handler.cast::<IObjectWithSite>() {
                let _ = with_site.SetSite(None);
            }
        }
    }
}

/// The contents of the file: from memory, so that it can be deleted or
/// renamed while it is shown.
fn stream(path: &Path) -> Result<IStream> {
    let small = std::fs::metadata(path).is_ok_and(|about| about.len() <= MAX_IN_MEMORY);
    if small
        && let Ok(bytes) = std::fs::read(path)
        // SAFETY: the bytes are copied.
        && let Some(stream) = unsafe { SHCreateMemStream(Some(&bytes)) }
    {
        return Ok(stream);
    }
    let name = wide(path);
    let mode = STGM_READ.0 | STGM_SHARE_DENY_NONE.0;
    // SAFETY: the text ends in zero.
    unsafe { SHCreateStreamOnFileEx(PCWSTR(name.as_ptr()), mode, 0, false, None) }
}

thread_local! {
    /// The host and our window, for [`moved`].
    static WINDOWS: Cell<(isize, isize)> = const { Cell::new((0, 0)) };
}

/// Our window was moved.
unsafe extern "system" fn moved(
    _: HWINEVENTHOOK,
    _: u32,
    window: HWND,
    object: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    let (host, ours) = WINDOWS.get();
    if window.0 as isize == ours && object == OBJID_WINDOW.0 {
        wake(HWND(host as _));
    }
}

unsafe extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: passed on as it came.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

fn make_host(ours: HWND) -> Result<HWND> {
    // SAFETY: the class lives as long as the program and is registered with
    // constant texts; a second registration fails and changes nothing.
    unsafe {
        let module = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_procedure),
            hInstance: module.into(),
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as usize as _),
            lpszClassName: w!("DblcmdrPreview"),
            ..Default::default()
        };
        RegisterClassW(&class);
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.lpszClassName,
            w!(""),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            1,
            1,
            Some(ours),
            None,
            Some(module.into()),
            None,
        )
    }
}

/// The thread.
fn run(
    ours: isize,
    shared: &AtomicIsize,
    queue: &mpsc::Receiver<Job>,
    failed: &UnboundedSender<PathBuf>,
) -> Result<()> {
    let ours = HWND(ours as _);
    // SAFETY: a new thread, set up once and undone at its end; what was made
    // meanwhile is dropped before.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let result = make_host(ours).map(|host| {
            WINDOWS.set((host.0 as isize, ours.0 as isize));
            // Moves of our window come as messages of this thread.
            let thread = GetWindowThreadProcessId(ours, None);
            let hook = SetWinEventHook(
                EVENT_OBJECT_LOCATIONCHANGE,
                EVENT_OBJECT_LOCATIONCHANGE,
                None,
                Some(moved),
                std::process::id(),
                thread,
                WINEVENT_OUTOFCONTEXT,
            );
            shared.store(host.0 as isize, Ordering::SeqCst);
            // Jobs from before.
            wake(host);
            work(host, ours, queue, failed);
            shared.store(0, Ordering::SeqCst);
            let _ = UnhookWinEvent(hook);
            let _ = DestroyWindow(host);
        });
        CoUninitialize();
        result
    }
}

fn work(host: HWND, ours: HWND, queue: &mpsc::Receiver<Job>, failed: &UnboundedSender<PathBuf>) {
    let mut shown: Option<Shown> = None;
    let mut place = [0i32; 4];
    let mut hidden = false;
    let mut message = MSG::default();
    loop {
        // SAFETY: `message` has room for one; the calls are the usual loop.
        unsafe {
            if GetMessageW(&mut message, None, 0, 0).0 <= 0 {
                return;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        if message.message != WM_APP || message.hwnd != host {
            continue;
        }
        // While a handler works, messages are taken from the queue: those
        // that came then are made up for by looking again.
        loop {
            let mut next = None;
            let mut any = false;
            let mut resized = false;
            loop {
                match queue.try_recv() {
                    Ok(Job::Show(path)) => next = Some(path),
                    Ok(Job::Place(new)) => {
                        resized |= new[2..] != place[2..];
                        place = new;
                    }
                    Ok(Job::Hide(now)) => hidden = now,
                    Ok(Job::Quit) | Err(mpsc::TryRecvError::Disconnected) => return,
                    Err(mpsc::TryRecvError::Empty) => break,
                }
                any = true;
            }
            let area = RECT {
                left: 0,
                top: 0,
                right: place[2],
                bottom: place[3],
            };
            if let Some(path) = next {
                // SAFETY: our own window. What was shown is not to be seen
                // while the next file is read.
                let _ = unsafe { ShowWindow(host, SW_HIDE) };
                shown = None;
                move_to(host, ours, place, false);
                match Shown::open(&path, host, ours, &area) {
                    Ok(new) => shown = Some(new),
                    Err(err) => {
                        tracing::debug!(path = %path.display(), "no preview: {err}");
                        let _ = failed.unbounded_send(path);
                    }
                }
            } else if resized && let Some(shown) = &shown {
                move_to(host, ours, place, !hidden);
                shown.resize(&area);
            }
            move_to(host, ours, place, shown.is_some() && !hidden);
            if !any {
                break;
            }
        }
    }
}

/// Puts the host over its place in our window.
fn move_to(host: HWND, ours: HWND, place: [i32; 4], show: bool) {
    let [x, y, width, height] = place;
    let mut corner = POINT { x, y };
    // SAFETY: plain calls, which fail if a window is gone.
    unsafe {
        // Windows hides it together with a minimised window, and shows it
        // again.
        if IsIconic(ours).as_bool() {
            return;
        }
        if !show || width <= 0 || height <= 0 {
            let _ = ShowWindow(host, SW_HIDE);
        }
        let _ = ClientToScreen(ours, &mut corner);
        let mut flags = SWP_NOACTIVATE | SWP_NOZORDER;
        if show && width > 0 && height > 0 {
            flags |= SWP_SHOWWINDOW;
        }
        let _ = SetWindowPos(
            host,
            None,
            corner.x,
            corner.y,
            width.max(1),
            height.max(1),
            flags,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handlers_are_looked_up() {
        assert!(!PreviewView::can_show(Path::new("a.surely-none")));
        assert!(!PreviewView::can_show(Path::new("none")));
        // Which kinds have one depends on what is installed.
        for ext in [
            "pdf", "html", "rtf", "docx", "xlsx", "txt", "mht", "svg", "eml", "ttf",
        ] {
            let path = PathBuf::from(format!("a.{ext}"));
            println!("{ext}: {:?}", handler_of(&path));
        }
    }
}
