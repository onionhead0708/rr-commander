// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What the Windows shell is asked in many places.

use std::{ffi::OsStr, io, os::windows::ffi::OsStrExt as _, path::Path};

use windows::{
    Win32::{
        Foundation::{ERROR_CANCELLED, HWND},
        System::{
            Com::{
                COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree,
                CoUninitialize, IDataObject,
            },
            Registry::{
                HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
                RegGetValueW,
            },
        },
        UI::{
            Shell::{
                ASSOC_FILTER_RECOMMENDED, ASSOCF, ASSOCF_INIT_IGNOREUNKNOWN, ASSOCSTR,
                ASSOCSTR_COMMAND, AssocIsDangerous, AssocQueryStringW, BHID_DataObject,
                IAssocHandler, IShellItem, OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OPENASINFO,
                SEE_MASK_NOASYNC, SHAssocEnumHandlers, SHCreateItemFromParsingName,
                SHELLEXECUTEINFOW, SHFILEINFOW, SHGFI_EXETYPE, SHGetFileInfoW, SHOpenWithDialog,
                ShellExecuteExW,
            },
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    },
    core::{HRESULT, PCWSTR, PWSTR, w},
};

/// `text` for Windows: UTF-16, with a zero at the end.
pub fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

/// Runs `job` on a thread of its own that shell extensions can live on.
/// `None` if it panicked.
///
/// Our worker threads belong to Windows' thread pool, where COM is set up in
/// a way many extensions do not work with.
pub fn on_shell_thread<T: Send>(job: impl FnOnce() -> T + Send) -> Option<T> {
    std::thread::scope(|scope| {
        let thread = scope.spawn(|| {
            // SAFETY: a new thread, which nothing else has set up; undone
            // below, after the job has dropped what it made.
            let ready =
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            let result = job();
            if ready.is_ok() {
                // SAFETY: pairs with the call above.
                unsafe { CoUninitialize() };
            }
            result
        });
        thread.join().ok()
    })
}

/// The error of the C library behind one of COM.
fn to_io(err: windows::core::Error) -> io::Error {
    let code = err.code().0 as u32;
    // HRESULT_FROM_WIN32
    match code & 0xFFFF_0000 == 0x8007_0000 {
        true => io::Error::from_raw_os_error((code & 0xFFFF) as i32),
        false => io::Error::other(err.message()),
    }
}

/// The user said no: Windows has told them already.
fn unless_cancelled(result: windows::core::Result<()>) -> io::Result<()> {
    match result {
        Err(err) if err.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => Ok(()),
        other => other.map_err(to_io),
    }
}

fn shell_thread_died() -> io::Error {
    io::Error::other("the Windows shell failed")
}

/// Has the shell do `verb` (its default if `None`) with `file` in `dir`:
/// starts a program, also one that asks for administrator rights, or opens a
/// document with its program. Windows itself asks which one if there is none.
pub fn execute(
    verb: Option<&str>,
    file: &OsStr,
    parameters: &str,
    dir: Option<&Path>,
) -> io::Result<()> {
    let (file, parameters) = (wide(file), wide(parameters));
    let verb = verb.map(wide);
    let dir = dir.map(wide);
    let pointer = |text: &Option<Vec<u16>>| match text {
        Some(text) => PCWSTR(text.as_ptr()),
        None => PCWSTR::null(),
    };
    let started = on_shell_thread(|| {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            // This thread ends right away.
            fMask: SEE_MASK_NOASYNC,
            lpVerb: pointer(&verb),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(parameters.as_ptr()),
            lpDirectory: pointer(&dir),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        // SAFETY: the size is right, and the texts end in zero and live
        // until this returns.
        unless_cancelled(unsafe { ShellExecuteExW(&mut info) })
    });
    started.unwrap_or_else(|| Err(shell_thread_died()))
}

/// The ending of a file with its dot, as associations are looked up.
fn dotted(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_string_lossy();
    (!ext.is_empty()).then(|| format!(".{ext}"))
}

/// What the registry says about files such as `path`.
pub fn association(path: &Path, what: ASSOCSTR, extra: &str) -> Option<String> {
    query(path, ASSOCF_INIT_IGNOREUNKNOWN, what, extra)
}

fn query(path: &Path, flags: ASSOCF, what: ASSOCSTR, extra: &str) -> Option<String> {
    let (ext, extra) = (wide(dotted(path)?), wide(extra));
    let mut buffer = [0u16; 1024];
    let mut length = buffer.len() as u32;
    // SAFETY: the texts end in zero, and `length` is the room in `buffer`.
    let found = unsafe {
        AssocQueryStringW(
            flags,
            what,
            PCWSTR(ext.as_ptr()),
            PCWSTR(extra.as_ptr()),
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut length,
        )
    };
    let text = buffer.get(..(length as usize).saturating_sub(1))?;
    (found.is_ok() && !text.is_empty()).then(|| String::from_utf16_lossy(text))
}

/// Whether opening `path` runs it: programs and scripts.
pub fn runs(path: &Path) -> bool {
    let Some(ext) = dotted(path) else {
        return false;
    };
    let text = wide(&ext);
    // SAFETY: the text ends in zero.
    let dangerous = unsafe { AssocIsDangerous(PCWSTR(text.as_ptr())) }.as_bool();
    dangerous
        || [".lnk", ".scr"]
            .iter()
            .any(|own| ext.eq_ignore_ascii_case(own))
}

/// Whether files such as `path` have the verb `edit`.
pub fn has_editor(path: &Path) -> bool {
    association(path, ASSOCSTR_COMMAND, "edit").is_some()
}

/// Whether `program` is one for the console.
pub fn is_console_program(program: &Path) -> bool {
    let path = wide(program);
    let info = None::<*mut SHFILEINFOW>;
    // SAFETY: the text ends in zero; this question fills no structure.
    let kind = unsafe {
        SHGetFileInfoW(
            PCWSTR(path.as_ptr()),
            Default::default(),
            info,
            0,
            SHGFI_EXETYPE,
        )
    };
    // "PE" with no Windows version beside it; a batch file is none at all.
    kind == 0x4550 || kind == 0x5A4D
}

/// The place of an installed program that is not on the `PATH`, by its file
/// name (`WinMergeU.exe`).
pub fn app_path(program: &str) -> Option<std::path::PathBuf> {
    let key = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{program}");
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .into_iter()
        .find_map(|root| registry_text(root, &key))
        .map(|path| std::path::PathBuf::from(path.trim().trim_matches('"')))
        .filter(|path| path.is_file())
}

fn registry_text(root: HKEY, key: &str) -> Option<String> {
    let key = wide(key);
    let mut buffer = [0u16; 1024];
    let mut bytes = size_of_val(&buffer) as u32;
    // SAFETY: the key ends in zero, and `bytes` is the room in `buffer`.
    let read = unsafe {
        RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    let text = buffer.get(..(bytes as usize / 2).saturating_sub(1))?;
    (read.is_ok() && !text.is_empty()).then(|| String::from_utf16_lossy(text))
}

/// Whether programs are to be dark, as set in Windows.
pub fn apps_are_dark() -> bool {
    let mut light = 1u32;
    let mut bytes = size_of::<u32>() as u32;
    // SAFETY: `light` has room for the number asked for.
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut light).cast()),
            Some(&mut bytes),
        )
    };
    read.is_ok() && light == 0
}

/// Takes over a text that COM made for us.
///
/// # Safety
/// `text` is null, or came from a call that leaves it to the caller.
unsafe fn take_text(text: PWSTR) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: such texts end in zero, and are freed once, here.
    unsafe {
        let copy = text.to_string().ok();
        CoTaskMemFree(Some(text.0.cast()));
        copy
    }
}

/// Programs Windows suggests for a file.
fn handlers(path: &Path) -> Vec<(String, String, IAssocHandler)> {
    let Some(ext) = dotted(path).map(wide) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    // SAFETY: the text ends in zero; `next` has room for one object.
    unsafe {
        let Ok(list) = SHAssocEnumHandlers(PCWSTR(ext.as_ptr()), ASSOC_FILTER_RECOMMENDED) else {
            return found;
        };
        loop {
            let mut next = [None];
            let mut count = 0;
            if list.Next(&mut next, Some(&mut count)).is_err() || count == 0 {
                break;
            }
            let [Some(handler)] = next else {
                break;
            };
            let id = handler.GetName().ok().and_then(|text| take_text(text));
            let name = handler.GetUIName().ok().and_then(|text| take_text(text));
            if let (Some(id), Some(name)) = (id, name) {
                found.push((id, name, handler));
            }
        }
    }
    found
}

/// The programs Windows suggests for `path`: what to call them by, and their
/// names. The usual one comes first.
pub fn programs_for(path: &Path) -> Vec<(String, String)> {
    let list = on_shell_thread(|| {
        let list = handlers(path).into_iter();
        list.map(|(id, name, _)| (id, name)).collect()
    });
    list.unwrap_or_default()
}

/// Opens `path` with the program `id` of [`programs_for`].
pub fn open_with(id: &str, path: &Path) -> io::Result<()> {
    let opened = on_shell_thread(|| {
        let handler = handlers(path).into_iter().find(|(own, ..)| own == id);
        let (_, _, handler) = handler.ok_or(io::ErrorKind::NotFound)?;
        let name = wide(path);
        // SAFETY: the text ends in zero; the rest are calls of valid objects.
        unsafe {
            let item: IShellItem =
                SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None).map_err(to_io)?;
            let data: IDataObject = item.BindToHandler(None, &BHID_DataObject).map_err(to_io)?;
            handler.Invoke(&data).map_err(to_io)
        }
    });
    opened.unwrap_or_else(|| Err(shell_thread_died()))
}

/// Windows' own question which program to open `path` with.
pub fn choose_program(path: &Path) -> io::Result<()> {
    let name = wide(path);
    let asked = on_shell_thread(|| {
        let info = OPENASINFO {
            pcszFile: PCWSTR(name.as_ptr()),
            pcszClass: PCWSTR::null(),
            oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_EXEC,
        };
        // SAFETY: the text ends in zero and lives until this returns.
        unless_cancelled(unsafe { SHOpenWithDialog(None::<HWND>, &info) })
    });
    asked.unwrap_or_else(|| Err(shell_thread_died()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_told_from_documents() {
        for name in ["a.exe", "a.BAT", "a.cmd", "a.js", "a.lnk", "a.msi"] {
            assert!(runs(Path::new(name)), "{name}");
        }
        for name in ["a.txt", "a.png", "a", "exe", "a.pdf"] {
            assert!(!runs(Path::new(name)), "{name}");
        }
        assert!(has_editor(Path::new("a.bat")));
        assert!(!has_editor(Path::new("a.exe")));
    }

    #[test]
    fn console_programs() {
        let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        assert!(is_console_program(&system.join(r"System32\cmd.exe")));
        assert!(!is_console_program(&system.join("explorer.exe")));
        assert!(!is_console_program(&system.join("win.ini")));
    }

    #[test]
    fn windows_suggests_programs() {
        let list = programs_for(Path::new(r"C:\x\a.txt"));
        assert!(!list.is_empty());
        assert!(
            list.iter()
                .all(|(id, name)| !id.is_empty() && !name.is_empty())
        );
        assert!(programs_for(Path::new("none")).is_empty());
    }

    #[test]
    fn what_cannot_be_started_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        // With a window Windows would tell, and wait for a click.
        let none = dir.path().join("none.exe");
        assert!(open_with("none", &none).is_err());
    }
}
