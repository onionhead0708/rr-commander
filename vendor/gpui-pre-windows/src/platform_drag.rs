//! Outbound drags started with [`gpui::Window::start_platform_drag`].
//!
//! Added by the dblcmdr fork (see `vendor/README.md`). `DoDragDrop` runs a
//! message loop of its own until the drag has ended, so it is called from a
//! message posted by the input handler, when nothing of GPUI is borrowed.
//!
//! `text/uri-list` becomes `CF_HDROP`. If the request has files that do not
//! exist yet, the list is asked for after the drop only: the app writes the
//! files then, and the target gets their real paths. Other MIME types are
//! registered formats of the same name.

use std::{
    cell::{Cell, RefCell},
    fs::File,
    io::Read as _,
    os::windows::{
        ffi::{OsStrExt as _, OsStringExt as _},
        io::{AsRawHandle as _, OwnedHandle},
    },
    path::PathBuf,
};

use gpui::{
    DragAction, DragActions, DragDataWriter, DragEventHandler, DragFile, DragIcon,
    DragSourceEvent, DragSourceRequest, PlatformDropData,
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, DeleteObject,
        },
        System::{
            Com::*,
            DataExchange::RegisterClipboardFormatW,
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
            Ole::*,
            SystemServices::{MK_LBUTTON, MK_RBUTTON, MODIFIERKEYS_FLAGS},
            Threading::INFINITE,
        },
        UI::Shell::{
            CFSTR_INDRAGLOOP, CLSID_DragDropHelper, DROPFILES, IDataObjectAsyncCapability,
            IDataObjectAsyncCapability_Impl, IDragSourceHelper, SHCreateStdEnumFmtEtc,
            SHDRAGIMAGE,
        },
    },
    core::{BOOL, Error, HRESULT, HSTRING, PCWSTR, Ref, Result, implement},
};

const URI_LIST: &str = "text/uri-list";

thread_local! {
    /// Whether the app's own windows read the file list of the running drag.
    static OWN_DRAG: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Whether the drag over a window comes from this app and its file list is
/// not to be read.
pub(crate) fn skips_file_list() -> bool {
    OWN_DRAG.get() == Some(false)
}

fn registered(name: PCWSTR) -> u16 {
    // Registered formats have numbers from 0xC000 to 0xFFFF.
    (unsafe { RegisterClipboardFormatW(name) }) as u16
}

fn format_of(mime_type: &str) -> u16 {
    match mime_type {
        URI_LIST => CF_HDROP.0,
        name => registered(PCWSTR(HSTRING::from(name).as_ptr())),
    }
}

fn format_etc(format: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: format,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// Reads the formats a window asked for from an inbound drag.
pub(crate) fn read_formats(data: &IDataObject, mime_types: &[String]) -> PlatformDropData {
    let mut found = PlatformDropData::default();
    for mime_type in mime_types {
        let format = format_etc(format_of(mime_type));
        unsafe {
            if data.QueryGetData(&format) != S_OK {
                continue;
            }
            let Ok(mut medium) = data.GetData(&format) else {
                continue;
            };
            if medium.tymed == TYMED_HGLOBAL.0 as u32 {
                found.insert(mime_type.clone(), bytes_in(medium.u.hGlobal));
            }
            ReleaseStgMedium(&mut medium);
        }
    }
    found
}

/// # Safety
/// `memory` is a valid global memory object.
unsafe fn bytes_in(memory: HGLOBAL) -> Vec<u8> {
    unsafe {
        let place = GlobalLock(memory);
        if place.is_null() {
            return Vec::new();
        }
        let bytes = std::slice::from_raw_parts(place.cast::<u8>(), GlobalSize(memory)).to_vec();
        let _ = GlobalUnlock(memory);
        bytes
    }
}

fn medium_with(bytes: &[u8]) -> Result<STGMEDIUM> {
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1))?;
        let place = GlobalLock(memory);
        if place.is_null() {
            let error = Error::from_thread();
            let _ = GlobalFree(Some(memory));
            return Err(error);
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), place.cast(), bytes.len());
        let _ = GlobalUnlock(memory);
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: memory },
            ..Default::default()
        })
    }
}

/// `CF_HDROP`: a header, then the paths, each ending in zero, and a zero.
fn file_list(paths: &[PathBuf]) -> Vec<u8> {
    let header = size_of::<DROPFILES>();
    let mut bytes = vec![0; header];
    // `pFiles`, and `fWide` at the end.
    bytes[..4].copy_from_slice(&(header as u32).to_le_bytes());
    bytes[header - 4..].copy_from_slice(&1u32.to_le_bytes());
    for path in paths {
        for unit in path.as_os_str().encode_wide().chain([0]) {
            bytes.extend(unit.to_le_bytes());
        }
    }
    bytes.extend([0, 0]);
    bytes
}

/// The paths of the `file://` URIs in `list`.
fn paths_in(list: &[u8]) -> Vec<PathBuf> {
    let list = String::from_utf8_lossy(list);
    list.lines().filter_map(path_of_uri).collect()
}

fn path_of_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.trim().strip_prefix("file://")?;
    let mut bytes = Vec::with_capacity(rest.len());
    let mut from = rest.bytes();
    while let Some(byte) = from.next() {
        match byte {
            b'%' => {
                let digits = [from.next()?, from.next()?];
                let digits = std::str::from_utf8(&digits).ok()?;
                bytes.push(u8::from_str_radix(digits, 16).ok()?);
            }
            b'/' => bytes.push(b'\\'),
            byte => bytes.push(byte),
        }
    }
    let path = String::from_utf8(bytes).ok()?;
    let path = match path.strip_prefix('\\') {
        // file:///C:/a
        Some(local) => local.to_owned(),
        // file://server/share/a
        None => format!(r"\\{path}"),
    };
    let wide: Vec<u16> = path.encode_utf16().collect();
    Some(std::ffi::OsString::from_wide(&wide).into())
}

/// Waits for `thread` while the app goes on working. Not to be called while
/// GPUI is borrowed: calls of targets come from a message loop.
fn wait_for<T>(thread: std::thread::JoinHandle<T>) -> Option<T> {
    let handle = HANDLE(thread.as_raw_handle());
    let flags = COWAIT_DISPATCH_CALLS.0 | COWAIT_DISPATCH_WINDOW_MESSAGES.0 | COWAIT_INPUTAVAILABLE.0;
    if let Err(err) = unsafe { CoWaitForMultipleHandles(flags as u32, INFINITE, &[handle]) } {
        log::warn!("drag: waiting for the data: {err}");
    }
    thread.join().ok()
}

/// What a drag object holds of what others put there with `SetData`: the drag
/// image does.
struct Stored {
    format: FORMATETC,
    medium: STGMEDIUM,
}

impl Drop for Stored {
    fn drop(&mut self) {
        unsafe { ReleaseStgMedium(&mut self.medium) };
    }
}

/// Another reference to, or copy of, what `medium` holds.
///
/// # Safety
/// `medium` is a valid medium of `format`.
unsafe fn duplicate(format: u16, medium: &STGMEDIUM) -> Result<STGMEDIUM> {
    unsafe {
        if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            medium_with(&bytes_in(medium.u.hGlobal))
        } else if medium.tymed == TYMED_ISTREAM.0 as u32 {
            Ok(STGMEDIUM {
                tymed: medium.tymed,
                u: STGMEDIUM_0 {
                    pstm: medium.u.pstm.clone(),
                },
                ..Default::default()
            })
        } else {
            let handle = HANDLE(medium.u.hMetaFilePict);
            let copy = OleDuplicateData(handle, CLIPBOARD_FORMAT(format), GMEM_MOVEABLE);
            if copy.is_invalid() {
                return Err(DV_E_TYMED.into());
            }
            Ok(STGMEDIUM {
                tymed: medium.tymed,
                u: STGMEDIUM_0 {
                    hMetaFilePict: copy.0,
                },
                ..Default::default()
            })
        }
    }
}

/// The dragged data. Used by the thread it was made on only.
#[implement(IDataObject, IDataObjectAsyncCapability, Agile = false)]
struct DragData {
    /// The formats offered, with their MIME types.
    offered: Vec<(u16, String)>,
    /// The files, unless some have to be written first.
    paths: Option<Vec<PathBuf>>,
    write_data: RefCell<DragDataWriter>,
    stored: RefCell<Vec<Stored>>,
    in_drag_loop: u16,
    /// Set once the button was released over a target.
    dropped: std::rc::Rc<Cell<bool>>,
    async_mode: Cell<bool>,
    in_operation: Cell<bool>,
}

impl DragData {
    /// Has the app write `mime_type`.
    fn written(&self, mime_type: &str) -> Result<Vec<u8>> {
        let (mut reader, writer) = std::io::pipe()?;
        let thread = std::thread::Builder::new()
            .name("drag-read".into())
            .spawn(move || {
                let mut data = Vec::new();
                reader.read_to_end(&mut data).map(|_| data)
            })?;
        (self.write_data.borrow_mut())(mime_type, File::from(OwnedHandle::from(writer)));
        match wait_for(thread) {
            Some(data) => Ok(data?),
            None => Err(E_UNEXPECTED.into()),
        }
    }

    fn formats(&self) -> Vec<FORMATETC> {
        let own = self.offered.iter().map(|(format, _)| *format);
        let mut all: Vec<_> = own.chain([self.in_drag_loop]).map(format_etc).collect();
        all.extend(self.stored.borrow().iter().map(|stored| stored.format));
        all
    }
}

#[allow(non_snake_case)]
impl IDataObject_Impl for DragData_Impl {
    fn GetData(&self, format: *const FORMATETC) -> Result<STGMEDIUM> {
        let Some(format) = (unsafe { format.as_ref() }) else {
            return Err(E_POINTER.into());
        };
        for stored in self.stored.borrow().iter() {
            if stored.format.cfFormat == format.cfFormat && stored.format.tymed & format.tymed != 0
            {
                return unsafe { duplicate(format.cfFormat, &stored.medium) };
            }
        }
        if format.tymed & TYMED_HGLOBAL.0 as u32 == 0 {
            return Err(DV_E_TYMED.into());
        }
        if format.cfFormat == self.in_drag_loop {
            // Targets that know it wait with reading until it is 0.
            return medium_with(&u32::from(!self.dropped.get()).to_le_bytes());
        }
        let offered = self.offered.iter().find(|(own, _)| *own == format.cfFormat);
        let Some((_, mime_type)) = offered else {
            return Err(DV_E_FORMATETC.into());
        };
        if mime_type != URI_LIST {
            return medium_with(&self.written(mime_type)?);
        }
        if let Some(paths) = &self.paths {
            return medium_with(&file_list(paths));
        }
        if !self.dropped.get() {
            // Nothing is written for a target the drag only passes.
            return Err(DV_E_FORMATETC.into());
        }
        let paths = paths_in(&self.written(URI_LIST)?);
        if paths.is_empty() {
            return Err(E_ABORT.into());
        }
        medium_with(&file_list(&paths))
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
        let Some(format) = (unsafe { format.as_ref() }) else {
            return E_POINTER;
        };
        let known = |own: &FORMATETC| own.cfFormat == format.cfFormat && own.tymed & format.tymed != 0;
        match self.formats().iter().any(known) {
            true => S_OK,
            false => DV_E_FORMATETC,
        }
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        if let Some(out) = unsafe { out.as_mut() } {
            out.ptd = std::ptr::null_mut();
        }
        E_NOTIMPL
    }

    fn SetData(
        &self,
        format: *const FORMATETC,
        medium: *const STGMEDIUM,
        release: BOOL,
    ) -> Result<()> {
        let (Some(format), Some(given)) = (unsafe { (format.as_ref(), medium.as_ref()) }) else {
            return Err(E_POINTER.into());
        };
        let medium = match release.as_bool() {
            // It is ours from here on.
            true => unsafe { std::ptr::read(given) },
            false => unsafe { duplicate(format.cfFormat, given) }?,
        };
        let new = Stored {
            format: FORMATETC {
                ptd: std::ptr::null_mut(),
                ..*format
            },
            medium,
        };
        let mut stored = self.stored.borrow_mut();
        let same = |old: &Stored| {
            old.format.cfFormat == format.cfFormat && old.format.tymed == format.tymed
        };
        match stored.iter().position(same) {
            Some(at) => stored[at] = new,
            None => stored.push(new),
        }
        Ok(())
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        unsafe { SHCreateStdEnumFmtEtc(&self.formats()) }
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

/// Lets a target read on a thread of its own, after `DoDragDrop` has
/// returned: writing the files may take long.
#[allow(non_snake_case)]
impl IDataObjectAsyncCapability_Impl for DragData_Impl {
    fn SetAsyncMode(&self, on: BOOL) -> Result<()> {
        self.async_mode.set(on.as_bool());
        Ok(())
    }

    fn GetAsyncMode(&self) -> Result<BOOL> {
        Ok(self.async_mode.get().into())
    }

    fn StartOperation(&self, _: Ref<IBindCtx>) -> Result<()> {
        self.in_operation.set(true);
        Ok(())
    }

    fn InOperation(&self) -> Result<BOOL> {
        Ok(self.in_operation.get().into())
    }

    fn EndOperation(&self, result: HRESULT, _: Ref<IBindCtx>, effects: u32) -> Result<()> {
        log::debug!("drag: the target is done: {result:?}, effects {effects}");
        self.in_operation.set(false);
        Ok(())
    }
}

#[implement(IDropSource, Agile = false)]
struct DropSource {
    /// The button that started the drag.
    button: MODIFIERKEYS_FLAGS,
    dropped: std::rc::Rc<Cell<bool>>,
    /// The effect last told, `None` before the first.
    effect: Cell<Option<DROPEFFECT>>,
    on_event: std::rc::Rc<RefCell<DragEventHandler>>,
}

#[allow(non_snake_case)]
impl IDropSource_Impl for DropSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        let buttons = MODIFIERKEYS_FLAGS(MK_LBUTTON.0 | MK_RBUTTON.0);
        let pressed = keys & buttons;
        if escape.as_bool() || pressed == buttons {
            DRAGDROP_S_CANCEL
        } else if pressed & self.button == MODIFIERKEYS_FLAGS(0) {
            self.dropped.set(true);
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, effect: DROPEFFECT) -> HRESULT {
        let effect = action_part(effect);
        if self.effect.replace(Some(effect)) != Some(effect) {
            (self.on_event.borrow_mut())(DragSourceEvent::ActionChanged(action(effect)));
        }
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Without the flag for scrolling.
fn action_part(effect: DROPEFFECT) -> DROPEFFECT {
    effect & DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0 | DROPEFFECT_LINK.0)
}

fn action(effect: DROPEFFECT) -> Option<DragAction> {
    match effect {
        DROPEFFECT_COPY => Some(DragAction::Copy),
        DROPEFFECT_MOVE => Some(DragAction::Move),
        _ => None,
    }
}

/// Runs the drag to its end. `button` started it and is still down. Nothing
/// of GPUI may be borrowed.
pub(crate) fn run(request: DragSourceRequest, button: MODIFIERKEYS_FLAGS, scale: f32) {
    let path = |file: &DragFile| match file {
        DragFile::Path(path) => Some(path.clone()),
        DragFile::Promise(_) => None,
    };
    let paths: Option<Vec<PathBuf>> = request.files.iter().map(path).collect();
    let offered: Vec<(u16, String)> = (request.mime_types.iter())
        .map(|mime_type| (format_of(mime_type), mime_type.clone()))
        .collect();
    let mut allowed = DROPEFFECT_NONE;
    if request.actions.contains(DragActions::COPY) {
        allowed |= DROPEFFECT_COPY;
    }
    if request.actions.contains(DragActions::MOVE) {
        allowed |= DROPEFFECT_MOVE;
    }
    if paths.is_some() {
        // A shortcut to a file that stays where it is.
        allowed |= DROPEFFECT_LINK;
    }

    let dropped = std::rc::Rc::new(Cell::new(false));
    let on_event = std::rc::Rc::new(RefCell::new(request.on_event));
    let data: IDataObject = DragData {
        offered,
        paths,
        write_data: RefCell::new(request.write_data),
        stored: RefCell::default(),
        in_drag_loop: registered(CFSTR_INDRAGLOOP),
        dropped: dropped.clone(),
        async_mode: Cell::new(true),
        in_operation: Cell::new(false),
    }
    .into();
    if let Some(icon) = request.icon.filter(DragIcon::is_valid)
        && let Err(err) = set_image(&data, &icon, scale)
    {
        log::warn!("drag: no image: {err}");
    }
    let source: IDropSource = DropSource {
        button,
        dropped,
        effect: Cell::new(None),
        on_event: on_event.clone(),
    }
    .into();

    OWN_DRAG.set(Some(request.self_drop_reads_file_list));
    let mut effect = DROPEFFECT_NONE;
    let ended = unsafe { DoDragDrop(&data, &source, allowed, &mut effect) };
    OWN_DRAG.set(None);
    let mut on_event = on_event.borrow_mut();
    if ended == DRAGDROP_S_DROP {
        on_event(DragSourceEvent::Dropped);
        on_event(DragSourceEvent::Finished(action(action_part(effect))));
    } else {
        if ended != DRAGDROP_S_CANCEL {
            log::warn!("drag: {}", Error::from_hresult(ended));
        }
        on_event(DragSourceEvent::Cancelled);
    }
}

/// Gives the drag its image.
fn set_image(data: &IDataObject, icon: &DragIcon, scale: f32) -> Result<()> {
    let scaled = |n: u32| ((n as f32 * scale).round() as u32).clamp(1, 1024);
    let (width, height) = (scaled(icon.width), scaled(icon.height));
    let pixels = scale_image(icon, width, height);
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            // The first row is the top one.
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let helper: IDragSourceHelper =
            CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER)?;
        let mut place = std::ptr::null_mut();
        let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut place, None, 0)?;
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), place.cast::<u8>(), pixels.len());
        let image = SHDRAGIMAGE {
            sizeDragImage: SIZE {
                cx: width as i32,
                cy: height as i32,
            },
            ptOffset: POINT {
                x: (icon.hotspot.0 as f32 * scale).round() as i32,
                y: (icon.hotspot.1 as f32 * scale).round() as i32,
            },
            hbmpDragImage: bitmap,
            crColorKey: COLORREF(0xFFFF_FFFF),
        };
        helper.InitializeFromBitmap(&image, data).inspect_err(|_| {
            // Taken over only if it worked.
            let _ = DeleteObject(bitmap.into());
        })
    }
}

/// The pixels as premultiplied BGRA in another size.
fn scale_image(icon: &DragIcon, width: u32, height: u32) -> Vec<u8> {
    let from = icon.to_premultiplied_argb();
    if (width, height) == (icon.width, icon.height) {
        return from;
    }
    let pixel = |x: u32, y: u32, channel: usize| {
        let (x, y) = (x.min(icon.width - 1), y.min(icon.height - 1));
        f32::from(from[(y * icon.width + x) as usize * 4 + channel])
    };
    let mut out = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        let fy = ((y as f32 + 0.5) * icon.height as f32 / height as f32 - 0.5).max(0.0);
        for x in 0..width {
            let fx = ((x as f32 + 0.5) * icon.width as f32 / width as f32 - 0.5).max(0.0);
            let (x0, y0) = (fx as u32, fy as u32);
            let (dx, dy) = (fx.fract(), fy.fract());
            for channel in 0..4 {
                let top = pixel(x0, y0, channel) * (1.0 - dx) + pixel(x0 + 1, y0, channel) * dx;
                let bottom =
                    pixel(x0, y0 + 1, channel) * (1.0 - dx) + pixel(x0 + 1, y0 + 1, channel) * dx;
                out.push((top * (1.0 - dy) + bottom * dy).round() as u8);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_of_uris() {
        let list = b"file:///C:/a%20b/%C3%BC.txt\r\nfile://server/share/x\r\nhttp://x";
        assert_eq!(
            paths_in(list),
            [r"C:\a b\ü.txt", r"\\server\share\x"].map(PathBuf::from)
        );
    }
}
