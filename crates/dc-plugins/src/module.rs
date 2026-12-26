// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A loaded WCX plugin (upstream `TWcxModule`, `doublecmd/src/uwcxmodule.pas`,
//! and `TDcxModule`, `doublecmd/src/uextension.pas`). Only ever used in the
//! helper process.

use std::{
    ffi::{CString, OsStr, c_char},
    path::{Path, PathBuf},
    ptr,
};

use libloading::Library;

use crate::{
    abi::{
        self, ArcHandle, E_NOT_SUPPORTED, E_SUCCESS, INVALID_HANDLE, PK_EXTRACT, PK_SKIP, PK_TEST,
    },
    callbacks,
    header::HeaderBuffer,
    wire::{Failure, Header, Loaded, Pack, Process, RawText},
};

/// The functions of a plugin. Which of an ANSI and a Unicode function is
/// used is decided per call: the Unicode one if there is one.
pub struct Module {
    open: Option<abi::OpenArchive>,
    open_w: Option<abi::OpenArchiveW>,
    read: Option<abi::ReadHeader>,
    read_ex: Option<abi::ReadHeader>,
    read_ex_w: Option<abi::ReadHeader>,
    process: Option<abi::ProcessFile>,
    process_w: Option<abi::ProcessFileW>,
    close: abi::CloseArchive,
    pack: Option<abi::PackFiles>,
    pack_w: Option<abi::PackFilesW>,
    delete: Option<abi::DeleteFiles>,
    delete_w: Option<abi::DeleteFilesW>,
    set_change_vol: Option<abi::SetChangeVolProc>,
    set_change_vol_w: Option<abi::SetChangeVolProcW>,
    set_process_data: Option<abi::SetProcessDataProc>,
    set_process_data_w: Option<abi::SetProcessDataProcW>,
    can_handle: Option<abi::CanYouHandleThisFile>,
    can_handle_w: Option<abi::CanYouHandleThisFileW>,
    finalize: Option<abi::ExtensionFinalize>,
    loaded: Loaded,
    buffer: HeaderBuffer,
}

/// The function `name`, if the library has it.
///
/// # Safety
/// `T` must be the type of that function.
pub(crate) unsafe fn symbol<T: Copy>(library: &Library, name: &str) -> Option<T> {
    // SAFETY: the caller vouches for the type. The library is never
    // unloaded, so the copied pointer stays valid.
    unsafe { library.get::<T>(name.as_bytes()).ok().map(|s| *s) }
}

fn has(library: &Library, names: [&str; 2]) -> bool {
    names.iter().any(|name| {
        // SAFETY: only looked up, never called.
        unsafe { symbol::<abi::GetFlags>(library, name) }.is_some()
    })
}

/// `path` for an ANSI function: its bytes on Unix. On Windows it is UTF-8,
/// which is what "ANSI" means in this program (`dc-ui/build.rs`).
fn ansi(path: &Path) -> Result<CString, Failure> {
    #[cfg(unix)]
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
    #[cfg(not(unix))]
    let bytes = path.to_str().unwrap_or_default().replace('/', "\\");
    CString::new(bytes).map_err(|_| Failure::Path(RawText::from_path(path)))
}

/// `path` as UTF-16 with a terminator. Unix paths that are not UTF-8 have no
/// such form.
fn wide(path: &Path) -> Result<Vec<u16>, Failure> {
    let text: &OsStr = path.as_os_str();
    #[cfg(windows)]
    let units: Option<Vec<u16>> =
        // Our own parts are often joined with `/`.
        Some(
            std::os::windows::ffi::OsStrExt::encode_wide(text)
                .map(|unit| if unit == u16::from(b'/') { b'\\'.into() } else { unit })
                .collect(),
        );
    #[cfg(not(windows))]
    let units: Option<Vec<u16>> = text.to_str().map(|text| text.encode_utf16().collect());
    match units {
        Some(mut units) if !units.contains(&0) => {
            units.push(0);
            Ok(units)
        }
        _ => Err(Failure::Path(RawText::from_path(path))),
    }
}

/// `text` for an ANSI function, without a terminator. A null character would
/// end it early, and an empty name a list.
pub(crate) fn ansi_text(text: &RawText) -> Result<Vec<u8>, Failure> {
    let bytes = match text {
        RawText::Text(text) => text.as_bytes(),
        RawText::Bytes(bytes) => bytes,
        RawText::Wide(_) => &[],
    };
    if bytes.is_empty() || bytes.contains(&0) {
        return Err(Failure::Path(text.clone()));
    }
    Ok(bytes.to_owned())
}

/// The same for a Unicode function.
pub(crate) fn wide_text(text: &RawText) -> Result<Vec<u16>, Failure> {
    let units: Vec<u16> = match text {
        RawText::Text(text) => text.encode_utf16().collect(),
        RawText::Wide(units) => units.clone(),
        RawText::Bytes(_) => Vec::new(),
    };
    if units.is_empty() || units.contains(&0) {
        return Err(Failure::Path(text.clone()));
    }
    Ok(units)
}

/// `names` as plugins take them: each with a terminator, and one more at the
/// end.
fn list<C: Default>(
    names: &[RawText],
    convert: impl Fn(&RawText) -> Result<Vec<C>, Failure>,
) -> Result<Vec<C>, Failure> {
    let mut list = Vec::new();
    for name in names {
        list.extend(convert(name)?);
        list.push(C::default());
    }
    list.push(C::default());
    Ok(list)
}

/// Copies `text` into a C array, shortened to fit with its terminator.
pub(crate) fn fill(array: &mut [u8], text: &[u8]) {
    let len = text.len().min(array.len() - 1);
    array[..len].copy_from_slice(&text[..len]);
    array[len..].fill(0);
}

/// A directory as plugins expect it: with a separator at the end.
pub(crate) fn dir_text(dir: &Path) -> Vec<u8> {
    dir.join("").into_os_string().into_encoded_bytes()
}

/// Set for plugins that came with another file manager: its folder
/// (`7z.dll` is looked for there, `SevenZipFunc.pas`).
#[cfg(windows)]
pub(crate) const COMMANDER_PATH: &str = "COMMANDER_PATH";

/// Loads the library at `path`; also gives its absolute path.
pub(crate) fn load_library(path: &Path) -> Result<(PathBuf, Library), Failure> {
    // A path without a separator would be searched for by the system.
    let path = std::path::absolute(path).map_err(|err| Failure::Load(err.to_string()))?;
    #[cfg(windows)]
    if let Some(dir) = std::env::var_os(COMMANDER_PATH)
        && let Ok(dir) = wide(Path::new(&dir))
    {
        // SAFETY: a terminated string.
        unsafe {
            windows_sys::Win32::System::LibraryLoader::SetDllDirectoryW(dir.as_ptr());
        }
    }
    // SAFETY: loading runs the library's initialisation; that is what the
    // user asked for by configuring the plugin, and why this is done in a
    // process of its own.
    let load = |path: &Path| unsafe { open_library(path) };
    let result = load(&path);
    // Plugins for Total Commander come in pairs, `x.wcx` for 32 bits beside
    // `x.wcx64`, and lists name the first.
    #[cfg(windows)]
    if let Err(err) = &result
        && is_other_machine(err)
    {
        let mut other = path.clone().into_os_string();
        other.push("64");
        let other = PathBuf::from(other);
        return match load(&other) {
            Ok(library) => Ok((other, library)),
            Err(_) => Err(Failure::Load(
                "it is not a plugin for 64-bit Windows; its author may offer one that ends in 64"
                    .into(),
            )),
        };
    }
    let library = result.map_err(|err| {
        Failure::Load(std::error::Error::source(&err).map_or(err.to_string(), |e| e.to_string()))
    })?;
    Ok((path, library))
}

/// # Safety
/// As [`Library::new`].
#[cfg(not(windows))]
unsafe fn open_library(path: &Path) -> Result<Library, libloading::Error> {
    // SAFETY: by the caller.
    unsafe { Library::new(path) }
}

/// Libraries that belong to a plugin are beside it, not beside our program.
///
/// # Safety
/// As [`Library::new`].
#[cfg(windows)]
unsafe fn open_library(path: &Path) -> Result<Library, libloading::Error> {
    use libloading::os::windows::{LOAD_WITH_ALTERED_SEARCH_PATH, Library as System};
    // SAFETY: by the caller.
    unsafe { System::load_with_flags(path, LOAD_WITH_ALTERED_SEARCH_PATH) }.map(Into::into)
}

/// `ERROR_BAD_EXE_FORMAT`: a library for another processor.
#[cfg(windows)]
fn is_other_machine(err: &libloading::Error) -> bool {
    std::error::Error::source(err)
        .and_then(|err| err.downcast_ref::<std::io::Error>())
        .is_some_and(|err| err.raw_os_error() == Some(193))
}

/// `ExtensionInitialize`, if the library at `path` has it.
pub(crate) fn initialize_extension(library: &Library, path: &Path, config_dir: &Path) {
    // SAFETY: the type is that of the SDK for this name.
    let initialize = unsafe { symbol::<abi::ExtensionInitialize>(library, "ExtensionInitialize") };
    if let Some(initialize) = initialize {
        let dir = path.parent().unwrap_or(Path::new(""));
        let info = callbacks::startup_info(&dir_text(dir), &dir_text(config_dir));
        // SAFETY: a valid structure that lives as long as the process.
        unsafe { initialize(Box::into_raw(info)) };
    }
}

impl Module {
    /// Loads `path` by upstream's rules (`TWcxModule.LoadModule`): either
    /// the ANSI or the Unicode set of `OpenArchive`, `ReadHeader` and
    /// `ProcessFile` must be complete, and there must be a `CloseArchive`.
    pub fn load(path: &Path, config_dir: &Path) -> Result<Self, Failure> {
        let (path, library) = load_library(path)?;
        // SAFETY: the types are those of the SDK for these names.
        let mut module = unsafe {
            let get = &library;
            let Some(close) = symbol(get, "CloseArchive") else {
                return Err(Failure::Load("not a WCX plugin".into()));
            };
            Self {
                open: symbol(get, "OpenArchive"),
                open_w: symbol(get, "OpenArchiveW"),
                read: symbol(get, "ReadHeader"),
                read_ex: symbol(get, "ReadHeaderEx"),
                read_ex_w: symbol(get, "ReadHeaderExW"),
                process: symbol(get, "ProcessFile"),
                process_w: symbol(get, "ProcessFileW"),
                close,
                pack: symbol(get, "PackFiles"),
                pack_w: symbol(get, "PackFilesW"),
                delete: symbol(get, "DeleteFiles"),
                delete_w: symbol(get, "DeleteFilesW"),
                set_change_vol: symbol(get, "SetChangeVolProc"),
                set_change_vol_w: symbol(get, "SetChangeVolProcW"),
                set_process_data: symbol(get, "SetProcessDataProc"),
                set_process_data_w: symbol(get, "SetProcessDataProcW"),
                can_handle: symbol(get, "CanYouHandleThisFile"),
                can_handle_w: symbol(get, "CanYouHandleThisFileW"),
                finalize: symbol(get, "ExtensionFinalize"),
                loaded: Loaded {
                    caps: 0,
                    background: 0,
                    pack: has(get, ["PackFiles", "PackFilesW"]),
                    delete: has(get, ["DeleteFiles", "DeleteFilesW"]),
                    configure: has(get, ["ConfigurePacker", "ConfigurePacker"]),
                },
                buffer: HeaderBuffer::new(),
            }
        };
        let ansi_set = module.open.is_some() && module.read.is_some() && module.process.is_some();
        if !ansi_set {
            (module.open, module.read, module.process) = (None, None, None);
            if module.open_w.is_none() || module.read_ex_w.is_none() || module.process_w.is_none() {
                return Err(Failure::Load("not a WCX plugin".into()));
            }
        }
        module.initialize(&library, &path, config_dir);
        // Never unloaded: libraries with threads or exit handlers of their
        // own do not survive it, and the process ends soon anyway.
        std::mem::forget(library);
        Ok(module)
    }

    fn initialize(&mut self, library: &Library, path: &Path, config_dir: &Path) {
        // SAFETY: the types are those of the SDK for these names.
        let (set_params, caps, background) = unsafe {
            (
                symbol::<abi::PackSetDefaultParams>(library, "PackSetDefaultParams"),
                symbol::<abi::GetFlags>(library, "GetPackerCaps"),
                symbol::<abi::GetFlags>(library, "GetBackgroundFlags"),
            )
        };
        if let Some(set_params) = set_params {
            let mut params = abi::PackDefaultParams {
                size: size_of::<abi::PackDefaultParams>() as i32,
                version_low: 22,
                version_high: 2,
                default_ini_name: [0; abi::MAX_PATH],
            };
            let ini = config_dir.join("wcx.ini").into_os_string();
            fill(&mut params.default_ini_name, ini.as_encoded_bytes());
            // Not on the stack, should the plugin keep the pointer.
            let params = Box::leak(Box::new(params));
            // SAFETY: a valid structure that lives as long as the process.
            unsafe { set_params(params) };
        }
        if let Some(background) = background {
            // SAFETY: the function takes nothing.
            self.loaded.background = unsafe { background() };
        }
        initialize_extension(library, path, config_dir);
        if let Some(caps) = caps {
            // SAFETY: the function takes nothing.
            self.loaded.caps = unsafe { caps() };
        }
    }

    pub fn loaded(&self) -> Loaded {
        self.loaded
    }

    /// `WcxCanYouHandleThisFile`: a plugin that cannot tell says yes.
    pub fn can_handle(&self, file: &Path) -> Result<bool, Failure> {
        let result = if let Some(can_handle) = self.can_handle_w {
            let file = wide(file)?;
            // SAFETY: a terminated string that outlives the call.
            unsafe { can_handle(file.as_ptr()) }
        } else if let Some(can_handle) = self.can_handle {
            let file = ansi(file)?;
            // SAFETY: as above.
            unsafe { can_handle(file.as_ptr()) }
        } else {
            1
        };
        Ok(result & 0xff != 0)
    }

    /// `OpenArchiveHandle`, then the callbacks are set.
    pub fn open(&self, archive: &Path, mode: i32) -> Result<ArcHandle, Failure> {
        fn data<C>(name: *const C, mode: i32) -> abi::OpenArchiveData<C> {
            abi::OpenArchiveData {
                arc_name: name,
                open_mode: mode,
                open_result: 0,
                cmt_buf: ptr::null_mut(),
                cmt_buf_size: 0,
                cmt_size: 0,
                cmt_state: 0,
            }
        }
        let (handle, result) = if let Some(open) = self.open_w {
            let name = wide(archive)?;
            let mut data = data(name.as_ptr(), mode);
            // SAFETY: `data` is valid in both layouts, its string is
            // terminated, and both outlive the call.
            (unsafe { open(&mut data) }, data.open_result)
        } else if let Some(open) = self.open {
            let name = ansi(archive)?;
            let mut data = data(name.as_ptr(), mode);
            // SAFETY: as above.
            (unsafe { open(&mut data) }, data.open_result)
        } else {
            (0, E_NOT_SUPPORTED)
        };
        if handle == 0 {
            return Err(Failure::Code(result));
        }
        self.set_callbacks(handle);
        Ok(handle)
    }

    /// For the open archive `handle`, or with [`INVALID_HANDLE`] for packing
    /// and deleting.
    fn set_callbacks(&self, handle: ArcHandle) {
        // SAFETY: `handle` is one of these two, and the callbacks are
        // functions of this program with the SDK's types.
        unsafe {
            if let Some(set) = self.set_change_vol_w {
                set(handle, Some(callbacks::change_vol_w));
            }
            if let Some(set) = self.set_change_vol {
                set(handle, Some(callbacks::change_vol));
            }
            if let Some(set) = self.set_process_data_w {
                set(handle, Some(callbacks::process_data_w));
            }
            if let Some(set) = self.set_process_data {
                set(handle, Some(callbacks::process_data));
            }
        }
    }

    /// `WcxPackFiles`. Nothing is called if one of the names cannot be given
    /// to the plugin.
    pub fn pack(&self, call: &Pack) -> Result<i32, Failure> {
        let one = std::slice::from_ref;
        if let Some(pack) = self.pack_w {
            let mut archive = list(one(&call.archive), wide_text)?;
            let mut sub_path = match &call.sub_path {
                Some(path) => Some(list(one(path), wide_text)?),
                None => None,
            };
            let mut source = list(one(&call.source), wide_text)?;
            let mut names = list(&call.names, wide_text)?;
            self.set_callbacks(INVALID_HANDLE);
            // SAFETY: terminated strings and a terminated list that outlive
            // the call.
            Ok(unsafe {
                pack(
                    archive.as_mut_ptr(),
                    sub_path
                        .as_mut()
                        .map_or(ptr::null_mut(), |p| p.as_mut_ptr()),
                    source.as_mut_ptr(),
                    names.as_mut_ptr(),
                    call.flags,
                )
            })
        } else if let Some(pack) = self.pack {
            let mut archive = list(one(&call.archive), ansi_text)?;
            let mut sub_path = match &call.sub_path {
                Some(path) => Some(list(one(path), ansi_text)?),
                None => None,
            };
            let mut source = list(one(&call.source), ansi_text)?;
            let mut names = list(&call.names, ansi_text)?;
            self.set_callbacks(INVALID_HANDLE);
            // SAFETY: as above.
            Ok(unsafe {
                pack(
                    archive.as_mut_ptr().cast(),
                    sub_path
                        .as_mut()
                        .map_or(ptr::null_mut(), |p| p.as_mut_ptr().cast()),
                    source.as_mut_ptr().cast(),
                    names.as_mut_ptr().cast(),
                    call.flags,
                )
            })
        } else {
            Ok(E_NOT_SUPPORTED)
        }
    }

    /// `WcxDeleteFiles`.
    pub fn delete(&self, archive: &RawText, names: &[RawText]) -> Result<i32, Failure> {
        let archive = std::slice::from_ref(archive);
        if let Some(delete) = self.delete_w {
            let mut archive = list(archive, wide_text)?;
            let mut names = list(names, wide_text)?;
            self.set_callbacks(INVALID_HANDLE);
            // SAFETY: a terminated string and a terminated list that outlive
            // the call.
            Ok(unsafe { delete(archive.as_mut_ptr(), names.as_mut_ptr()) })
        } else if let Some(delete) = self.delete {
            let mut archive = list(archive, ansi_text)?;
            let mut names = list(names, ansi_text)?;
            self.set_callbacks(INVALID_HANDLE);
            // SAFETY: as above.
            Ok(unsafe { delete(archive.as_mut_ptr().cast(), names.as_mut_ptr().cast()) })
        } else {
            Ok(E_NOT_SUPPORTED)
        }
    }

    /// The next header (`ReadWCXHeader`), or the code that ends them.
    pub fn read_header(&mut self, handle: ArcHandle) -> Result<Header, i32> {
        let decode: fn(&HeaderBuffer) -> Header;
        let read;
        if let Some(f) = self.read_ex_w {
            (read, decode) = (f, HeaderBuffer::ex_wide);
        } else if let Some(f) = self.read_ex {
            (read, decode) = (f, HeaderBuffer::ex);
        } else if let Some(f) = self.read {
            (read, decode) = (f, HeaderBuffer::plain);
        } else {
            return Err(E_NOT_SUPPORTED);
        }
        // SAFETY: `handle` is open; the buffer is zeroed and larger than any
        // header structure in any layout.
        match unsafe { read(handle, self.buffer.clear()) } {
            E_SUCCESS => Ok(decode(&self.buffer)),
            code => Err(code),
        }
    }

    /// `PK_SKIP` for the current entry.
    pub fn skip(&self, handle: ArcHandle) -> i32 {
        self.process_file(handle, PK_SKIP, Path::new(""))
            .unwrap_or(E_NOT_SUPPORTED)
    }

    /// Tests the current entry or writes it to `dest`.
    pub fn process(
        &self,
        handle: ArcHandle,
        operation: Process,
        dest: Option<&Path>,
    ) -> Result<i32, Failure> {
        let operation = match operation {
            Process::Test => PK_TEST,
            Process::Extract => PK_EXTRACT,
        };
        self.process_file(handle, operation, dest.unwrap_or(Path::new("")))
    }

    /// `WcxProcessFile`: the whole path goes in `DestName`.
    fn process_file(&self, handle: ArcHandle, operation: i32, dest: &Path) -> Result<i32, Failure> {
        if let Some(process) = self.process_w {
            let dest = wide(dest)?;
            // SAFETY: `handle` is open; the string is terminated and
            // outlives the call.
            Ok(unsafe { process(handle, operation, ptr::null(), dest.as_ptr()) })
        } else if let Some(process) = self.process {
            let dest = ansi(dest)?;
            // SAFETY: as above.
            Ok(unsafe { process(handle, operation, ptr::null::<c_char>(), dest.as_ptr()) })
        } else {
            Ok(E_NOT_SUPPORTED)
        }
    }

    /// Closes the archive; the result is ignored, as upstream.
    pub fn close(&self, handle: ArcHandle) {
        // SAFETY: `handle` is open and not used again.
        unsafe { (self.close)(handle) };
    }

    /// `ExtensionFinalize`, before the process ends.
    pub fn finalize(&self) {
        if let Some(finalize) = self.finalize {
            // SAFETY: the plugin was initialised; the argument is reserved.
            unsafe { finalize(ptr::null_mut()) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrays_keep_their_terminator() {
        let mut array = [1u8; 4];
        fill(&mut array, b"abcdef");
        assert_eq!(&array, b"abc\0");
        fill(&mut array, b"x");
        assert_eq!(&array, b"x\0\0\0");
    }

    #[test]
    fn lists_end_with_two_terminators() {
        let names = [RawText::from_bytes(b"a/"), RawText::from_bytes(b"\xe4")];
        assert_eq!(list(&names, ansi_text).ok().unwrap(), b"a/\0\xe4\0\0");
        assert!(matches!(
            list(&names, wide_text),
            Err(Failure::Path(name)) if name == names[1]
        ));
        let names = [RawText::from_wide(&[0xd800]), RawText::from_bytes(b"b")];
        assert_eq!(list(&names, wide_text).ok().unwrap(), [0xd800, 0, 98, 0, 0]);
        assert!(list(&names, ansi_text).is_err());
        for bad in [&b""[..], b"a\0b"] {
            let bad = RawText::from_bytes(bad);
            assert!(ansi_text(&bad).is_err() && wide_text(&bad).is_err());
        }
    }

    #[test]
    fn directories_end_with_a_separator() {
        let expected: &[u8] = if cfg!(windows) { b"/a/b\\" } else { b"/a/b/" };
        assert_eq!(dir_text(Path::new("/a/b")), expected);
        assert_eq!(dir_text(Path::new("/a/b/")), b"/a/b/");
    }

    #[cfg(unix)]
    #[test]
    fn paths_for_plugins() {
        let odd = Path::new::<OsStr>(std::os::unix::ffi::OsStrExt::from_bytes(b"/\xff"));
        assert_eq!(ansi(odd).ok().unwrap().as_bytes(), b"/\xff");
        assert!(matches!(wide(odd), Err(Failure::Path(_))));
        assert_eq!(wide(Path::new("ä")).ok().unwrap(), [0xe4, 0]);
    }
}
