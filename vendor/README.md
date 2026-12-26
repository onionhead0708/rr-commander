# Vendored, patched GPUI

| Directory | Upstream | Version |
|---|---|---|
| `gpui-pre/` | crates.io `gpui-pre` (Zed's `gpui`) | 0.3.9 = zed@93d745668805029476e6d7fbb19652116fed51de |
| `gpui-pre-linux/` | crates.io `gpui-pre-linux` (Zed's `gpui_linux`) | 0.3.9, same Zed revision |
| `gpui-pre-macos/` | crates.io `gpui-pre-macos` (Zed's `gpui_macos`) | 0.3.9, same Zed revision |
| `gpui-pre-windows/` | crates.io `gpui-pre-windows` (Zed's `gpui_windows`) | 0.3.9, same Zed revision |

`gpui-component` 0.8 pins `gpui-pre =0.3.9`, so these are the versions we fork.
The root `Cargo.toml` swaps them in with `[patch.crates-io]`. All other
`gpui-pre-*` crates come unmodified from crates.io.

These directories are copies of the published crates (Apache-2.0) plus our
patches. The patches are Apache-2.0 too, so they can go back upstream: do not
add GPL headers here.

## Patches

`patches/*.patch` holds every change against the pristine crates.io sources,
which are in `~/.cargo/registry/src/*/gpui-pre{,-linux,-macos,-windows}-0.3.9`. When you change
anything under `vendor/`, regenerate the patch so the patch file and the tree stay in sync.
The patches apply in order: pristine + 0001 + 0002 + 0003 + 0004 + 0005 + 0006 + 0007 + 0008 + 0009 + 0010 + 0011 + 0012 = this tree.

### 0001 — platform drag source

`Window::start_platform_drag(DragSourceRequest)` starts an outbound OS drag
*immediately*, from inside the input handler, with a MIME list, a lazy data
writer and a session event callback (`DragSourceEvent`: target accepted, action
changed, dropped, finished(action), cancelled).

- `gpui-pre/src/platform_drag.rs` (new): the API types.
- `gpui-pre/src/{gpui,platform,window}.rs`: module export, a
  `PlatformWindow::start_platform_drag` method that returns `Unsupported` by
  default, and the `Window` wrapper.
- `gpui-pre-linux/src/linux/wayland/platform_drag.rs` (new): Wayland
  implementation (`wl_data_source` with the button-press serial, actions,
  `send` → writer with the fd made blocking, `dnd_finished`/`cancelled`).
- `gpui-pre-linux/src/linux/wayland/{client,window}.rs`: a new
  `DataSourceKind::PlatformDrag`, a state field and a dispatch hook.

Why not GPUI's built-in `external_drag_payload`: it starts an in-app drag and
promotes it to an OS drag when the pointer leaves the window. That is the
hybrid model dblcmdr rules out (PLAN.md §3.1, §5). It also offers only
`text/uri-list` and reports no outcome. That code is untouched; we just don't
use it.

### 0002 — drag icon and inbound drop formats

Apply after 0001. ADR-000016 and ADR-000017.

- `gpui-pre/src/platform_drag.rs`: `DragIcon` (RGBA + hotspot) and
  `DragSourceRequest::icon`, and `PlatformDropData`.
- `gpui-pre/src/{platform,window}.rs`: `Window::set_platform_drop_formats` and
  `Window::platform_drop_data`. Both are new `PlatformWindow` methods that
  default to doing nothing / `None`. `ExternalPaths` and `FileDropEvent` are
  unchanged, so the crates.io macOS and Windows backends still build.
- `gpui-pre-linux/src/linux/wayland/platform_drag.rs`: icon surface (memfd
  `wl_shm` buffer, `attach` offset before `wl_surface` v5 / `offset` from v5),
  plus receiving and reading the extra drop formats.
- `gpui-pre-linux/src/linux/wayland/{client,window,clipboard}.rs`: read the
  extra formats with the uri-list on drag enter, keep them on the window
  until the drop or leave has been dispatched, and add a `DataOffer::mime_types`
  accessor.

### 0003 — X11 drag source (XDND)

Apply after 0002. ADR-000018.

- `gpui-pre-linux/src/linux/x11/platform_drag.rs` (new): XDND v5 source
  (selection owner, XI2 pointer grab, keyboard grab, target search with
  `XdndProxy`, Enter/Position/Status/Leave/Drop/Finished, asynchronous
  `SelectionRequest` replies through pipes, icon window, Esc and Shift/Ctrl).
- `gpui-pre-linux/src/linux/x11/client.rs`: module hook, a state field, an
  intercept at the top of `process_x11_events`, and the XDND target reading the
  extra drop formats. Also a fix: the target read only 4 KiB of `XDND_DATA`;
  it now reads the whole property.
- `gpui-pre-linux/src/linux/x11/window.rs`: atoms, drop-format state, and the
  `PlatformWindow` methods.
- `gpui-pre-linux/Cargo.toml`: x11rb `shape` feature (icon window without a
  compositor).

GPUI's own test suite cannot be built from the crates.io package (it needs
Zed's assets and dev-dependencies). Tests of the fork's types live in
`examples/dnd-lab/src/lib.rs` (`fork_tests`).

Not done yet: macOS and Windows backends, XDS (deferred, ADR-000022), INCR for X11 transfers
above the maximum request size.

### 0004 — own windows may skip the file list of their drag

Apply after 0003. ADR-000021.

- `gpui-pre/src/platform_drag.rs`: `DragSourceRequest::self_drop_reads_file_list`.
- `gpui-pre-linux/src/linux/wayland/{platform_drag,client}.rs`: the drag
  remembers the flag; on drag enter during our own drag the file list is not
  requested and an empty path list is not rejected.
- `gpui-pre-linux/src/linux/x11/{platform_drag,client}.rs`: the XdndEnter of
  our own drag skips the `XDND_DATA` conversion; the target enters once the
  extra formats are read, through a shared `xdnd_entered` helper that also
  finishes a waiting drop.

### 0005 — clipboard data in any MIME type

Apply after 0004. ADR-000040.

- `gpui-pre/src/{platform,app}.rs`: `Platform::write_clipboard_formats` and
  `read_clipboard_format` (default: ignored / `None`), with `App` wrappers.
  Data is a list of (MIME type, bytes), most preferred first.
- `gpui-pre-linux/src/linux/{platform,display_connection}.rs`: dispatch.
- `gpui-pre-linux/src/linux/wayland/{client,clipboard}.rs`: a clipboard data
  source offering each MIME type; `send` serves the matching bytes; a text
  format also answers `read_from_clipboard`; reading picks the first offered
  type, from our own data when we own the selection.
- `gpui-pre-linux/src/linux/x11/{client,clipboard}.rs`: MIME types interned
  as atoms for the existing selection server and reader.

### 0006 — clipboard data in any MIME type on macOS

Apply after 0005. ADR-000082. The API is that of 0005.

- `gpui-pre-macos/src/pasteboard.rs`: `write_formats` and `read_format`.
  `text/uri-list` becomes one pasteboard item per file with its file URL and is
  read back from them; `text/plain` is the string type; any other MIME type
  gets a type name made from it. With tests (they run on a Mac only).
- `gpui-pre-macos/src/platform.rs`: the two `Platform` methods.
- `gpui-pre-macos/Cargo.toml`: more `objc2-app-kit` and `objc2-foundation`
  classes (also for 0007); no warnings about the deprecated `cocoa` crate.

### 0007 — platform drag source on macOS

Apply after 0006. ADR-000083.

- `gpui-pre/src/platform_drag.rs`: `DragSourceRequest::files`, the dragged
  files one by one, as paths or as promises (`DragFile`, `DragFilePromise`).
  Wayland and X11 ignore it.
- `gpui-pre-macos/src/platform_drag.rs` (new): dragging items with file URLs
  or `NSFilePromiseProvider`s, the drag image, the allowed operations, the end
  of the drag, and the formats for the app's own windows.
- `gpui-pre-macos/src/window.rs`: `start_platform_drag` from the left or right
  mouse press, `set_platform_drop_formats`, `platform_drop_data`; windows take
  our own promise drags, answer with an operation the source allows, and
  report the modifier keys during a drag. GPUI's own `start_external_drag`
  works as before.

### 0008 — a dragging source object of its own on macOS

Apply after 0007. ADR-000085.

- `gpui-pre-macos/src/platform_drag.rs`: `GPUIDraggingSource`, which forwards
  the two `NSDraggingSource` calls to the window, as Double Commander's
  `TCocoaDragSource` does. With the window as the source, Finder moved the
  app bundle in place of the first dragged file once the app had been
  installed by a Finder drag. Every dragged URL is logged at debug.
- `gpui-pre-macos/src/window.rs`: `start_platform_drag` passes that object.
- `gpui-pre-macos/Cargo.toml`: `NSDraggingSession` feature.

### 0009 — own drags are recognised again on macOS

Apply after 0008. ADR-000085.

- `gpui-pre-macos/src/platform_drag.rs`: `source_window`, the window behind a
  `GPUIDraggingSource`.
- `gpui-pre-macos/src/window.rs`: `own_platform_drag` goes through it. It still
  expected the window itself as the source, so since 0008 the app's own windows
  took their own drags for those of another app: no drop formats, and drags of
  promises only were refused.

### 0010 — platform drag source on Windows

Apply after 0009. ADR-000152. The first change to `gpui-pre-windows`.

- `gpui-pre-windows/src/platform_drag.rs` (new): `IDataObject` and `IDropSource`
  for `DoDragDrop`. `text/uri-list` is `CF_HDROP`; with promised files it is
  asked for after the drop only, while messages go on being handled. Other
  MIME types are registered formats. The drag image, and asynchronous reading
  by the target.
- `gpui-pre-windows/src/events.rs`: `WM_GPUI_START_DRAG`, on which the drag runs,
  and `report_modifiers`.
- `gpui-pre-windows/src/window.rs`: `start_platform_drag` posts that message;
  `set_platform_drop_formats`, `platform_drop_data`; the drop target reads
  those formats, skips the file list of our own drags if asked to, and
  reports the modifier keys.

### 0011 — drops count as using the mouse

Apply after 0010. A bug of GPUI on every system: after a key press nothing is
"hovered" until the mouse moves in the window, and a drag from another
program does not count as that. So a file dropped after a key press was
ignored, and nothing under the drag was highlighted.

- `gpui-pre/src/window.rs`: `PlatformInput::FileDrop` sets the input modality to
  the mouse.

### 0012 — UTF-8 and long paths in the Windows manifest

Apply after 0011. ADR-000154. Functions of plugins and libraries that take
"ANSI" text get UTF-8, and paths may be longer than 260 characters.

- `gpui-pre/resources/windows/gpui.manifest.xml`: `activeCodePage`,
  `longPathAware`.
