// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What only Windows needs for running other programs (ADR-000154): ending
//! one with all it started, and text in the system's old code pages.

use std::{os::windows::io::AsRawHandle as _, process::Child, ptr};

use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    Globalization::{
        GetLocaleInfoEx, LOCALE_IDEFAULTANSICODEPAGE, LOCALE_IDEFAULTCODEPAGE,
        LOCALE_RETURN_NUMBER, MultiByteToWideChar, WideCharToMultiByte,
    },
    System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
    },
};

/// A program we started and all it starts itself, except what asks to be on
/// its own (`CREATE_BREAKAWAY_FROM_JOB`). They end when this is dropped, so
/// also when this program ends in whatever way.
#[derive(Debug)]
pub struct Tree(HANDLE);

// SAFETY: a handle of the process, which any thread may use.
unsafe impl Send for Tree {}
// SAFETY: as above.
unsafe impl Sync for Tree {}

impl Tree {
    /// Call this right after starting `child`: what it started before stays
    /// out. `None` if the system refuses.
    pub fn of(child: &Child) -> Option<Self> {
        // SAFETY: no attributes and no name; the handle is closed on drop.
        let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if job.is_null() {
            return None;
        }
        let tree = Self(job);
        let limits = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        // SAFETY: both handles are open.
        let done = tree.limit(limits)
            && unsafe { AssignProcessToJobObject(tree.0, child.as_raw_handle()) } != 0;
        done.then_some(tree)
    }

    fn limit(&self, flags: u32) -> bool {
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = flags;
        // SAFETY: an open handle, and a structure of the size given.
        unsafe {
            SetInformationJobObject(
                self.0,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of_val(&info) as u32,
            ) != 0
        }
    }

    /// Ends all of them now.
    pub fn end(&self) {
        // SAFETY: an open handle.
        unsafe { TerminateJobObject(self.0, 1) };
    }

    /// Lets those that still run go on.
    pub fn release(self) {
        self.limit(JOB_OBJECT_LIMIT_BREAKAWAY_OK);
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        // SAFETY: ours, and not used again.
        unsafe { CloseHandle(self.0) };
    }
}

/// One of the two code pages the system has for programs without Unicode.
/// This program itself runs with UTF-8 (`dc-ui/build.rs`), so asking for
/// "the ANSI code page" would give that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodePage {
    /// Of programs with windows, and of most files.
    Ansi,
    /// Of programs for the console.
    Oem,
}

impl CodePage {
    fn number(self) -> u32 {
        let what = match self {
            Self::Ansi => LOCALE_IDEFAULTANSICODEPAGE,
            Self::Oem => LOCALE_IDEFAULTCODEPAGE,
        };
        // `LOCALE_NAME_SYSTEM_DEFAULT`
        let name: Vec<u16> = "!x-sys-default-locale\0".encode_utf16().collect();
        let mut number = 0u32;
        // SAFETY: a terminated name, and room for two units, which is what
        // a number takes.
        let units = unsafe {
            GetLocaleInfoEx(
                name.as_ptr(),
                what | LOCALE_RETURN_NUMBER,
                (&raw mut number).cast(),
                2,
            )
        };
        // Languages without one give 0 or 1.
        if units == 0 || number <= 1 {
            1252
        } else {
            number
        }
    }

    /// `bytes` as text: as UTF-8 if they are that, else in this code page.
    pub fn text(self, bytes: &[u8]) -> String {
        match std::str::from_utf8(bytes) {
            Ok(text) => text.to_owned(),
            Err(_) => decode(self.number(), bytes),
        }
    }

    /// `text` in this code page, with `?` for what it lacks.
    pub fn bytes(self, text: &str) -> Vec<u8> {
        encode(self.number(), text)
    }
}

fn decode(page: u32, bytes: &[u8]) -> String {
    let Ok(len) = i32::try_from(bytes.len()) else {
        return String::from_utf8_lossy(bytes).into_owned();
    };
    // A character takes at least one byte, and those of these code pages are
    // one unit each.
    let mut units = vec![0u16; bytes.len()];
    // SAFETY: both buffers have the lengths given.
    let count =
        unsafe { MultiByteToWideChar(page, 0, bytes.as_ptr(), len, units.as_mut_ptr(), len) };
    if count <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    String::from_utf16_lossy(&units[..count as usize])
}

fn encode(page: u32, text: &str) -> Vec<u8> {
    if text.is_ascii() {
        return text.as_bytes().to_owned();
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut bytes = vec![0u8; units.len() * 4];
    let (Ok(len), Ok(room)) = (i32::try_from(units.len()), i32::try_from(bytes.len())) else {
        return text.as_bytes().to_owned();
    };
    // SAFETY: both buffers have the lengths given; the system's own
    // replacement character is used.
    let count = unsafe {
        WideCharToMultiByte(
            page,
            0,
            units.as_ptr(),
            len,
            bytes.as_mut_ptr(),
            room,
            ptr::null(),
            ptr::null_mut(),
        )
    };
    bytes.truncate(usize::try_from(count).unwrap_or(0));
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    #[test]
    fn code_pages() {
        assert_eq!(decode(1252, b"\xe4.txt"), "ä.txt");
        assert_eq!(decode(850, b"\x84.txt"), "ä.txt");
        assert_eq!(encode(1252, "ä€"), b"\xe4\x80");
        assert_eq!(encode(850, "ä"), b"\x84");
        assert_eq!(CodePage::Oem.text("ä".as_bytes()), "ä");
        assert_eq!(CodePage::Ansi.bytes("abc"), b"abc");
        assert!(CodePage::Ansi.number() > 1 && CodePage::Oem.number() > 1);
    }

    /// A shell that does nothing for ever, and starts others for it.
    fn waiting() -> Child {
        Command::new("cmd")
            .args(["/D", "/C", "for /L %i in (0,0,1) do @cmd /D /C rem"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    }

    /// Whether it ends within ten seconds.
    fn ends(child: &mut Child) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if child.try_wait().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn a_tree_ends_with_its_handle() {
        let mut child = waiting();
        drop(Tree::of(&child).unwrap());
        assert!(ends(&mut child));
        let mut child = waiting();
        let tree = Tree::of(&child).unwrap();
        tree.end();
        assert!(ends(&mut child));
        let mut child = waiting();
        Tree::of(&child).unwrap().release();
        std::thread::sleep(Duration::from_millis(300));
        assert!(child.try_wait().unwrap().is_none());
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
