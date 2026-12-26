//! Outbound drags started with [`gpui::Window::start_platform_drag`].
//!
//! Added by the dblcmdr fork (see `vendor/README.md`). Every file of the
//! request becomes one dragging item: a file URL, or an
//! `NSFilePromiseProvider` whose file is written once the target asks for it.
//! The other formats of the request only serve the app's own windows; they are
//! handed over in memory and are not put on the drag pasteboard.

use std::{
    fs::File,
    io::Read as _,
    os::{fd::OwnedFd, unix::ffi::OsStrExt as _},
    path::{Path, PathBuf},
    ptr::{self, NonNull},
    sync::{Arc, mpsc},
    time::Duration,
};

use gpui::{
    DragAction, DragActions, DragEventHandler, DragFile, DragFilePromise, DragIcon,
    DragSourceEvent, DragSourceRequest, PlatformDropData, StartDragError,
};
use std::cell::RefCell;

use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{
    NSBitmapImageRep, NSDeviceRGBColorSpace, NSDragOperation, NSDraggingContext, NSDraggingItem,
    NSDraggingSession, NSDraggingSource, NSFilePromiseProvider,
    NSFilePromiseProviderDelegate, NSFilePromiseReceiver, NSImage, NSPasteboardWriting,
};
use objc2_foundation::{
    NSArray, NSError, NSMutableArray, NSOperationQueue, NSPoint, NSRect, NSSize, NSString, NSURL,
};

/// `NSDragOperation`; plain numbers as in `window.rs`.
type Operation = u64;
const NONE: Operation = 0;
const COPY: Operation = 1;
const LINK: Operation = 2;
const GENERIC: Operation = 4;
const MOVE: Operation = 16;

/// How long a window waits for a format the app writes on another thread.
const FORMAT_TIMEOUT: Duration = Duration::from_millis(500);

/// A running drag; kept by the window it started in.
pub(crate) struct PlatformDragSession {
    actions: DragActions,
    on_event: DragEventHandler,
    self_drop_reads_file_list: bool,
    pending_formats: Vec<(String, mpsc::Receiver<Vec<u8>>)>,
    drop_data: PlatformDropData,
}

impl PlatformDragSession {
    /// `drop_formats` are the formats the app's windows want to read. They
    /// are requested at once, so that a drop does not have to wait.
    pub(crate) fn new(mut request: DragSourceRequest, drop_formats: &[String]) -> Self {
        let mut pending_formats = Vec::new();
        for mime_type in &request.mime_types {
            if !drop_formats.contains(mime_type) {
                continue;
            }
            let (mut reader, writer) = match std::io::pipe() {
                Ok(pipe) => pipe,
                Err(err) => {
                    log::warn!("drag: no pipe for {mime_type}: {err}");
                    continue;
                }
            };
            let (sender, receiver) = mpsc::channel();
            // Reads before the app writes, so a full pipe cannot block it.
            std::thread::spawn(move || {
                let mut data = Vec::new();
                if reader.read_to_end(&mut data).is_ok() {
                    sender.send(data).ok();
                }
            });
            (request.write_data)(mime_type, File::from(OwnedFd::from(writer)));
            pending_formats.push((mime_type.clone(), receiver));
        }
        Self {
            actions: request.actions,
            on_event: request.on_event,
            self_drop_reads_file_list: request.self_drop_reads_file_list,
            pending_formats,
            drop_data: PlatformDropData::default(),
        }
    }

    /// The formats the app's own windows asked for.
    pub(crate) fn drop_data(&mut self) -> PlatformDropData {
        for (mime_type, receiver) in self.pending_formats.drain(..) {
            match receiver.recv_timeout(FORMAT_TIMEOUT) {
                Ok(data) => self.drop_data.insert(mime_type, data),
                Err(err) => log::warn!("drag: no data for {mime_type}: {err}"),
            }
        }
        self.drop_data.clone()
    }

    pub(crate) fn self_drop_reads_file_list(&self) -> bool {
        self.self_drop_reads_file_list
    }

    /// The operations AppKit may offer to targets.
    pub(crate) fn allowed_operations(&self, within_app: bool) -> Operation {
        if within_app {
            // The app's own windows decide themselves what a drop does, also
            // while a modifier key narrows this to one operation.
            return COPY | LINK | GENERIC | MOVE;
        }
        let mut operations = NONE;
        if self.actions.contains(DragActions::COPY) {
            operations |= COPY;
        }
        if self.actions.contains(DragActions::MOVE) {
            operations |= MOVE;
        }
        operations
    }

    /// Reports the end of the drag: `operation` is what the target did.
    pub(crate) fn end(mut self, operation: Operation) {
        if operation == NONE {
            (self.on_event)(DragSourceEvent::Cancelled);
            return;
        }
        let action = match operation {
            COPY => Some(DragAction::Copy),
            MOVE => Some(DragAction::Move),
            _ => None,
        };
        (self.on_event)(DragSourceEvent::Dropped);
        (self.on_event)(DragSourceEvent::Finished(action));
    }
}

/// What a window of this app answers to a drag that allows `allowed`.
pub(crate) fn preferred_operation(allowed: Operation) -> Operation {
    [COPY, MOVE, GENERIC, LINK]
        .into_iter()
        .find(|operation| allowed & operation != 0)
        .unwrap_or(NONE)
}

/// The pasteboard types of file promises.
pub(crate) fn promise_types() -> Retained<NSArray<NSString>> {
    NSFilePromiseReceiver::readableDraggedTypes()
}

/// The dragging items for the files of `request`, placed around the mouse press
/// `event`.
pub(crate) fn dragging_items(
    event: &AnyObject,
    request: &DragSourceRequest,
) -> Result<Retained<NSMutableArray<NSDraggingItem>>, StartDragError> {
    // SAFETY: `event` is an NSEvent; the method has no arguments.
    let location: NSPoint = unsafe { msg_send![event, locationInWindow] };
    let icon = request.icon.as_ref().filter(|icon| icon.is_valid());
    let (size, hotspot) = match icon {
        Some(icon) => (
            NSSize::new(icon.width.into(), icon.height.into()),
            (f64::from(icon.hotspot.0), f64::from(icon.hotspot.1)),
        ),
        None => (NSSize::new(1., 1.), (0., 0.)),
    };
    // The image's rows count from the top, AppKit's y axis goes up.
    let origin = NSPoint::new(
        location.x - hotspot.0,
        location.y - (size.height - hotspot.1),
    );
    let frame = NSRect::new(origin, size);
    // One image stands for all files.
    let mut image = icon.and_then(drag_image);

    let items = NSMutableArray::new();
    for file in &request.files {
        let item = match file {
            DragFile::Path(path) => {
                let Some(url) = file_url(path) else {
                    log::warn!("drag: skipped a path with a NUL byte");
                    continue;
                };
                log::debug!(
                    "drag: item {} is {:?}",
                    items.count(),
                    url.absoluteString().map(|url| url.to_string())
                );
                new_item(ProtocolObject::from_ref(&*url))
            }
            DragFile::Promise(promise) => {
                new_item(ProtocolObject::from_ref(&*promise_provider(promise)))
            }
        };
        let contents = image.take();
        // SAFETY: an NSImage is a valid content; nil draws nothing.
        unsafe {
            item.setDraggingFrame_contents(frame, contents.as_deref().map(|image| image.as_ref()))
        };
        items.addObject(&*item);
    }
    if items.count() == 0 {
        return Err(StartDragError::EmptyRequest);
    }
    Ok(items)
}

fn new_item(writer: &ProtocolObject<dyn NSPasteboardWriting>) -> Retained<NSDraggingItem> {
    NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), writer)
}

fn file_url(path: &Path) -> Option<Retained<NSURL>> {
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let pointer = NonNull::new(path.as_ptr().cast_mut())?;
    // Not marked as a directory: finding out could block on a slow volume.
    // SAFETY: `pointer` is a NUL-terminated string that outlives the call.
    Some(unsafe {
        NSURL::fileURLWithFileSystemRepresentation_isDirectory_relativeToURL(pointer, false, None)
    })
}

fn drag_image(icon: &DragIcon) -> Option<Retained<NSImage>> {
    let (width, height) = (icon.width as usize, icon.height as usize);
    // SAFETY: no planes are given, so AppKit allocates width * height * 4 bytes
    // for the format described here.
    let bitmap = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            ptr::null_mut(),
            width as isize,
            height as isize,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            (width * 4) as isize,
            32,
        )
    }?;
    let data = bitmap.bitmapData();
    if data.is_null() {
        return None;
    }
    // SAFETY: the buffer allocated above, used by nobody else yet.
    let pixels = unsafe { std::slice::from_raw_parts_mut(data, width * height * 4) };
    for (to, from) in pixels.chunks_exact_mut(4).zip(icon.rgba.chunks_exact(4)) {
        let alpha = u16::from(from[3]);
        for channel in 0..3 {
            to[channel] = ((u16::from(from[channel]) * alpha + 127) / 255) as u8;
        }
        to[3] = from[3];
    }
    let image = NSImage::initWithSize(
        NSImage::alloc(),
        NSSize::new(icon.width.into(), icon.height.into()),
    );
    image.addRepresentation(&bitmap);
    Some(image)
}

struct PromiseIvars {
    name: String,
    write: Arc<dyn Fn(&Path) -> Result<(), String> + Send + Sync>,
    queue: Retained<NSOperationQueue>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop is implemented.
    #[unsafe(super(NSObject))]
    #[name = "GPUIFilePromiseDelegate"]
    #[ivars = PromiseIvars]
    struct PromiseDelegate;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for PromiseDelegate {}

    // SAFETY: the signatures are those of the protocol.
    unsafe impl NSFilePromiseProviderDelegate for PromiseDelegate {
        #[unsafe(method_id(filePromiseProvider:fileNameForType:))]
        fn file_name(
            &self,
            _provider: &NSFilePromiseProvider,
            _file_type: &NSString,
        ) -> Retained<NSString> {
            NSString::from_str(&self.ivars().name)
        }

        #[unsafe(method(filePromiseProvider:writePromiseToURL:completionHandler:))]
        fn write_promise(
            &self,
            _provider: &NSFilePromiseProvider,
            url: &NSURL,
            completion: &block2::DynBlock<dyn Fn(*mut NSError)>,
        ) {
            let result = match url.path() {
                Some(path) => (self.ivars().write)(&PathBuf::from(path.to_string())),
                None => Err("the target gave no path".to_owned()),
            };
            match result {
                Ok(()) => completion.call((ptr::null_mut(),)),
                Err(message) => {
                    log::warn!("drag: promised file not written: {message}");
                    let error = NSError::new(1, &NSString::from_str("GPUIFilePromise"));
                    completion.call((Retained::as_ptr(&error).cast_mut(),));
                }
            }
        }

        #[unsafe(method_id(operationQueueForFilePromiseProvider:))]
        fn operation_queue(&self, _provider: &NSFilePromiseProvider) -> Retained<NSOperationQueue> {
            // Without a queue AppKit writes the files on the main thread.
            self.ivars().queue.clone()
        }
    }
);

fn promise_provider(promise: &DragFilePromise) -> Retained<NSFilePromiseProvider> {
    let delegate = PromiseDelegate::alloc().set_ivars(PromiseIvars {
        name: promise.name.clone(),
        write: promise.write.clone(),
        queue: NSOperationQueue::new(),
    });
    // SAFETY: plain NSObject initialiser.
    let delegate: Retained<PromiseDelegate> = unsafe { msg_send![super(delegate), init] };
    let file_type = if promise.is_dir {
        "public.folder"
    } else {
        "public.data"
    };
    let provider = NSFilePromiseProvider::initWithFileType_delegate(
        NSFilePromiseProvider::alloc(),
        &NSString::from_str(file_type),
        ProtocolObject::from_ref(&*delegate),
    );
    // The provider does not keep its delegate alive, but keeps its user info.
    // SAFETY: any object may be the user info.
    unsafe { provider.setUserInfo(Some(delegate.as_ref())) };
    provider
}

/// The dragging source: an object of its own, as Double Commander has, rather
/// than the window. With the window as the source, Finder moved the app bundle
/// in place of the first dragged file after the app had been installed by a
/// Finder drag. The window keeps the session state; this forwards to it.
pub(crate) fn dragging_source(window: Retained<AnyObject>) -> Retained<AnyObject> {
    let mtm = MainThreadMarker::new().expect("drags start on the main thread");
    let source = DragSource::alloc(mtm).set_ivars(SourceIvars { window });
    // SAFETY: plain NSObject initialiser.
    let source: Retained<DragSource> = unsafe { msg_send![super(source), init] };
    // AppKit does not keep the source alive: kept until the next drag.
    CURRENT_SOURCE.with(|current| current.replace(Some(source.clone())));
    source.into_super().into()
}

/// The window that started the drag of `source`, if [`dragging_source`] made it.
pub(crate) fn source_window(source: &AnyObject) -> Option<Retained<AnyObject>> {
    let source = source.downcast_ref::<DragSource>()?;
    Some(source.ivars().window.clone())
}

thread_local! {
    static CURRENT_SOURCE: RefCell<Option<Retained<DragSource>>> = const { RefCell::new(None) };
}

struct SourceIvars {
    window: Retained<AnyObject>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop is implemented.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUIDraggingSource"]
    #[ivars = SourceIvars]
    struct DragSource;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for DragSource {}

    // SAFETY: the signatures are those of the protocol; the window class
    // implements both selectors with the same signatures.
    unsafe impl NSDraggingSource for DragSource {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn operation_mask(
            &self,
            session: &NSDraggingSession,
            context: NSDraggingContext,
        ) -> NSDragOperation {
            let window = &*self.ivars().window;
            // SAFETY: see above.
            unsafe {
                msg_send![window, draggingSession: session, sourceOperationMaskForDraggingContext: context]
            }
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn ended(&self, session: &NSDraggingSession, point: NSPoint, operation: NSDragOperation) {
            let window = &*self.ivars().window;
            // SAFETY: see above.
            unsafe {
                let _: () = msg_send![window, draggingSession: session, endedAtPoint: point, operation: operation];
            }
        }
    }
);
