// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The menu on a thread of its own: extensions can take long to say what they
//! offer, and some commands go on after the menu has closed.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use futures::channel::oneshot;
use raw_window_handle::RawWindowHandle;
use windows::{
    Win32::{
        Foundation::{ERROR_CANCELLED, HWND, LPARAM, LRESULT, POINT, WPARAM},
        Graphics::Gdi::ClientToScreen,
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            LibraryLoader::GetModuleHandleW,
        },
        UI::{
            HiDpi::GetDpiForWindow,
            Shell::{
                BHID_SFObject, BHID_SFUIObject, CMF_CANRENAME, CMF_EXPLORE, CMF_EXTENDEDVERBS,
                CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFOEX, COPYENGINE_E_USER_CANCELLED,
                Common::ITEMIDLIST, GCS_VERBW, IContextMenu, IContextMenu2, IContextMenu3, ILFree,
                IShellFolder, IShellItem, SHCreateItemFromParsingName,
                SHCreateShellItemArrayFromIDLists, SHParseDisplayName,
            },
            WindowsAndMessaging::{
                AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
                DestroyWindow, DispatchMessageW, GetMenuItemCount, GetMenuState, HMENU,
                InsertMenuW, MF_BYPOSITION, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG,
                MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW,
                PostMessageW, QS_ALLINPUT, RegisterClassW, SW_SHOWNORMAL, SetForegroundWindow,
                TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx, TranslateMessage, WM_DRAWITEM,
                WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR, WM_NULL, WNDCLASSW,
                WS_EX_TOOLWINDOW, WS_POPUP,
            },
        },
    },
    core::{HRESULT, Interface as _, PCSTR, PCWSTR, PSTR, Result, w},
};

use super::{Choice, Request, Subject};
use crate::shell_windows::wide;

/// The verb is in `lpVerbW`. Not among the constants.
const CMIC_MASK_UNICODE: u32 = 0x4000;

/// Numbers from here on are entries of ours.
const OWN: u32 = 0x1000;

/// Commands that go on by themselves, such as the properties, call back to
/// the thread that started them. It lives this long after them.
const LINGER: Duration = Duration::from_secs(60);

/// What the shell offers and we do ourselves, as upstream.
const OURS: &[&str] = &[
    "rename",
    "delete",
    "cut",
    "copy",
    "paste",
    "newfolder",
    "copyaspath",
];

pub fn show(ours: RawWindowHandle, request: Request) -> oneshot::Receiver<Choice> {
    let (sender, receiver) = oneshot::channel();
    let RawWindowHandle::Win32(ours) = ours else {
        let _ = sender.send(Choice::NoMenu("not a window".into()));
        return receiver;
    };
    let ours = ours.hwnd.get();
    // Dropped with the closure if there is no thread: the receiver is told.
    let _ = std::thread::Builder::new()
        .name("shell-menu".into())
        .spawn(move || {
            // SAFETY: a new thread, set up once and undone at its end.
            let ready = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            let (choice, started) = run(HWND(ours as _), &request);
            let _ = sender.send(choice);
            if started {
                linger();
            }
            if ready.is_ok() {
                // SAFETY: pairs with the call above.
                unsafe { CoUninitialize() };
            }
        });
    receiver
}

/// Item lists of the shell, freed at the end.
struct Lists(Vec<*const ITEMIDLIST>);

impl Drop for Lists {
    fn drop(&mut self) {
        for list in &self.0 {
            // SAFETY: made by `SHParseDisplayName` for us, freed once.
            unsafe { ILFree(Some(*list)) };
        }
    }
}

fn menu_of_files(paths: &[PathBuf]) -> Result<IContextMenu> {
    let mut lists = Lists(Vec::new());
    for path in paths {
        let name = wide(path);
        let mut list = std::ptr::null_mut();
        // SAFETY: the text ends in zero, and `list` has room for one pointer.
        unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &mut list, 0, None) }?;
        lists.0.push(list);
    }
    // SAFETY: the lists are valid until the end of this function.
    unsafe { SHCreateShellItemArrayFromIDLists(&lists.0)?.BindToHandler(None, &BHID_SFUIObject) }
}

fn menu_of_folder(path: &Path, host: HWND) -> Result<IContextMenu> {
    let name = wide(path);
    // SAFETY: the text ends in zero; the rest are calls of valid objects.
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None)?;
        let folder: IShellFolder = item.BindToHandler(None, &BHID_SFObject)?;
        folder.CreateViewObject(host)
    }
}

thread_local! {
    /// The open menu, which draws some of its entries itself.
    static MENU: RefCell<Option<IContextMenu>> = const { RefCell::new(None) };
}

unsafe extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if matches!(
        message,
        WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR
    ) {
        let menu = MENU.with(|menu| menu.borrow().clone());
        // SAFETY: passed on as it came, to the menu it is for.
        unsafe {
            if let Some(menu) = menu.as_ref().and_then(|m| m.cast::<IContextMenu3>().ok()) {
                let mut result = LRESULT(0);
                let _ = menu.HandleMenuMsg2(message, wparam, lparam, Some(&mut result));
                return result;
            }
            if let Some(menu) = menu.as_ref().and_then(|m| m.cast::<IContextMenu2>().ok()) {
                let _ = menu.HandleMenuMsg(message, wparam, lparam);
                return LRESULT(0);
            }
        }
    }
    // SAFETY: passed on as it came.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// An empty window of this thread: a menu needs one.
struct Host(HWND);

impl Host {
    fn new(ours: HWND) -> Result<Self> {
        // SAFETY: constant texts; a second registration of the class fails
        // and changes nothing.
        unsafe {
            let module = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_procedure),
                hInstance: module.into(),
                lpszClassName: w!("DblcmdrMenu"),
                ..Default::default()
            };
            RegisterClassW(&class);
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class.lpszClassName,
                w!(""),
                WS_POPUP,
                0,
                0,
                0,
                0,
                Some(ours),
                None,
                Some(module.into()),
                None,
            )
            .map(Self)
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        MENU.set(None);
        // SAFETY: our own window, on its thread.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

struct Popup(HMENU);

impl Drop for Popup {
    fn drop(&mut self) {
        // SAFETY: ours; its sub-menus go with it.
        let _ = unsafe { DestroyMenu(self.0) };
    }
}

/// Puts our entries into `menu`.
fn add_own(menu: HMENU, request: &Request) -> Result<()> {
    // SAFETY: valid menus, and texts that end in zero and are copied.
    unsafe {
        if let Some(title) = &request.own_title {
            let inner = CreatePopupMenu()?;
            for (id, entry) in request.own.iter().enumerate() {
                match entry {
                    Some(label) => {
                        let label = wide(label);
                        let id = OWN as usize + id;
                        AppendMenuW(inner, MF_STRING, id, PCWSTR(label.as_ptr()))?;
                    }
                    None => AppendMenuW(inner, MF_SEPARATOR, 0, None)?,
                }
            }
            // Behind the first group, with "Open" (upstream).
            let count = GetMenuItemCount(Some(menu)).max(0) as u32;
            let separator = |at: &u32| GetMenuState(menu, *at, MF_BYPOSITION) & MF_SEPARATOR.0 != 0;
            let at = (0..count).find(separator).unwrap_or(count);
            let title = wide(title);
            let flags = MF_BYPOSITION | MF_POPUP;
            return InsertMenuW(menu, at, flags, inner.0 as usize, PCWSTR(title.as_ptr()));
        }
        for (at, entry) in request.own.iter().enumerate() {
            match entry {
                Some(label) => {
                    let label = wide(label);
                    let id = OWN as usize + at;
                    let flags = MF_BYPOSITION | MF_STRING;
                    InsertMenuW(menu, at as u32, flags, id, PCWSTR(label.as_ptr()))?;
                }
                None => InsertMenuW(menu, at as u32, MF_BYPOSITION | MF_SEPARATOR, 0, None)?,
            }
        }
        Ok(())
    }
}

/// The word for a command, if it has one.
fn verb_of(menu: &IContextMenu, command: u32) -> String {
    let mut text = [0u16; 128];
    // SAFETY: with this question the menu writes UTF-16, at most as many
    // units as given.
    let told = unsafe {
        let place = PSTR(text.as_mut_ptr().cast());
        // One is kept back: not every extension ends its text.
        menu.GetCommandString(
            command as usize,
            GCS_VERBW,
            None,
            place,
            text.len() as u32 - 1,
        )
    };
    if told.is_err() {
        return String::new();
    }
    let end = text.iter().position(|unit| *unit == 0).unwrap_or(0);
    String::from_utf16_lossy(&text[..end]).to_lowercase()
}

/// The choice, and whether a command of the shell was started.
fn run(ours: HWND, request: &Request) -> (Choice, bool) {
    let no_menu = |err: windows::core::Error| (Choice::NoMenu(err.message()), false);
    let host = match Host::new(ours) {
        Ok(host) => host,
        Err(err) => return no_menu(err),
    };
    let (menu, one_folder) = match &request.subject {
        Subject::Files(paths) => (
            menu_of_files(paths),
            matches!(&paths[..], [one] if one.is_dir()),
        ),
        Subject::Folder(path) => (menu_of_folder(path, host.0), false),
    };
    let menu = match menu {
        Ok(menu) => menu,
        Err(err) => return no_menu(err),
    };
    let mut flags = CMF_EXPLORE;
    if matches!(request.subject, Subject::Files(_)) {
        flags |= CMF_CANRENAME;
    }
    if request.extended {
        flags |= CMF_EXTENDEDVERBS;
    }
    // SAFETY: calls of valid objects on the thread they belong to.
    let (chosen, corner) = unsafe {
        let popup = match CreatePopupMenu() {
            Ok(popup) => Popup(popup),
            Err(err) => return no_menu(err),
        };
        let filled = menu.QueryContextMenu(popup.0, 0, 1, OWN - 1, flags);
        if let Err(err) = filled.ok().and_then(|()| add_own(popup.0, request)) {
            return no_menu(err);
        }
        MENU.set(Some(menu.clone()));
        let scale = GetDpiForWindow(ours).max(96) as f32 / 96.0;
        let mut corner = POINT {
            x: (request.at.0 * scale).round() as i32,
            y: (request.at.1 * scale).round() as i32,
        };
        let _ = ClientToScreen(ours, &mut corner);
        // Else it stays open when the user clicks elsewhere.
        let _ = SetForegroundWindow(host.0);
        let flags = TPM_RETURNCMD | TPM_RIGHTBUTTON;
        let chosen = TrackPopupMenuEx(popup.0, flags.0, corner.x, corner.y, host.0, None);
        let _ = PostMessageW(Some(host.0), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = SetForegroundWindow(ours);
        (chosen.0 as u32, corner)
    };
    if chosen == 0 {
        return (Choice::Done, false);
    }
    if chosen >= OWN {
        return (Choice::Own((chosen - OWN) as usize), false);
    }
    let command = chosen - 1;
    let verb = verb_of(&menu, command);
    tracing::debug!(command, verb, "shell menu");
    if OURS.contains(&verb.as_str()) || (one_folder && verb == "open") {
        return (Choice::Verb(verb), false);
    }
    let dir = match &request.subject {
        Subject::Files(paths) => paths.first().and_then(|path| path.parent()),
        Subject::Folder(path) => Some(path.as_path()),
    };
    let dir = dir.map(wide);
    // A number in place of a text (`MAKEINTRESOURCE`).
    let number = command as usize;
    let info = CMINVOKECOMMANDINFOEX {
        cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
        fMask: CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE,
        // What it asks belongs to our window, which stays.
        hwnd: ours,
        lpVerb: PCSTR(number as *const u8),
        lpVerbW: PCWSTR(number as *const u16),
        lpDirectoryW: dir
            .as_ref()
            .map_or(PCWSTR::null(), |dir| PCWSTR(dir.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ptInvoke: corner,
        ..Default::default()
    };
    // SAFETY: the larger structure begins with the smaller one, and `cbSize`
    // tells which it is.
    match unsafe { menu.InvokeCommand((&raw const info).cast()) } {
        Ok(()) => (Choice::Done, true),
        Err(err)
            if err.code() == HRESULT::from_win32(ERROR_CANCELLED.0)
                || err.code() == COPYENGINE_E_USER_CANCELLED =>
        {
            (Choice::Done, true)
        }
        Err(err) => (Choice::Failed(err.message()), true),
    }
}

/// Goes on answering messages for a while.
fn linger() {
    let end = Instant::now() + LINGER;
    let mut message = MSG::default();
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        // SAFETY: the usual loop; `message` has room for one.
        unsafe {
            let left = left.as_millis() as u32;
            MsgWaitForMultipleObjectsEx(None, left, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_of_the_shell_have_the_words_we_know() {
        let found = crate::shell_windows::on_shell_thread(|| {
            let dir = tempfile::tempdir().unwrap();
            let files = [dir.path().join("a.txt"), dir.path().join("b.txt")];
            for file in &files {
                std::fs::write(file, b"x").unwrap();
            }
            let menu = menu_of_files(&files).unwrap();
            // SAFETY: valid objects on their thread.
            let popup = Popup(unsafe { CreatePopupMenu() }.unwrap());
            let count = unsafe {
                menu.QueryContextMenu(popup.0, 0, 1, OWN - 1, CMF_EXPLORE | CMF_CANRENAME)
            };
            let verbs: Vec<_> = (0..count.0 as u32 & 0xFFFF)
                .map(|n| verb_of(&menu, n))
                .collect();
            assert!(menu_of_folder(dir.path(), HWND::default()).is_ok());
            assert!(menu_of_files(&[dir.path().join("none")]).is_err());
            verbs
        })
        .unwrap();
        for verb in ["cut", "copy", "delete", "rename", "properties"] {
            assert!(found.iter().any(|own| own == verb), "{verb}: {found:?}");
        }
    }
}
