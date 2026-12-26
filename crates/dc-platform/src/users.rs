// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! User and group names for ids (upstream `UIDToStr` / `GIDToStr`,
//! `doublecmd/src/platform/unix/uusersgroups.pas`). The lookup can go
//! through NSS (LDAP, systemd-homed), so call it off the UI thread.

/// The name of user `uid`, if the system knows one.
pub fn user_name(uid: u32) -> Option<String> {
    imp::user_name(uid)
}

/// The name of group `gid`, if the system knows one.
pub fn group_name(gid: u32) -> Option<String> {
    imp::group_name(gid)
}

/// The id of the user called `name`, or that a number stands for.
pub fn user_id(name: &str) -> Option<u32> {
    imp::user_id(name).or_else(|| name.parse().ok())
}

/// The id of the group called `name`, or that a number stands for.
pub fn group_id(name: &str) -> Option<u32> {
    imp::group_id(name).or_else(|| name.parse().ok())
}

/// The user id this process runs as.
pub fn current_uid() -> Option<u32> {
    imp::current_uid()
}

#[cfg(unix)]
mod imp {
    use std::ffi::CStr;

    /// The name a record points to.
    fn lookup<T>(
        call: impl Fn(*mut T, *mut libc::c_char, usize, *mut *mut T) -> libc::c_int,
        name: impl Fn(&T) -> *const libc::c_char,
    ) -> Option<String> {
        find(call, |record| {
            // SAFETY: the name field of a filled record is a valid
            // NUL-terminated string inside the buffer, which is still alive
            // here.
            let name = unsafe { CStr::from_ptr(name(record)) };
            name.to_string_lossy().into_owned()
        })
    }

    /// Calls a `get*_r` lookup with a growing buffer; `read` gets the filled
    /// record.
    fn find<T, R>(
        call: impl Fn(*mut T, *mut libc::c_char, usize, *mut *mut T) -> libc::c_int,
        read: impl Fn(&T) -> R,
    ) -> Option<R> {
        let mut size = 1024;
        loop {
            let mut buffer = vec![0 as libc::c_char; size];
            let mut record = std::mem::MaybeUninit::<T>::uninit();
            let mut result: *mut T = std::ptr::null_mut();
            let rc = call(record.as_mut_ptr(), buffer.as_mut_ptr(), size, &mut result);
            if rc == libc::ERANGE && size < 1 << 20 {
                size *= 4;
                continue;
            }
            if rc != 0 || result.is_null() {
                return None;
            }
            // SAFETY: a zero return with a non-null `result` means the
            // call filled `record`, whose strings point into `buffer`,
            // which is still alive here.
            let record = unsafe { record.assume_init_ref() };
            return Some(read(record));
        }
    }

    pub fn user_name(uid: u32) -> Option<String> {
        lookup(
            // SAFETY: all pointers are valid for the call: a record slot,
            // a buffer of `len` bytes and a result slot.
            |record, buffer, len, result| unsafe {
                libc::getpwuid_r(uid, record, buffer, len, result)
            },
            |record: &libc::passwd| record.pw_name,
        )
    }

    pub fn group_name(gid: u32) -> Option<String> {
        lookup(
            // SAFETY: as in `user_name`.
            |record, buffer, len, result| unsafe {
                libc::getgrgid_r(gid, record, buffer, len, result)
            },
            |record: &libc::group| record.gr_name,
        )
    }

    pub fn user_id(name: &str) -> Option<u32> {
        let name = std::ffi::CString::new(name).ok()?;
        find(
            // SAFETY: as in `user_name`, with a terminated name.
            |record, buffer, len, result| unsafe {
                libc::getpwnam_r(name.as_ptr(), record, buffer, len, result)
            },
            |record: &libc::passwd| record.pw_uid,
        )
    }

    pub fn group_id(name: &str) -> Option<u32> {
        let name = std::ffi::CString::new(name).ok()?;
        find(
            // SAFETY: as above.
            |record, buffer, len, result| unsafe {
                libc::getgrnam_r(name.as_ptr(), record, buffer, len, result)
            },
            |record: &libc::group| record.gr_gid,
        )
    }

    pub fn current_uid() -> Option<u32> {
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        Some(unsafe { libc::geteuid() })
    }
}

#[cfg(not(unix))]
mod imp {
    pub fn user_name(_: u32) -> Option<String> {
        None
    }
    pub fn group_name(_: u32) -> Option<String> {
        None
    }
    pub fn user_id(_: &str) -> Option<u32> {
        None
    }
    pub fn group_id(_: &str) -> Option<u32> {
        None
    }
    pub fn current_uid() -> Option<u32> {
        None
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn root_is_known_and_unknown_ids_are_none() {
        assert_eq!(user_name(0).as_deref(), Some("root"));
        assert!(group_name(0).is_some());
        assert_eq!(user_name(4_000_000_123), None);
        assert!(current_uid().is_some());
        assert_eq!(user_id("root"), Some(0));
        assert_eq!(user_id("1234"), Some(1234));
        assert_eq!(user_id("no such user"), None);
        assert_eq!(group_id(&group_name(0).unwrap()), Some(0));
    }
}
