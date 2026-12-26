// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A loaded WFX plugin (upstream `TWFXModule`,
//! `doublecmd/src/uwfxmodule.pas`). Only ever used in the helper process.
//! Functions a plugin does not have give `None`.

use std::{
    ffi::{c_char, c_void},
    path::Path,
    ptr,
};

use libloading::Library;

use crate::{
    abi::ExtensionFinalize,
    host,
    module::{ansi_text, fill, initialize_extension, load_library, symbol, wide_text},
    wdx::{decode, module::Module as Content, wire::RawValue},
    wfx::{
        abi::{self, *},
        callbacks,
        find::FindBuffer,
        view::{self, ViewColumn},
        wire::{Blob, Info, RawIcon, WfxInfo},
    },
    wire::{Failure, RawText},
};

/// The number of the plugin and of its passwords: a helper has only one.
const NUMBER: i32 = 0;

/// Size of a buffer for a name that goes in and out, in characters.
const NAME_MAX: usize = MAX_PATH_PASCAL;

/// The size plugins are told for each part of the default view, in
/// characters without the terminator.
const VIEW_MAX: usize = 4096;

/// An icon of more bytes is not shown.
const MAX_ICON: usize = 1024 * 1024;

/// The functions of a plugin. Which of an ANSI and a Unicode function is
/// used is decided per call: the Unicode one if there is one.
pub struct Module {
    find: Find,
    find_close: FsFindClose,
    get: Option<FsGetFile>,
    get_w: Option<FsGetFileW>,
    put: Option<FsPutFile>,
    put_w: Option<FsPutFileW>,
    ren_mov: Option<FsRenMovFile>,
    ren_mov_w: Option<FsRenMovFileW>,
    delete: PathCall,
    remove_dir: PathCall,
    make_dir: PathCall,
    disconnect: PathCall,
    execute: Option<FsExecuteFile>,
    execute_w: Option<FsExecuteFileW>,
    set_time: Option<FsSetTime>,
    set_time_w: Option<FsSetTimeW>,
    status: Option<FsStatusInfo>,
    status_w: Option<FsStatusInfoW>,
    local_name: Option<FsGetLocalName>,
    local_name_w: Option<FsGetLocalNameW>,
    icon: Option<FsExtractCustomIcon>,
    icon_w: Option<FsExtractCustomIconW>,
    content: Content,
    finalize: Option<ExtensionFinalize>,
    info: WfxInfo,
}

/// `FsFindFirst` and `FsFindNext`, of one kind.
enum Find {
    Ansi(FsFindFirst, FsFindNext),
    Wide(FsFindFirstW, FsFindNext),
}

/// A function that takes a path and says whether it worked.
#[derive(Clone, Copy)]
struct PathCall(Option<FsPath>, Option<FsPathW>);

impl PathCall {
    /// # Safety
    /// The functions `name` and `name`W must be of these types.
    unsafe fn load(library: &Library, name: &str) -> Self {
        // SAFETY: by the caller.
        unsafe { Self(symbol(library, name), symbol(library, &format!("{name}W"))) }
    }

    fn exists(self) -> bool {
        self.0.is_some() || self.1.is_some()
    }

    fn call(self, path: &RawText) -> Result<Option<bool>, Failure> {
        let done = if let Some(f) = self.1 {
            let path = wide(path)?;
            // SAFETY: a terminated string that outlives the call.
            unsafe { f(path.as_ptr()) }
        } else if let Some(f) = self.0 {
            let path = ansi(path)?;
            // SAFETY: as above.
            unsafe { f(path.as_ptr().cast()) }
        } else {
            return Ok(None);
        };
        Ok(Some(done != 0))
    }
}

/// `path` with a terminator. Longer ones than [`NAME_MAX`] are refused:
/// plugins copy them into arrays of at most that size.
pub(crate) fn ansi(path: &RawText) -> Result<Vec<u8>, Failure> {
    terminated(path, ansi_text(path)?)
}

/// The same in UTF-16.
pub(crate) fn wide(path: &RawText) -> Result<Vec<u16>, Failure> {
    terminated(path, wide_text(path)?)
}

fn terminated<C: Default>(path: &RawText, mut text: Vec<C>) -> Result<Vec<C>, Failure> {
    if text.len() >= NAME_MAX {
        return Err(Failure::Path(path.clone()));
    }
    text.push(C::default());
    Ok(text)
}

/// A verb: always valid text, without null characters.
fn verb_text(verb: &str) -> Result<RawText, Failure> {
    let verb = RawText::Text(verb.to_owned());
    ansi_text(&verb).map(|_| verb)
}

/// A name as a plugin left it in a buffer.
pub(crate) fn until_null<C: Copy + Default + PartialEq>(buffer: &[C]) -> &[C] {
    let end = buffer.iter().position(|c| *c == C::default());
    &buffer[..end.unwrap_or(buffer.len())]
}

impl From<Info> for RemoteInfo {
    fn from(info: Info) -> Self {
        Self {
            size_low: info.size as u32,
            size_high: (info.size >> 32) as u32,
            modified: info.modified.into(),
            attr: info.attr as i32,
        }
    }
}

impl Module {
    /// Loads `path` by upstream's rules (`TWFXModule.LoadModule`): either
    /// the ANSI or the Unicode set of `FsInit`, `FsFindFirst` and
    /// `FsFindNext` must be complete, and there must be an `FsFindClose`.
    ///
    /// With `init` it is also initialised, in upstream's order
    /// (`TWfxPluginFileSource.Create`).
    pub fn load(
        path: &Path,
        config_dir: &Path,
        init: bool,
        passwords: bool,
    ) -> Result<Self, Failure> {
        let (path, library) = load_library(path)?;
        let get = &library;
        // SAFETY: the types are those of the SDK for these names.
        let (init_a, init_w, find, find_close) = unsafe {
            let init_a = symbol::<FsInit>(get, "FsInit");
            let init_w = symbol::<FsInitW>(get, "FsInitW");
            let first = symbol::<FsFindFirst>(get, "FsFindFirst");
            let next = symbol::<FsFindNext>(get, "FsFindNext");
            let first_w = symbol::<FsFindFirstW>(get, "FsFindFirstW");
            let next_w = symbol::<FsFindNext>(get, "FsFindNextW");
            let ansi = init_a.zip(first).zip(next);
            let wide = first_w.zip(next_w);
            let find = match (wide, ansi) {
                (Some((first, next)), Some(_)) => Some(Find::Wide(first, next)),
                (Some((first, next)), None) if init_w.is_some() => Some(Find::Wide(first, next)),
                (None, Some(((_, first), next))) => Some(Find::Ansi(first, next)),
                _ => None,
            };
            // An incomplete ANSI set is not used at all.
            let init_a = init_a.filter(|_| ansi.is_some());
            (
                init_a,
                init_w,
                find,
                symbol::<FsFindClose>(get, "FsFindClose"),
            )
        };
        let (Some(find), Some(find_close)) = (find, find_close) else {
            return Err(Failure::Load("not a WFX plugin".into()));
        };
        // SAFETY: as above.
        let mut module = unsafe {
            Self {
                find,
                find_close,
                get: symbol(get, "FsGetFile"),
                get_w: symbol(get, "FsGetFileW"),
                put: symbol(get, "FsPutFile"),
                put_w: symbol(get, "FsPutFileW"),
                ren_mov: symbol(get, "FsRenMovFile"),
                ren_mov_w: symbol(get, "FsRenMovFileW"),
                delete: PathCall::load(get, "FsDeleteFile"),
                remove_dir: PathCall::load(get, "FsRemoveDir"),
                make_dir: PathCall::load(get, "FsMkDir"),
                disconnect: PathCall::load(get, "FsDisconnect"),
                execute: symbol(get, "FsExecuteFile"),
                execute_w: symbol(get, "FsExecuteFileW"),
                set_time: symbol(get, "FsSetTime"),
                set_time_w: symbol(get, "FsSetTimeW"),
                status: symbol(get, "FsStatusInfo"),
                status_w: symbol(get, "FsStatusInfoW"),
                local_name: symbol(get, "FsGetLocalName"),
                local_name_w: symbol(get, "FsGetLocalNameW"),
                icon: symbol(get, "FsExtractCustomIcon"),
                icon_w: symbol(get, "FsExtractCustomIconW"),
                content: Content::new(get, "Fs"),
                finalize: symbol(get, "ExtensionFinalize"),
                info: WfxInfo::default(),
            }
        };
        set_default_params(get, config_dir);
        initialize_extension(get, &path, config_dir);
        module.content.set_default_params(config_dir);
        if init {
            if let Some(init) = init_a {
                // SAFETY: the callbacks are functions of this program with
                // the SDK's types.
                unsafe {
                    init(
                        NUMBER,
                        callbacks::progress,
                        callbacks::log,
                        callbacks::request,
                    )
                };
            }
            if let Some(init) = init_w {
                // SAFETY: as above.
                unsafe {
                    init(
                        NUMBER,
                        callbacks::progress_w,
                        callbacks::log_w,
                        callbacks::request_w,
                    )
                };
            }
            set_default_params(get, config_dir);
            initialize_extension(get, &path, config_dir);
            module.content.set_default_params(config_dir);
        }
        module.info = module.read_info(get);
        if module.content.has_values() {
            // It still is a file system without them.
            match module.content.read_info(get) {
                Ok(()) => {
                    let content = module.content.info();
                    module.info.content = (!content.fields.is_empty()).then(|| content.clone());
                }
                Err(failure) => {
                    let reason = match failure {
                        Failure::Load(reason) => reason,
                        other => format!("{other:?}"),
                    };
                    let text = format!("The fields of the plugin are not used: {reason}");
                    host::log(MSGTYPE_DETAILS, text);
                }
            }
        }
        if init {
            set_crypt_callbacks(get, passwords);
            module.info.default_view = read_default_view(get);
        }
        // Never unloaded, as in `crate::module`.
        std::mem::forget(library);
        Ok(module)
    }

    fn read_info(&self, library: &Library) -> WfxInfo {
        // SAFETY: the types are those of the SDK for these names.
        let (root_name, links) = unsafe {
            (
                symbol::<FsGetDefRootName>(library, "FsGetDefRootName"),
                symbol::<FsLinksToLocalFiles>(library, "FsLinksToLocalFiles"),
            )
        };
        WfxInfo {
            get: self.get.is_some() || self.get_w.is_some(),
            put: self.put.is_some() || self.put_w.is_some(),
            rename_move: self.ren_mov.is_some() || self.ren_mov_w.is_some(),
            delete: self.delete.exists(),
            remove_dir: self.remove_dir.exists(),
            make_dir: self.make_dir.exists(),
            execute: self.execute.is_some() || self.execute_w.is_some(),
            set_time: self.set_time.is_some() || self.set_time_w.is_some(),
            local_names: self.local_name.is_some() || self.local_name_w.is_some(),
            disconnect: self.disconnect.exists(),
            // SAFETY: the function takes nothing.
            links_to_local_files: links.is_some_and(|links| unsafe { links() } != 0),
            root_name: root_name.and_then(|get| {
                let mut name = vec![0u8; NAME_MAX];
                // SAFETY: the buffer is larger than the size given.
                unsafe { get(name.as_mut_ptr().cast(), abi::MAX_PATH_C as i32) };
                repair_name(&String::from_utf8_lossy(until_null(&name)))
            }),
            content: None,
            default_view: Vec::new(),
            icons: self.icon.is_some() || self.icon_w.is_some(),
        }
    }

    pub fn info(&self) -> &WfxInfo {
        &self.info
    }

    /// Whether names come from the Unicode functions.
    pub fn is_wide(&self) -> bool {
        matches!(self.find, Find::Wide(..))
    }

    /// The handle of a listing, with its first entry in `buffer`.
    pub fn find_first(
        &self,
        path: &RawText,
        buffer: &mut FindBuffer,
    ) -> Result<Option<usize>, Failure> {
        let handle = match self.find {
            Find::Wide(first, _) => {
                let path = wide(path)?;
                // SAFETY: a terminated string, and a zeroed buffer larger
                // than any find data.
                unsafe { first(path.as_ptr(), buffer.clear()) }
            }
            Find::Ansi(first, _) => {
                let path = ansi(path)?;
                // SAFETY: as above.
                unsafe { first(path.as_ptr().cast(), buffer.clear()) }
            }
        };
        Ok((handle != INVALID_HANDLE).then_some(handle))
    }

    /// The next entry; `false` at the end.
    pub fn find_next(&self, handle: usize, buffer: &mut FindBuffer) -> bool {
        let (Find::Wide(_, next) | Find::Ansi(_, next)) = self.find;
        // SAFETY: an open handle, and the same kind of buffer.
        unsafe { next(handle, buffer.clear()) != 0 }
    }

    pub fn find_close(&self, handle: usize) {
        // SAFETY: `handle` is open and not used again.
        unsafe { (self.find_close)(handle) };
    }

    /// `WfxStatusInfo`
    pub fn status(&self, path: &RawText, end: bool, operation: i32) -> Result<(), Failure> {
        let end = if end { FS_STATUS_END } else { FS_STATUS_START };
        if let Some(status) = self.status_w {
            let path = wide(path)?;
            // SAFETY: a terminated string that outlives the call.
            unsafe { status(path.as_ptr(), end, operation) };
        } else if let Some(status) = self.status {
            let path = ansi(path)?;
            // SAFETY: as above.
            unsafe { status(path.as_ptr().cast(), end, operation) };
        }
        Ok(())
    }

    /// `WfxGetFile`
    pub fn get(
        &self,
        remote: &RawText,
        local: &RawText,
        flags: i32,
        info: Info,
    ) -> Result<Option<i32>, Failure> {
        let mut info = RemoteInfo::from(info);
        if let Some(get) = self.get_w {
            let (remote, local) = (wide(remote)?, wide(local)?);
            // SAFETY: terminated strings and a valid structure that outlive
            // the call.
            Ok(Some(unsafe {
                get(remote.as_ptr(), local.as_ptr(), flags, &mut info)
            }))
        } else if let Some(get) = self.get {
            let (remote, local) = (ansi(remote)?, ansi(local)?);
            let (remote, local) = (remote.as_ptr().cast(), local.as_ptr().cast());
            // SAFETY: as above.
            Ok(Some(unsafe { get(remote, local, flags, &mut info) }))
        } else {
            Ok(None)
        }
    }

    /// `WfxPutFile`
    pub fn put(
        &self,
        local: &RawText,
        remote: &RawText,
        flags: i32,
    ) -> Result<Option<i32>, Failure> {
        if let Some(put) = self.put_w {
            let (local, remote) = (wide(local)?, wide(remote)?);
            // SAFETY: terminated strings that outlive the call.
            Ok(Some(unsafe { put(local.as_ptr(), remote.as_ptr(), flags) }))
        } else if let Some(put) = self.put {
            let (local, remote) = (ansi(local)?, ansi(remote)?);
            // SAFETY: as above.
            Ok(Some(unsafe {
                put(local.as_ptr().cast(), remote.as_ptr().cast(), flags)
            }))
        } else {
            Ok(None)
        }
    }

    /// `WfxRenMovFile`
    pub fn ren_mov(
        &self,
        from: &RawText,
        to: &RawText,
        move_: bool,
        overwrite: bool,
        info: Info,
    ) -> Result<Option<i32>, Failure> {
        let mut info = RemoteInfo::from(info);
        let (move_, overwrite) = (move_.into(), overwrite.into());
        if let Some(ren_mov) = self.ren_mov_w {
            let (from, to) = (wide(from)?, wide(to)?);
            // SAFETY: as in `get`.
            Ok(Some(unsafe {
                ren_mov(from.as_ptr(), to.as_ptr(), move_, overwrite, &mut info)
            }))
        } else if let Some(ren_mov) = self.ren_mov {
            let (from, to) = (ansi(from)?, ansi(to)?);
            let (from, to) = (from.as_ptr().cast(), to.as_ptr().cast());
            // SAFETY: as in `get`.
            Ok(Some(unsafe {
                ren_mov(from, to, move_, overwrite, &mut info)
            }))
        } else {
            Ok(None)
        }
    }

    pub fn delete(&self, path: &RawText) -> Result<Option<bool>, Failure> {
        self.delete.call(path)
    }

    pub fn remove_dir(&self, path: &RawText) -> Result<Option<bool>, Failure> {
        self.remove_dir.call(path)
    }

    pub fn make_dir(&self, path: &RawText) -> Result<Option<bool>, Failure> {
        self.make_dir.call(path)
    }

    pub fn disconnect(&self, path: &RawText) -> Result<Option<bool>, Failure> {
        self.disconnect.call(path)
    }

    /// `WfxSetTime`, for the last change only.
    pub fn set_time(&self, path: &RawText, modified: u64) -> Result<Option<bool>, Failure> {
        let time = FileTime::from(modified);
        let none = ptr::null();
        let done = if let Some(set) = self.set_time_w {
            let path = wide(path)?;
            // SAFETY: a terminated string and a valid time that outlive the
            // call; the others may be null.
            unsafe { set(path.as_ptr(), none, none, &time) }
        } else if let Some(set) = self.set_time {
            let path = ansi(path)?;
            // SAFETY: as above.
            unsafe { set(path.as_ptr().cast(), none, none, &time) }
        } else {
            return Ok(None);
        };
        Ok(Some(done != 0))
    }

    /// `WfxExecuteFile`: the result, and the name afterwards.
    pub fn execute(&self, path: &RawText, verb: &str) -> Result<Option<(i32, RawText)>, Failure> {
        // No window of ours can be the parent of the plugin's.
        let window = 0;
        let verb = verb_text(verb)?;
        self.with_name(
            path,
            self.execute_w.map(|f| {
                let verb = wide(&verb);
                move |name: *mut u16, _| {
                    // SAFETY: terminated strings; the first one is in a
                    // buffer larger than any `MAX_PATH`.
                    Ok(unsafe { f(window, name, verb?.as_ptr()) })
                }
            }),
            self.execute.map(|f| {
                let verb = ansi(&verb);
                move |name: *mut c_char, _| {
                    // SAFETY: as above.
                    Ok(unsafe { f(window, name, verb?.as_ptr().cast()) })
                }
            }),
        )
    }

    /// `WfxGetLocalName`
    pub fn local_name(&self, path: &RawText) -> Result<Option<Option<RawText>>, Failure> {
        let result = self.with_name(
            path,
            self.local_name_w.map(|f| {
                // SAFETY: a terminated string in a buffer of that size.
                move |name: *mut u16, size| Ok(unsafe { f(name, size) })
            }),
            self.local_name.map(|f| {
                // SAFETY: as above.
                move |name: *mut c_char, size| Ok(unsafe { f(name, size) })
            }),
        )?;
        Ok(result.map(|(found, name)| (found != 0).then_some(name)))
    }

    /// Values of content fields, by index and unit; `None` if the app has
    /// cancelled.
    pub fn values(
        &self,
        path: &RawText,
        fields: &[(i32, i32)],
    ) -> Result<Option<Vec<RawValue>>, Failure> {
        self.content.values(path, fields)
    }

    /// `WfxExtractCustomIcon`, for an icon of `size` pixels.
    pub fn icon(&self, path: &RawText, size: u32) -> Result<Option<RawIcon>, Failure> {
        let mut flags = FS_ICONFLAG_BACKGROUND;
        if size == 16 {
            flags |= FS_ICONFLAG_SMALL;
        }
        let mut icon = WfxIcon {
            data: ptr::null_mut(),
            size: size as usize,
            format: FS_ICON_FORMAT_HICON,
            free: None,
        };
        let at = &raw mut icon;
        let result = self.with_name(
            path,
            self.icon_w.map(|f| {
                // SAFETY: a terminated string in a buffer larger than any
                // `MAX_PATH`, and a valid structure that outlives the call.
                move |name: *mut u16, _| Ok(unsafe { f(name, flags, at) })
            }),
            self.icon.map(|f| {
                // SAFETY: as above.
                move |name: *mut c_char, _| Ok(unsafe { f(name, flags, at) })
            }),
        )?;
        let Some((code, name)) = result else {
            return Ok(None);
        };
        let destroy = code == FS_ICON_EXTRACTED_DESTROY;
        if code == FS_ICON_DELAYED {
            return Ok(Some(RawIcon::Delayed));
        } else if code != FS_ICON_EXTRACTED && !destroy {
            return Ok(Some(RawIcon::Default));
        }
        let name = Some(name).filter(|name| name != path);
        Ok(Some(match (icon.format, name) {
            (FS_ICON_FORMAT_BINARY, name) => match icon_data(&icon, destroy) {
                Some(data) => RawIcon::Picture {
                    name,
                    data: Blob(data),
                },
                None => RawIcon::Default,
            },
            #[cfg(windows)]
            (FS_ICON_FORMAT_HICON, name) => {
                match dc_platform::system_icons::take_icon(icon.data, destroy) {
                    Some(data) => RawIcon::Picture {
                        name,
                        data: Blob(data),
                    },
                    None => RawIcon::Default,
                }
            }
            // The plugin's own path, unchanged, is no local file.
            (FS_ICON_FORMAT_FILE, Some(name)) if name.clone().into_path().is_absolute() => {
                RawIcon::File(name)
            }
            _ => RawIcon::Default,
        }))
    }

    /// Calls a function that may change the name it gets. The buffer has
    /// some room more than the size given.
    fn with_name(
        &self,
        path: &RawText,
        wide_call: Option<impl FnOnce(*mut u16, i32) -> Result<i32, Failure>>,
        ansi_call: Option<impl FnOnce(*mut c_char, i32) -> Result<i32, Failure>>,
    ) -> Result<Option<(i32, RawText)>, Failure> {
        if let Some(call) = wide_call {
            let mut name = wide(path)?;
            name.resize(2 * NAME_MAX, 0);
            let code = call(name.as_mut_ptr(), NAME_MAX as i32)?;
            Ok(Some((code, RawText::from_wide(until_null(&name)))))
        } else if let Some(call) = ansi_call {
            let mut name = ansi(path)?;
            name.resize(2 * NAME_MAX, 0);
            let code = call(name.as_mut_ptr().cast(), NAME_MAX as i32)?;
            Ok(Some((code, RawText::from_bytes(until_null(&name)))))
        } else {
            Ok(None)
        }
    }

    /// `FsContentPluginUnloading` and `ExtensionFinalize`, before the process
    /// ends.
    pub fn finalize(&self) {
        self.content.finalize();
        if let Some(finalize) = self.finalize {
            // SAFETY: the plugin was initialised; the argument is reserved.
            unsafe { finalize(ptr::null_mut()) };
        }
    }
}

/// A copy of the data of an icon, which is freed if `destroy` says so;
/// `None` if there is nothing, or too much.
fn icon_data(icon: &WfxIcon, destroy: bool) -> Option<Vec<u8>> {
    if icon.data.is_null() {
        return None;
    }
    let data = match icon.size {
        0 => None,
        1..=MAX_ICON => {
            // SAFETY: the plugin says that so many bytes are there, and
            // nobody changes them before they are freed.
            Some(unsafe { std::slice::from_raw_parts(icon.data.cast::<u8>(), icon.size) }.to_vec())
        }
        size => {
            let text = format!("An icon of {size} bytes is too large");
            host::log(MSGTYPE_DETAILS, text);
            None
        }
    };
    if let Some(free) = icon.free.filter(|_| destroy) {
        // SAFETY: the plugin's function for this data, which is not used
        // any more.
        unsafe { free(icon.data) };
    }
    data
}

/// `WfxContentGetDefaultView`, if the library has it.
fn read_default_view(library: &Library) -> Vec<ViewColumn> {
    // SAFETY: the types are those of the SDK for these names.
    let (get, get_w) = unsafe {
        (
            symbol::<FsContentGetDefaultView>(library, "FsContentGetDefaultView"),
            symbol::<FsContentGetDefaultViewW>(library, "FsContentGetDefaultViewW"),
        )
    };
    // Larger than the plugin is told; only read up to that.
    let parts = if let Some(get) = get_w {
        let mut parts = [(); 4].map(|()| vec![0u16; 2 * VIEW_MAX]);
        let [contents, headers, widths, options] = parts.each_mut().map(|p| p.as_mut_ptr());
        // SAFETY: four buffers larger than the size given.
        let found = unsafe { get(contents, headers, widths, options, VIEW_MAX as i32) } != 0;
        found.then(|| parts.map(|part| decode::wide_text(until_null(&part[..=VIEW_MAX]))))
    } else if let Some(get) = get {
        let mut parts = [(); 4].map(|()| vec![0u8; 2 * VIEW_MAX]);
        let [contents, headers, widths, options] = parts.each_mut().map(|p| p.as_mut_ptr().cast());
        // SAFETY: as above.
        let found = unsafe { get(contents, headers, widths, options, VIEW_MAX as i32) } != 0;
        found.then(|| parts.map(|part| decode::text(until_null(&part[..=VIEW_MAX]))))
    } else {
        None
    };
    // The options are about the width of the window; upstream ignores them.
    parts.map_or_else(Vec::new, |[contents, headers, widths, _]| {
        view::columns(&contents, &headers, &widths)
    })
}

/// `FsSetDefaultParams`, if the library has it.
fn set_default_params(library: &Library, config_dir: &Path) {
    // SAFETY: the type is that of the SDK for this name.
    let set = unsafe { symbol::<FsSetDefaultParams>(library, "FsSetDefaultParams") };
    let Some(set) = set else { return };
    let params = default_params(&config_dir.join("wfx.ini"), 2, 0);
    // SAFETY: a valid structure, as large as the largest a plugin may copy.
    unsafe { set(params) };
}

/// The default parameters for version `high`.`low` of a plugin interface.
/// They live as long as the process, should the plugin keep the pointer.
pub(crate) fn default_params(ini: &Path, high: u32, low: u32) -> *mut c_void {
    let mut params = Box::new(DefaultParams {
        size: size_of::<DefaultParams<MAX_PATH_PASCAL>>() as i32,
        version_low: low,
        version_high: high,
        default_ini_name: [0; MAX_PATH_PASCAL],
    });
    fill(
        &mut params.default_ini_name,
        ini.as_os_str().as_encoded_bytes(),
    );
    Box::into_raw(params).cast()
}

/// The password callbacks, the Unicode one first.
fn set_crypt_callbacks(library: &Library, passwords: bool) {
    let flags = if passwords {
        FS_CRYPTOPT_MASTERPASS_SET
    } else {
        0
    };
    // SAFETY: the types are those of the SDK for these names.
    unsafe {
        if let Some(set) = symbol::<FsSetCryptCallbackW>(library, "FsSetCryptCallbackW") {
            set(callbacks::crypt_proc_w, NUMBER, flags);
        }
        if let Some(set) = symbol::<FsSetCryptCallback>(library, "FsSetCryptCallback") {
            set(callbacks::crypt_proc, NUMBER, flags);
        }
    }
}

/// `RepairPluginName`: a name that can be part of `wfx://Name/path`; `None`
/// if it is empty.
pub fn repair_name(name: &str) -> Option<String> {
    let name = name.trim().replace(['/', '\\', ':'], "_");
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_names() {
        assert_eq!(repair_name("Net:/x\\y").as_deref(), Some("Net__x_y"));
        assert_eq!(repair_name("  "), None);
    }

    #[test]
    fn long_paths_are_refused() {
        let path = |len: usize| RawText::Text("a".repeat(len));
        assert_eq!(ansi(&path(4095)).ok().unwrap().len(), 4096);
        assert!(ansi(&path(4096)).is_err() && wide(&path(4096)).is_err());
        assert!(wide(&RawText::Text("a\0b".into())).is_err());
    }

    #[test]
    fn sizes_are_split() {
        let info = RemoteInfo::from(Info {
            size: 5 << 32 | 7,
            modified: NO_TIME,
            attr: 0x8000_0000,
        });
        assert_eq!((info.size_low, info.size_high), (7, 5));
        assert_eq!(info.modified.value(), NO_TIME);
        assert_eq!(info.attr, i32::MIN);
    }
}
