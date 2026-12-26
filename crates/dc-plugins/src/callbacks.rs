// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The functions a plugin calls back (upstream `ProcessDataProc*`,
//! `ChangeVolProc*` and `doublecmd/src/fdialogbox.pas`). They carry no
//! context, which is fine: the helper runs one call at a time.
//!
//! No panic may leave them: each body runs in [`guard`].

use std::{
    ffi::{CStr, c_char, c_void},
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
};

use crate::{
    abi::{self, ExtensionStartupInfo, MAX_PATH, PK_VOL_ASK},
    host,
    secret::Secret,
    wire::{Answer, Ask, RawText},
};

/// The longest wide string read from a plugin.
pub(crate) const MAX_WIDE: usize = 32768;

/// `f`, or `fallback` if it panics.
pub(crate) fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

/// A C string from a plugin; null is empty.
///
/// # Safety
/// `text` must be null or a terminated string.
pub(crate) unsafe fn bytes(text: *const c_char) -> Vec<u8> {
    if text.is_null() {
        return Vec::new();
    }
    // SAFETY: by the caller.
    unsafe { CStr::from_ptr(text) }.to_bytes().to_owned()
}

/// A UTF-16 string from a plugin, of at most `max` units; null is empty.
///
/// # Safety
/// `text` must be null, or point to `max` units or a terminated string.
pub(crate) unsafe fn wide(text: *const u16, max: usize) -> Vec<u16> {
    let mut units = Vec::new();
    while !text.is_null() && units.len() < max {
        // SAFETY: by the caller; the loop stops at the terminator.
        match unsafe { *text.add(units.len()) } {
            0 => break,
            unit => units.push(unit),
        }
    }
    units
}

/// As [`bytes`], for display.
///
/// # Safety
/// As [`bytes`].
pub(crate) unsafe fn text(text: *const c_char) -> String {
    // SAFETY: by the caller.
    String::from_utf8_lossy(&unsafe { bytes(text) }).into_owned()
}

/// The longest start of `text` with at most `max` bytes.
pub(crate) fn shorten(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// `ProcessDataProc`: 0 aborts. The name is not needed (and may be null).
pub unsafe extern "system" fn process_data(_: *const c_char, size: i32) -> i32 {
    guard(0, || host::progress(|step| step.add(size)).into())
}

/// `ProcessDataProcW`.
pub unsafe extern "system" fn process_data_w(_: *const u16, size: i32) -> i32 {
    guard(0, || host::progress(|step| step.add(size)).into())
}

/// Where the volume `path` is: `None` aborts, `Some(None)` is the same path.
fn volume(path: RawText, mode: i32) -> Option<Option<RawText>> {
    let ask = Ask::Volume {
        path: path.clone(),
        notify: mode != PK_VOL_ASK,
    };
    match host::ask(ask) {
        Some(Answer::Volume(Some(new))) if mode == PK_VOL_ASK && new != path => Some(Some(new)),
        Some(Answer::Volume(Some(_))) => Some(None),
        _ => None,
    }
}

/// `ChangeVolProc`: a new path replaces the old one in the plugin's array of
/// `MAX_PATH`. A longer one aborts; upstream cuts it off.
pub unsafe extern "system" fn change_vol(name: *mut c_char, mode: i32) -> i32 {
    guard(0, || {
        // SAFETY: the plugin passes a terminated string or null.
        let path = RawText::from_bytes(&unsafe { bytes(name) });
        let new = match volume(path, mode) {
            None => return 0,
            Some(None) => return 1,
            Some(Some(new)) => new,
        };
        let new = match new {
            RawText::Text(text) => text.into_bytes(),
            RawText::Bytes(bytes) => bytes,
            RawText::Wide(_) => return 0,
        };
        if name.is_null() || new.len() >= MAX_PATH || new.contains(&0) {
            return 0;
        }
        // SAFETY: the array holds `MAX_PATH` characters, checked above.
        unsafe {
            ptr::copy_nonoverlapping(new.as_ptr().cast(), name, new.len());
            *name.add(new.len()) = 0;
        }
        1
    })
}

/// `ChangeVolProcW`.
pub unsafe extern "system" fn change_vol_w(name: *mut u16, mode: i32) -> i32 {
    guard(0, || {
        // SAFETY: the plugin passes a terminated string or null.
        let path = unsafe { wide(name, MAX_WIDE) };
        let new = match volume(RawText::from_wide(&path), mode) {
            None => return 0,
            Some(None) => return 1,
            Some(Some(new)) => new,
        };
        let new: Vec<u16> = match new {
            RawText::Text(text) => text.encode_utf16().collect(),
            RawText::Wide(wide) => wide,
            RawText::Bytes(_) => return 0,
        };
        if name.is_null() || new.len() >= MAX_PATH || new.contains(&0) {
            return 0;
        }
        // SAFETY: the array holds `MAX_PATH` characters, checked above.
        unsafe {
            ptr::copy_nonoverlapping(new.as_ptr(), name, new.len());
            *name.add(new.len()) = 0;
        }
        1
    })
}

unsafe extern "system" fn input_box(
    caption: *const c_char,
    prompt: *const c_char,
    masked: i32,
    value: *mut c_char,
    max_len: i32,
) -> i32 {
    guard(0, || {
        let Ok(max_len @ 1..) = usize::try_from(max_len) else {
            return 0;
        };
        if value.is_null() {
            return 0;
        }
        // SAFETY: the plugin passes terminated strings or null.
        let ask = unsafe {
            Ask::Input {
                caption: text(caption),
                prompt: text(prompt),
                masked: masked != 0,
                value: Secret::new(text(value)),
            }
        };
        let Some(Answer::Text(Some(new))) = host::ask(ask) else {
            return 0;
        };
        // Upstream writes the terminator at `max_len`; C plugins may pass
        // the size of the array, so stay below it.
        let new = new.into_inner();
        let new = shorten(new.split('\0').next().unwrap_or_default(), max_len - 1);
        // SAFETY: `value` has room for `max_len` characters.
        unsafe {
            ptr::copy_nonoverlapping(new.as_ptr().cast(), value, new.len());
            *value.add(new.len()) = 0;
        }
        1
    })
}

/// The button that closing a message box stands for.
pub fn cancel_button(flags: i32) -> i32 {
    match flags & 0xf {
        abi::MB_OK => abi::ID_OK,
        abi::MB_ABORTRETRYIGNORE => abi::ID_ABORT,
        abi::MB_YESNO => abi::ID_NO,
        _ => abi::ID_CANCEL,
    }
}

unsafe extern "system" fn message_box(
    body: *const c_char,
    caption: *const c_char,
    flags: i32,
) -> i32 {
    guard(cancel_button(flags), || {
        // SAFETY: the plugin passes terminated strings or null.
        let ask = unsafe {
            Ask::Message {
                caption: text(caption),
                text: text(body),
                flags,
            }
        };
        match host::ask(ask) {
            Some(Answer::Button(button)) => button,
            _ => cancel_button(flags),
        }
    })
}

unsafe extern "system" fn msg_choice_box(
    body: *const c_char,
    caption: *const c_char,
    buttons: *const *const c_char,
    default: i32,
    on_close: i32,
) -> i32 {
    guard(on_close, || {
        let mut labels = Vec::new();
        if !buttons.is_null() {
            while labels.len() < 100 {
                // SAFETY: the plugin passes an array that ends with null,
                // where the loop stops.
                let label = unsafe { *buttons.add(labels.len()) };
                if label.is_null() {
                    break;
                }
                // SAFETY: a terminated string.
                labels.push(unsafe { text(label) });
            }
        }
        // SAFETY: the plugin passes terminated strings or null.
        let ask = unsafe {
            Ask::Choice {
                caption: text(caption),
                text: text(body),
                buttons: labels,
                default,
                on_close,
            }
        };
        match host::ask(ask) {
            Some(Answer::Button(button)) => button,
            _ => on_close,
        }
    })
}

// Dialogs made of Lazarus forms cannot be shown (ADR-000068): the user is
// told, the plugin gets "cancelled", and for the rest there is no such dialog
// or component.

fn no_dialog() {
    guard((), || {
        host::ask(Ask::Message {
            caption: String::new(),
            text: "The plugin wants to show a window of its own, which is not possible here."
                .into(),
            flags: abi::MB_OK,
        });
    });
}

unsafe extern "system" fn dialog_box_data(
    _: *const c_void,
    _: u32,
    _: Option<abi::DlgProc>,
) -> i32 {
    no_dialog();
    0
}

unsafe extern "system" fn dialog_box_file(_: *const c_char, _: Option<abi::DlgProc>) -> i32 {
    no_dialog();
    0
}

unsafe extern "system" fn dialog_box_param(
    _: *const c_void,
    _: u32,
    _: Option<abi::DlgProc>,
    _: u32,
    _: *mut c_void,
    _: *mut c_void,
) -> usize {
    no_dialog();
    0
}

unsafe extern "system" fn send_dlg_msg(
    _: usize,
    _: *const c_char,
    _: isize,
    _: isize,
    _: isize,
) -> isize {
    -1
}

unsafe extern "system" fn set_property(
    _: usize,
    _: *const c_char,
    _: *const c_char,
    _: *mut c_void,
    _: i32,
) -> isize {
    -1
}

unsafe extern "system" fn get_property(
    _: usize,
    _: *const c_char,
    _: *const c_char,
    _: *mut c_void,
    _: i32,
    _: i32,
) -> isize {
    -1
}

unsafe extern "system" fn create_component(
    _: usize,
    _: *const c_char,
    _: *const c_char,
    _: *const c_char,
    _: *mut c_void,
) -> usize {
    0
}

/// There are no translations: gives back the original.
unsafe extern "system" fn translate_string(
    _: *mut c_void,
    _: *const c_char,
    original: *const c_char,
    output: *mut c_char,
    out_len: i32,
) -> i32 {
    guard(0, || {
        let Ok(out_len @ 1..) = usize::try_from(out_len) else {
            return 0;
        };
        if output.is_null() {
            return 0;
        }
        // SAFETY: the plugin passes a terminated string or null.
        let original = unsafe { text(original) };
        let original = shorten(&original, out_len - 1);
        // SAFETY: `output` has room for `out_len` characters.
        unsafe {
            ptr::copy_nonoverlapping(original.as_ptr().cast(), output, original.len());
            *output.add(original.len()) = 0;
        }
        original.len() as i32
    })
}

/// What `ExtensionInitialize` gets (`InitializeExtension`). On the heap: it
/// is 64 KB, and the plugin may keep the pointer.
pub fn startup_info(plugin_dir: &[u8], config_dir: &[u8]) -> Box<ExtensionStartupInfo> {
    // SAFETY: zero is a valid value of every field: integers, null pointers
    // and `None` functions.
    let mut info = unsafe { Box::<ExtensionStartupInfo>::new_zeroed().assume_init() };
    let copy = |array: &mut [u8], text: &[u8]| {
        let len = text.len().min(array.len() - 1);
        array[..len].copy_from_slice(&text[..len]);
    };
    info.struct_size = size_of::<ExtensionStartupInfo>() as u32;
    copy(&mut info.plugin_dir, plugin_dir);
    copy(&mut info.plugin_conf_dir, config_dir);
    info.input_box = Some(input_box);
    info.message_box = Some(message_box);
    info.dialog_box_lfm = Some(dialog_box_data);
    info.dialog_box_lrs = Some(dialog_box_data);
    info.dialog_box_lfm_file = Some(dialog_box_file);
    info.send_dlg_msg = Some(send_dlg_msg);
    info.translate_string = Some(translate_string);
    info.version_api = abi::VERSION_API;
    info.msg_choice_box = Some(msg_choice_box);
    info.dialog_box_param = Some(dialog_box_param);
    info.set_property = Some(set_property);
    info.get_property = Some(get_property);
    info.create_component = Some(create_component);
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_a_message_box() {
        assert_eq!(cancel_button(abi::MB_OK | 0x10), abi::ID_OK);
        assert_eq!(cancel_button(abi::MB_OKCANCEL | 0x10), abi::ID_CANCEL);
        assert_eq!(cancel_button(abi::MB_YESNO | 0x100), abi::ID_NO);
        assert_eq!(cancel_button(abi::MB_YESNOCANCEL), abi::ID_CANCEL);
    }

    #[test]
    fn translation_keeps_the_original() {
        let mut out = [1 as c_char; 8];
        let original = c"Größe und mehr";
        // SAFETY: valid strings and the right length.
        let len = unsafe {
            translate_string(
                ptr::null_mut(),
                ptr::null(),
                original.as_ptr(),
                out.as_mut_ptr(),
                out.len() as i32,
            )
        };
        assert_eq!(len, 7);
        // SAFETY: just written.
        assert_eq!(unsafe { text(out.as_ptr()) }, "Größe");
    }

    #[test]
    fn every_function_is_there() {
        let info = startup_info(b"/p/", b"/c/");
        assert_eq!({ info.struct_size } as usize, size_of_val(&*info));
        assert!(info.plugin_dir.starts_with(b"/p/\0"));
        assert!({ info.translation }.is_null());
        assert!(
            { info.input_box }.is_some()
                && { info.message_box }.is_some()
                && { info.dialog_box_lfm }.is_some()
                && { info.dialog_box_lrs }.is_some()
                && { info.dialog_box_lfm_file }.is_some()
                && { info.send_dlg_msg }.is_some()
                && { info.translate_string }.is_some()
                && { info.msg_choice_box }.is_some()
                && { info.dialog_box_param }.is_some()
                && { info.set_property }.is_some()
                && { info.get_property }.is_some()
                && { info.create_component }.is_some()
        );
    }
}
