// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The functions a file system plugin calls back (upstream
//! `MainProgressProc`, `MainLogProc`, `MainRequestProc` and `CryptProc`,
//! `doublecmd/src/filesources/wfxplugin/uwfxpluginfilesource.pas`). The
//! numbers they are called with do not matter: a helper has one plugin.
//!
//! No panic may leave them: each body runs in [`guard`].

use std::{
    ffi::{c_char, c_int},
    ptr,
};

use crate::{
    abi::{ID_OK, ID_YES, MB_OK, MB_OKCANCEL, MB_YESNO},
    callbacks::{MAX_WIDE, bytes, guard, shorten, text, wide},
    host,
    secret::Secret,
    wfx::{
        abi::*,
        passwords::{Mode, Outcome, Request},
    },
    wire::{Answer, Ask},
};

/// 1 aborts. The names are not used (and may be null).
fn report(percent: c_int) -> c_int {
    guard(1, || {
        let percent = percent.clamp(0, 100) as u8;
        let go = host::progress(|step| {
            step.file_percent = Some(step.file_percent.map_or(percent, |p| p.max(percent)));
        });
        (!go).into()
    })
}

pub unsafe extern "system" fn progress(
    _: i32,
    _: *const c_char,
    _: *const c_char,
    percent: i32,
) -> i32 {
    report(percent)
}

pub unsafe extern "system" fn progress_w(
    _: i32,
    _: *const u16,
    _: *const u16,
    percent: i32,
) -> i32 {
    report(percent)
}

pub unsafe extern "system" fn log(_: i32, kind: i32, message: *const c_char) {
    // SAFETY: the plugin passes a terminated string or null.
    guard((), || host::log(kind, unsafe { text(message) }));
}

pub unsafe extern "system" fn log_w(_: i32, kind: i32, message: *const u16) {
    // SAFETY: as above.
    guard((), || host::log(kind, unsafe { wide_text(message) }));
}

/// A UTF-16 string for display.
///
/// # Safety
/// `text` must be null or a terminated string.
unsafe fn wide_text(text: *const u16) -> String {
    // SAFETY: by the caller.
    String::from_utf16_lossy(&unsafe { wide(text, MAX_WIDE) })
}

/// What a request without a text asks for.
fn default_prompt(kind: i32) -> &'static str {
    match kind {
        RT_USER_NAME => "User name:",
        RT_PASSWORD => "Password:",
        RT_ACCOUNT => "Account:",
        RT_USER_NAME_FIREWALL => "User name (firewall):",
        RT_PASSWORD_FIREWALL => "Password (firewall):",
        RT_TARGET_DIR => "Target path:",
        RT_URL => "URL:",
        _ => "",
    }
}

/// What came of a request.
enum Reply {
    No,
    Yes,
    Text(Secret),
}

/// Asks; `value` is the text to start with.
fn ask(kind: i32, title: String, body: String, value: impl FnOnce() -> String) -> Reply {
    let buttons = match kind {
        RT_MSG_OK => Some((MB_OK, ID_OK)),
        RT_MSG_YES_NO => Some((MB_YESNO, ID_YES)),
        RT_MSG_OK_CANCEL => Some((MB_OKCANCEL, ID_OK)),
        RT_OTHER..=RT_URL => None,
        _ => return Reply::No,
    };
    if let Some((flags, yes)) = buttons {
        let ask = Ask::Message {
            caption: title,
            text: body,
            flags,
        };
        return match host::ask(ask) {
            Some(Answer::Button(button)) if button == yes => Reply::Yes,
            _ => Reply::No,
        };
    }
    let ask = Ask::Input {
        caption: title,
        prompt: if body.is_empty() {
            default_prompt(kind).to_owned()
        } else {
            body
        },
        masked: matches!(kind, RT_PASSWORD | RT_PASSWORD_FIREWALL),
        value: Secret::new(value()),
    };
    match host::ask(ask) {
        Some(Answer::Text(Some(text))) => Reply::Text(text),
        _ => Reply::No,
    }
}

/// Writes `text` with its terminator into an array of `max_len` characters,
/// shortened if it must be; `false` if it was.
///
/// # Safety
/// `array` must be null or have room for `max_len` characters.
unsafe fn put(text: &str, array: *mut c_char, max_len: i32) -> bool {
    let text = text.split('\0').next().unwrap_or_default();
    let Ok(max_len @ 1..) = usize::try_from(max_len) else {
        return false;
    };
    if array.is_null() {
        return false;
    }
    let short = shorten(text, max_len - 1);
    // SAFETY: by the caller; the text and the terminator fit.
    unsafe {
        ptr::copy_nonoverlapping(short.as_ptr().cast(), array, short.len());
        *array.add(short.len()) = 0;
    }
    short.len() == text.len()
}

/// [`put`] in UTF-16.
///
/// # Safety
/// As [`put`].
unsafe fn put_w(text: &str, array: *mut u16, max_len: i32) -> bool {
    let text = text.split('\0').next().unwrap_or_default();
    let Ok(max_len @ 1..) = usize::try_from(max_len) else {
        return false;
    };
    if array.is_null() {
        return false;
    }
    let mut units = Vec::new();
    let mut whole = true;
    for c in text.chars() {
        if units.len() + c.len_utf16() >= max_len {
            whole = false;
            break;
        }
        units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
    }
    units.push(0);
    // SAFETY: by the caller; `units` is not longer than `max_len`.
    unsafe { ptr::copy_nonoverlapping(units.as_ptr(), array, units.len()) };
    whole
}

/// The text in an array of `max_len` characters, which need not have a
/// terminator.
///
/// # Safety
/// `array` must be null, or hold `max_len` characters or a terminated string.
unsafe fn get(array: *const c_char, max_len: i32) -> String {
    let max_len = usize::try_from(max_len).unwrap_or(0);
    let mut bytes = Vec::new();
    while !array.is_null() && bytes.len() < max_len {
        // SAFETY: by the caller; the loop stops at the terminator.
        match unsafe { *array.add(bytes.len()) } as u8 {
            0 => break,
            byte => bytes.push(byte),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

pub unsafe extern "system" fn request(
    _: i32,
    kind: i32,
    title: *const c_char,
    body: *const c_char,
    returned: *mut c_char,
    max_len: i32,
) -> i32 {
    guard(0, || {
        // SAFETY: the plugin passes terminated strings or null, and the size
        // of its array.
        unsafe {
            match ask(kind, text(title), text(body), || get(returned, max_len)) {
                Reply::No => 0,
                Reply::Yes => 1,
                Reply::Text(new) => {
                    put(new.expose(), returned, max_len);
                    1
                }
            }
        }
    })
}

pub unsafe extern "system" fn request_w(
    _: i32,
    kind: i32,
    title: *const u16,
    body: *const u16,
    returned: *mut u16,
    max_len: i32,
) -> i32 {
    guard(0, || {
        // SAFETY: as above.
        unsafe {
            let value = || {
                let max_len = usize::try_from(max_len).unwrap_or(0);
                String::from_utf16_lossy(&wide(returned, max_len))
            };
            match ask(kind, wide_text(title), wide_text(body), value) {
                Reply::No => 0,
                Reply::Yes => 1,
                Reply::Text(new) => {
                    put_w(new.expose(), returned, max_len);
                    1
                }
            }
        }
    })
}

/// Has the app do something with a password; `put` takes a loaded one and
/// says whether it fitted.
fn crypt(
    mode: i32,
    connection: String,
    password: impl FnOnce() -> String,
    put: impl FnOnce(&Secret) -> bool,
) -> i32 {
    let mode = match mode {
        FS_CRYPT_SAVE_PASSWORD => Mode::Save,
        FS_CRYPT_LOAD_PASSWORD => Mode::Load,
        FS_CRYPT_LOAD_PASSWORD_NO_UI => Mode::LoadNoUi,
        FS_CRYPT_COPY_PASSWORD => Mode::Copy,
        FS_CRYPT_MOVE_PASSWORD => Mode::Move,
        FS_CRYPT_DELETE_PASSWORD => Mode::Delete,
        _ => return FS_FILE_NOTSUPPORTED,
    };
    let request = Request {
        mode,
        connection,
        password: match mode {
            Mode::Save | Mode::Copy | Mode::Move => Secret::new(password()),
            _ => Secret::default(),
        },
    };
    match host::ask(Ask::Password(request)) {
        Some(Answer::Password(Outcome::Done(Some(password)))) if put(&password) => FS_FILE_OK,
        // Half a password is of no use.
        Some(Answer::Password(Outcome::Done(Some(_)))) => FS_FILE_READERROR,
        Some(Answer::Password(Outcome::Done(None))) => FS_FILE_OK,
        Some(Answer::Password(Outcome::NotFound)) => FS_FILE_NOTFOUND,
        Some(Answer::Password(Outcome::NotSupported)) => FS_FILE_NOTSUPPORTED,
        Some(Answer::Password(Outcome::WriteFailed)) => FS_FILE_WRITEERROR,
        _ => FS_FILE_READERROR,
    }
}

pub unsafe extern "system" fn crypt_proc(
    _: i32,
    _: i32,
    mode: i32,
    connection: *const c_char,
    password: *mut c_char,
    max_len: i32,
) -> i32 {
    guard(FS_FILE_READERROR, || {
        // SAFETY: the plugin passes terminated strings or null, and the size
        // of its array when a password is to be put there.
        unsafe {
            crypt(
                mode,
                text(connection),
                || String::from_utf8_lossy(&bytes(password)).into_owned(),
                |new| put(new.expose(), password, max_len),
            )
        }
    })
}

pub unsafe extern "system" fn crypt_proc_w(
    _: i32,
    _: i32,
    mode: i32,
    connection: *const u16,
    password: *mut u16,
    max_len: i32,
) -> i32 {
    guard(FS_FILE_READERROR, || {
        // SAFETY: as above.
        unsafe {
            crypt(
                mode,
                wide_text(connection),
                || wide_text(password),
                |new| put_w(new.expose(), password, max_len),
            )
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_fit_their_array() {
        let mut array = [1 as c_char; 5];
        // SAFETY: the array has that size.
        unsafe {
            assert!(!put("aäöü", array.as_mut_ptr(), 5));
            assert_eq!(get(array.as_ptr(), 5), "aä");
            assert!(put("abcd", array.as_mut_ptr(), 5));
            assert_eq!(get(array.as_ptr(), 3), "abc", "no terminator in there");
            assert!(!put("x", ptr::null_mut(), 5));
            assert!(!put("x", array.as_mut_ptr(), 0));
            assert!(!put("x", array.as_mut_ptr(), -1));
        }
        let mut array = [1u16; 4];
        // SAFETY: as above.
        unsafe {
            // The pair does not fit and is not split.
            assert!(!put_w("ab\u{1f600}", array.as_mut_ptr(), 4));
            assert_eq!(array, [97, 98, 0, 1]);
            assert!(put_w("a\u{1f600}", array.as_mut_ptr(), 4));
            assert_eq!(wide(array.as_ptr(), 4).len(), 3);
        }
    }
}
