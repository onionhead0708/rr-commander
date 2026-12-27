# dblcmdr — Development Plan

A twin-panel file manager written in Rust, modelled on Double Commander
(reference source: `../doublecmd`, Free Pascal / Lazarus). Not a line-by-line
port: we re-implement the architecture, and use the Pascal code as the
behavioural specification.

Status: **Phase 3** nearly done, Phase 4 begun (as of 2026-12-22). Phases 1 and 2 are done;
the open Phase 0 rows (macOS, Windows, other desktops) come after all other
work (ADR-000042). Started 2026-12-05.

Architecture decisions are recorded one per file in
[docs/adr/](docs/adr/index.md); this plan explains them, the ADRs are the record.

---

## 1. Goals and non-goals

### Goals
1. Twin-panel, keyboard-first file manager on **Linux (Wayland + X11), macOS, Windows**.
2. **Drag and drop that works everywhere** — into and out of the app, between
   panels, with native file managers, browsers, Electron apps and sandboxed
   (Flatpak) apps. This is the #1 reason for the project.
3. Fast with huge directories (100k+ entries) and slow/remote file systems:
   all I/O off the UI thread, virtualized lists.
4. Compatibility with the Total Commander plugin ABI (WCX, WFX, WDX, DSX) so
   the existing plugin ecosystem keeps working.
5. Import of existing Double Commander settings (`doublecmd.xml`,
   `shortcuts.scf`, hotlist, saved tabs, column sets).

### Non-goals (for now)
- Pixel-identical copy of the Double Commander UI.
- WLX (lister) plugins — they embed native child windows (ADR-000128).
- Built-in text editor beyond a simple one; built-in terminal.

---

## 2. Findings from the Double Commander code base

| Area | Upstream location | Size (lines) | Port strategy |
|---|---|---|---|
| Whole program | `src/` (516 units) | ~271k | Re-architect, don't transliterate |
| File sources (VFS) | `src/filesources/` | ~37k | → `dc-core` trait + backend crates |
| File views | `src/fileviews/` | ~14k | → GPUI virtualized list/table |
| Platform glue | `src/platform/` | ~67k | Mostly replaced by Rust crates |
| Commands | `src/umaincommands.pas` | 221 `cm_*` | → GPUI actions, same names |
| Plugin SDK | `sdk/` (wcx/wfx/wdx/wlx/dsx) | C ABI | → `dc-plugins` via `libloading` |
| Big dialogs | `fmain`, `fviewer`, `fFindDlg`, `fmultirename`, `fsyncdirsdlg` | 2–8k each | Re-implement by priority |

Key upstream abstractions worth keeping (conceptually):
- `IFileSource` (`src/filesources/ufilesource.pas`): list, copy (in/out),
  move, delete, wipe, split/combine, checksum, statistics, set-property,
  execute; capabilities (`GetOperationsTypes`, `GetProperties`).
- `TFileSourceOperation` + operations manager: background, pausable, queued
  operations with progress and "ask user" callbacks.
- Command layer `cm_*` with parameters, bound to hotkeys/toolbar/menus.

Key upstream problem: **toolkit layering** —
Pascal → LCL → {Qt5, Qt6, GTK2, GTK3, Cocoa, Win32} → OS. Most platform bugs,
DnD in particular, come from this.

---

## 3. Root causes of the Linux / macOS drag-and-drop failures

Files: `src/platform/udragdropex.pas`, `udragdropqt.pas`, `udragdropgtk.pas`,
`udragdropcocoa.pas`, `unix/ufiletransferportal.pas`,
`src/fileviews/ufileviewwithmainctrl.pas`, `src/fileviews/ufileview.pas`.

1. **Hybrid internal/external drag.** A drag starts as an LCL `DragManager`
   drag and is "transformed" into an OS drag when `WindowFromPoint()` reports
   that the cursor left the app (`TransformDraggingToExternal`). That needs a
   global pointer grab and global coordinates. Wayland and Cocoa provide
   neither (`IsDragTransformSupported` returns False), so those paths fall back
   to a second code path. Two behaviours, many toolkit-specific patches.
2. **Wayland input serial.** `wl_data_device.start_drag` must carry the serial
   of the input event that started the drag. Starting late (through LCL
   indirection) makes the compositor silently refuse the drag.
3. **Toolkit friction.** Qt viewport vs scroll-area event hooks; GTK
   `DragManager` keeps mouse capture; GTK2 under XWayland bridging; Cocoa async
   vs Win32 blocking drag sessions; macOS version breakage (#2988).
4. **Virtual files are exported as fake paths.** `TFileView.BeginDragExternal`
   always offers `FSFile.FullPath`. For archive/FTP/SFTP/WFX entries that path
   does not exist; targets receive nothing. No XDS (X11), no
   `NSFilePromiseProvider` (macOS). Only Windows *inbound* handles virtual files.
5. **Narrow formats.** Only `text/uri-list` and `text/plain` (+ portal key
   recently). No browser formats (`text/x-moz-url`, image bytes), no
   `x-special/gnome-copied-files`, no in-process rich payload.

---

## 4. UI framework decision

**Choice: GPUI** (Zed's UI framework) + **gpui-component** for widgets,
pinned and **forked** so we can extend the platform layer.

Why:
- Native platform backends (Cocoa, Win32, Wayland, X11) without GTK/Qt in
  between — removes root cause 3.
- GPU rendering, proven virtualized lists, first-class actions + keymaps
  (matches `cm_*` commands).

Known gaps we must fill ourselves (in the fork, ideally upstreamable):
- **Outbound OS drag** (drag files out to other apps) — does not exist.
- File clipboard (GPUI clipboard is text/image only).
- Native context menus / "Open with" integration (can be custom-drawn).

Fallback if Phase 0 fails: **iced/libcosmic** (COSMIC Files proves Wayland DnD
in Rust) or **Tauri** (mature outbound DnD via `drag` crate, webview UI).
See README "UI framework options" for the full comparison.

---

## 5. Drag-and-drop design

### Principles
1. **One drag model.** Every drag — including panel-to-panel — is an OS drag
   from the start. No internal→external transformation.
2. **Start synchronously** in the input handler that crosses the drag
   threshold, using the button-press serial (Wayland) / `NSApp.currentEvent`
   (macOS).
3. **Self-recognition.** Always offer a private MIME
   `application/x-dblcmdr-drag-session` carrying a session id; in-app drop
   targets use it to fetch the rich in-memory payload (file-source refs,
   virtual files, chosen action) instead of parsing URIs.
4. **Virtual files are promises, not paths.**

### Fork API and `dc-dnd` (as built)
```rust
// GPUI fork (vendor/patches 0001–0004; ADR-000011, 16, 17, 21)
impl Window {
    pub fn start_platform_drag(&mut self, request: DragSourceRequest) -> Result<(), StartDragError>;
    pub fn set_platform_drop_formats(&mut self, mime_types: Vec<String>);
    pub fn platform_drop_data(&self) -> Option<PlatformDropData>;
}
pub struct DragSourceRequest {
    pub mime_types: Vec<String>,          // most preferred first
    pub actions: DragActions,             // COPY | MOVE | LINK | ASK
    pub write_data: DragDataWriter,       // (mime, sink) → writes lazily
    pub on_event: DragEventHandler,       // TargetAccepted | ActionChanged | Dropped | Finished(action) | Cancelled
    pub icon: Option<DragIcon>,
    pub self_drop_reads_file_list: bool,  // false: own windows use the session format only
}

// dc-dnd (UI-independent; ADR-000004, 12, 20)
pub struct DragPayload { pub session_id: Uuid, pub items: Vec<DragItem> }
pub enum DragItem { Path(PathBuf), Promise(Arc<dyn FilePromise>) }
pub trait FilePromise: Send + Sync {
    fn name(&self) -> &str;
    fn is_dir(&self) -> bool;
    fn size_hint(&self) -> Option<u64>;
    fn write_to(&self, dest: &Path, cancel: &Cancel) -> io::Result<()>;
}
impl DragSource {   // formats, lazy writers, promise staging
    pub fn with_options(payload: DragPayload, options: DragSourceOptions) -> Self;
    pub fn mime_types(&self) -> impl Iterator<Item = &'static str>;
    pub fn write(&self, mime_type: &str, sink: File);   // background thread
    pub fn ended(&self, dropped: bool);
    pub fn from_session_data(data: &[u8]) -> Option<Self>;
}
```

### Per-platform implementation
| Platform | Source (drag out) | Target (drop in) |
|---|---|---|
| Wayland | `wl_data_source` + `start_drag` with press serial; offers session MIME, `application/vnd.portal.filetransfer`, `text/uri-list` (CRLF), `text/plain`; handle `dnd_actions`/`action`/`dnd_finished`/`cancelled`; icon surface. Virtual files: extract to temp dir lazily on `send` (progress UI) | `wl_data_offer`, prefer session → portal → uri-list → moz-url → image → text |
| X11 | XDND source: `XdndAware` lookup, `Enter/Position/Status/Drop/Finished`, `XdndSelection` conversion, proxy windows, pointer grab, cursors; **XDS** (`XdndDirectSave0`) for virtual files deferred (ADR-000022) | GPUI already has XDND target; extend formats |
| macOS | `beginDraggingSessionWithItems:event:source:` on GPUI NSView (objc2); one `NSDraggingItem` per file URL; `NSFilePromiseProvider` for virtual files; `NSDraggingSource` delegate for operation mask/end | `NSDraggingDestination`, file URLs + promise receivers |
| Windows | OLE `DoDragDrop`, `CF_HDROP`; `CFSTR_FILEDESCRIPTOR`/`FILECONTENTS` + `IDataObjectAsyncCapability` for virtual files | `IDropTarget`, incl. virtual files (upstream #2577 logic) |

### Actions
Copy / move / link / ask from modifiers + platform conventions; right-button
drag shows the ask menu (as in Double Commander). Source never deletes after
an external "move" — the target performs the move (except promises).

### Test matrix (manual checklist + `dnd-lab` example app)
- Linux: GNOME Wayland, KDE Wayland, Sway, Xfce X11, XWayland targets.
  Targets: Nautilus, Dolphin, Thunar, Firefox/Chromium upload, VS Code,
  Telegram, GIMP, a Flatpak app.
- macOS: Finder, Mail, Safari upload, Slack, Preview.
- Windows: Explorer, Outlook, browser upload.
- Cases: 1 file, 1000 files, directory, file with spaces/unicode, archive
  entry (promise), SFTP entry, panel→panel, panel→same panel subfolder,
  cancel with Esc, drop onto tab header, drop onto toolbar.

### Test results
| Date | Desktop | Build | Row | Result |
|---|---|---|---|---|
| 2026-12-06 | GNOME Wayland (Ubuntu) | dnd-lab, Wayland outbound | → Nautilus (drag out) | ✅ manual |
| 2026-12-06 | GNOME Wayland (Ubuntu) | dnd-lab, GPUI inbound | Nautilus → dnd-lab (drag in) | ✅ manual |
| 2026-12-06 | GNOME Wayland (Ubuntu) | dnd-lab, Wayland outbound | → terminal (path inserted) | ✅ manual |
| 2026-12-06 | GNOME Wayland (Ubuntu) | dnd-lab, Wayland outbound | → browser upload field | ✅ manual |
| 2026-12-06 | Sway 1.11 headless | dnd-lab, Wayland outbound | 1 file → Nautilus (copy) | ✅ script |
| 2026-12-06 | Sway 1.11 headless | dnd-lab, Wayland outbound | 2 files, spaces + unicode → Nautilus | ✅ script |
| 2026-12-06 | Sway 1.11 headless | dnd-lab, Wayland outbound | directory (recursive) → Nautilus | ✅ script |
| 2026-12-06 | Sway 1.11 headless | dnd-lab, Wayland outbound | 1000 files → Nautilus | ✅ script |
| 2026-12-06 | Sway 1.11 headless | dnd-lab, Wayland in+out | panel → same window | ✅ script |
| 2026-12-06 | Sway 1.11 headless | dnd-lab, Wayland outbound | cancel with Esc | ➖ XFAIL: Sway gives the source no keys during a drag and does not cancel |
| 2026-12-06 | Sway 1.11 headless | dnd-lab, Wayland outbound | Shift → move | ➖ XFAIL: Sway does not map modifiers to actions; drop stays Copy |
| 2026-12-06 | Sway 1.11 headless | dnd-lab, Wayland in+out, drag icon | panel → same window, own session recognised (session MIME read on drop) | ✅ script |
| 2026-12-06 | Xvfb, no WM | dnd-lab, X11 outbound | 1 file → Nautilus (GTK4 X11, copy) | ✅ script |
| 2026-12-06 | Xvfb, no WM | dnd-lab, X11 outbound | 2 files, spaces + unicode → Nautilus | ✅ script |
| 2026-12-06 | Xvfb, no WM | dnd-lab, X11 outbound | directory (recursive) → Nautilus | ✅ script |
| 2026-12-06 | Xvfb, no WM | dnd-lab, X11 outbound | 1000 files (≈100 KB property) → Nautilus | ✅ script |
| 2026-12-06 | Xvfb, no WM | dnd-lab, X11 in+out | panel → same window, own session recognised | ✅ script |
| 2026-12-06 | Xvfb, no WM | dnd-lab, X11 outbound | cancel with Esc | ✅ script |
| 2026-12-06 | Xvfb, no WM | dnd-lab, X11 outbound | Shift → move negotiated (XdndActionMove confirmed and finished) | ✅ script |
| 2026-12-06 | Xvfb, no WM | dnd-lab, X11 outbound | Shift → move performed by Nautilus | ➖ XFAIL: Nautilus on X11 copies drops from other processes |
| 2026-12-06 | Xvfb, no WM | dnd-lab, X11 outbound | drag icon (3 items, shaped, no compositor) | ✅ screenshot |
| 2026-12-06 | GNOME Wayland (Ubuntu) | dnd-lab, Wayland outbound | 1 and 3 files → Nautilus | ✅ manual (portal key read; `TargetAccepted` repeated per motion: fixed, reported on change only) |
| 2026-12-06 | GNOME Wayland (Ubuntu) | dnd-lab, GPUI inbound | 1 and 3 files Nautilus → dnd-lab, not taken for an own session | ✅ manual |
| 2026-12-06 | GNOME 50.1 XWayland (native scaling ×2) → Nautilus (Wayland) | dnd-lab, X11 outbound | 1 file → Nautilus; self drop; Esc | ✅ manual, after two fixes: InputOnly bridge window was skipped, and Mutter places it in logical coordinates (see ADR-000018) |
| 2026-12-06 | Sway (headless) | dnd-lab, Wayland outbound | virtual file and nested virtual dir (promises) → Nautilus; virtual self drop writes nothing | ✅ scripted |
| 2026-12-06 | Sway (headless) | dnd-lab, Wayland outbound | Esc while a promise is written | XFAIL (Sway ignores Esc during drags) |
| 2026-12-06 | Xvfb, no WM | dnd-lab, X11 outbound | virtual file and dir → Nautilus; virtual self drop; Esc while writing removes staged files | ✅ scripted |
| 2026-12-09 | GNOME 50.1 Wayland (native scaling ×2) | dnd-lab, Wayland outbound | virtual file and nested virtual dir (promises) → Nautilus; Esc while `big.bin` is written removes its session dir; virtual self drop writes nothing (own session) | ✅ manual |
| 2026-12-09 | GNOME 50.1 XWayland (native scaling ×2) → Nautilus (Wayland) | dnd-lab, X11 outbound | virtual file and nested virtual dir (promises) → Nautilus; Esc while `big.bin` is written removes its session dir | ✅ manual |
| 2026-12-10 | GNOME 50.1 Wayland and XWayland (native scaling ×2) | dblcmdr (dc-ui), panels | panel → panel copy, Shift → move, several files; Esc cancels and writes nothing | ✅ manual |
| 2026-12-10 | GNOME 50.1 Wayland and XWayland (native scaling ×2) | dblcmdr (dc-ui), panels | panel → Nautilus, Nautilus → panel; archive entry → Nautilus (promise) | ✅ manual |
| 2026-12-10 | GNOME 50.1 Wayland (native scaling ×2) | dblcmdr (dc-ui), file clipboard | Ctrl+C/Ctrl+X → paste in Nautilus; copy/cut in Nautilus → Ctrl+V | ✅ manual |
| 2026-12-10 | Xvfb, no WM (scale 1 and 2) | dblcmdr (dc-ui), panels | right drag → drop menu at the drop point → copy | ✅ headless |
| 2026-12-12 | Xvfb, no WM | dblcmdr (dc-ui), panels | SFTP folder → local panel (copy) | ✅ headless; SFTP entry → Nautilus (promise) not checked yet |
| 2026-12-14 | Xvfb, no WM | dblcmdr, X11 in+out (after patch 0007) | panel → other panel, right button asks, archive entry → other panel | ✅ scripted |
| 2026-12-14 | macOS 26 (M3), Finder | dblcmdr build 160b779 | Cmd+C/V files; 1 file → Finder | ✅ manual |
| 2026-12-15 | macOS 26 (M3), Finder | dblcmdr build 36fbfd1, window as source | 5 pictures → Finder after a Finder install | ❌ app bundle moved instead of the 1st file (ADR-000085) |
| 2026-12-15 | macOS 26 (M3), Finder | dblcmdr build 36fbfd1, own source | 5 pictures → Finder after a Finder install | ✅ manual |
| 2026-12-15 | macOS 26 (M3) | dblcmdr build 36fbfd1 | window size after restart; Cmd+X/V; drag and Shift+drag ask copy/move; right drag asks; Esc cancels; zip entry → Finder; menu bar at the top; 1 file → Firefox | ✅ manual |
| 2026-12-15 | macOS 26.7 GitHub runner | dblcmdr build 160b779, scripted input | Cmd+C/X/V, drag copy, Shift move, Esc, right button asks, 1 and 4 files → Finder, zip entry → Finder (promise) and → panel, window place | ✅ scripted |

Automated subset: `examples/dnd-lab/scripts/headless-drag.sh` (headless Sway +
Nautilus on a private D-Bus; virtual input from the `wl-input` example), and
`headless-drag.sh --x11` (Xvfb without a window manager, Nautilus on GTK's X11
backend, input through xdotool).

Findings:
- GTK4 targets (Nautilus) **prefer `application/vnd.portal.filetransfer`** over
  `text/uri-list` when it is offered. If the target cannot redeem the key
  (e.g. it is on a different session bus than the portal we registered with),
  the drop fails with no fallback. Same behaviour as upstream DC. Watch for
  this in Flatpak and multi-session setups.
- On Wayland, Esc-to-cancel and modifier→action mapping belong to the
  compositor (Mutter does both; Sway does neither). The source cannot help:
  it gets no key events during the drag.
- On X11 the source owns both: it grabs the keyboard, cancels on Esc and
  proposes `XdndActionMove` with Shift.
- GTK X11 targets use the source's `XdndActionList` (if present) instead of
  the suggested action, so the source publishes it only for Ask.
- Nautilus on X11 performs a copy for drops from other processes even when
  Move was negotiated (`nautilus-list-base.c`, workaround for GTK MR 4982).
  A move to Nautilus on X11 therefore needs Nautilus or GTK to change.
- XWayland → Wayland drags go through Mutter's `XdndAware` *InputOnly* window,
  mapped over the Wayland window under the pointer. A source that skips
  InputOnly windows in its target search never reaches Wayland targets.
  With `xwayland-native-scaling` Mutter places that window in logical
  coordinates, away from the pointer; the source targets it whenever it is
  the topmost window (ADR-000018).
- GTK targets read the file list (Nautilus: the portal key) on *hover*, so
  file promises start being written before the drop (ADR-000020).
- Thunar 4.20.7 (X11) reads `text/uri-list` on hover and ignores an
  offered `XdndDirectSave0`, so XDS gains nothing while the file list is
  offered (ADR-000022).
- After a drop, staged promise files stay in `~/.cache/dblcmdr/drag/` until
  `Staging::remove_stale` removes them a day later (ADR-000020); only a
  cancelled drag removes its session directory at once. On GNOME, Nautilus
  asks once more for the portal key after Esc; the source logs "no data" and
  the drag ends as cancelled.
- The X11 pointer grab must be an XI2 grab: the button press holds an
  implicit XI2 grab, and a core `GrabPointer` fails against it with AlreadyGrabbed.

---

## 6. Architecture (Cargo workspace)

```
dblcmdr/
├── crates/
│   ├── dc-core/          # File model, FileSource trait, operations, queue, events (no UI deps)
│   ├── dc-vfs-local/     # Local FS: fast listing, watcher (notify), attributes, xattrs
│   ├── dc-vfs-archive/   # zip, tar(.gz/.xz/.zst), 7z, rar (read) — or libarchive
│   ├── dc-vfs-net/       # SFTP, SCP (russh), FTP (suppaftp), SMB (smb2); MTP later
│   ├── dc-vfs-trash/     # trash crate
│   ├── dc-plugins/       # TC plugin ABI: WCX, WFX, WDX, DSX (libloading, out-of-process host)
│   ├── dc-config/        # Settings, keymaps, Double Commander config import
│   ├── dc-platform/      # Icons, open-with/associations, mounts/drives, file clipboard
│   ├── dc-dnd/           # DragPayload building, format encode/decode, promise providers
│   └── dc-ui/            # GPUI app: panels, tabs, dialogs, actions
├── vendor/gpui-pre*/     # patched gpui-pre 0.3.9 (+ gpui-pre-linux) via [patch.crates-io]; see vendor/README.md
├── examples/dnd-lab/     # Phase-0 spike + manual DnD test bench
└── docs/
```

### Core model
As built so far (ADR-000023); the rest of the sketch (`uri`, `open_read`,
`create_operation`, `parent`) is added when the archive and remote sources
need it.
```rust
pub trait FileSource: Send + Sync {                    // blocking; call on worker threads
    fn capabilities(&self) -> Capabilities;
    fn list(&self, dir: &Path, batch_size: usize) -> Result<Listing, SourceError>; // iterator of batches
    fn real_path(&self, p: &Path) -> Option<PathBuf>;  // Some for local FS → drag as path
}
pub trait Operation: Send {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError>;
}
// OpContext: check() (pause/cancel), ask(Question) -> Answer, progress(&Progress)
// spawn_operation(name, op, asker) -> OperationHandle { control, events }
```
- One thread per operation; the UI holds a `Control` and reads
  `OperationEvent`s (state, throttled progress, `Finished`) from a channel.
- `ask()` (overwrite? retry? skip?) is a request/response message
  (`ChannelAsker` → `PendingQuestion::answer`), so the core never depends on
  UI types. Questions carry the upstream choice lists.
- Listing streams batches so the first rows render immediately.

### Commands
Keep Double Commander command names (`cm_Copy`, `cm_ViewHistory`, …) as GPUI
action names → hotkey files and toolbars can be imported.

---

## 7. Phases

### Phase 0 — DnD spike, go/no-go (3–5 weeks)
- [x] Fork/pin `gpui` (`gpui-pre` 0.3.9, vendored); minimal window with a list of real files (`dnd-lab`).
      `gpui-component` not wired in yet (pin: 0.8, matches `gpui-pre =0.3.9`).
- [ ] Wayland outbound drag (uri-list + portal + session MIME). *Implemented
      (`Window::start_platform_drag`, `dc-dnd`), with drag icon (ADR-000016) and the
      session MIME read on in-app drops (ADR-000017); awaiting the §5 test matrix
      (KDE, Flatpak, browsers, Electron) and a visual check of the icon on a real
      compositor.*
- [ ] macOS outbound drag (file URLs). *Implemented with file promises (ADR-000083),
      and the file clipboard (ADR-000082); own dragging source object (ADR-000085).
      Checked on an M3 Mac (copy/paste, 1 and 5 files → Finder) and on GitHub's
      macOS 26 runner (scripted input), Firefox; Mail, Safari, Slack, Preview rows open.*
- [ ] X11 outbound drag (XDND source). *Implemented in the fork (ADR-000018), icon
      window, Esc/Shift handled by the source; scripted on Xvfb (ADR-000019). Awaiting
      manual rows on real X11 desktops (Xfce, KDE X11, XWayland targets). No INCR yet;
      XDS deferred (ADR-000022).*
- [ ] Virtual files as file promises (ADR-000004). *Wayland and X11 fallback: written
      into a staging directory on the first file-list request (ADR-000020); own windows
      skip the file list (ADR-000021); dnd-lab virtual folder (F12) and headless cases.
      XDS deferred (ADR-000022). Next: `NSFilePromiseProvider` / `CFSTR_FILEDESCRIPTOR`.*
- [ ] Windows outbound drag (OLE).
- [ ] Window frames on macOS and Windows (ADR-000050): check the system
      title bar is used and our own is not drawn; on macOS the main menu goes to
      the screen's menu bar (`chrome::MENU_IN_WINDOW`) — check it appears there.
- [ ] Inbound drops with extended formats on all platforms.
- [x] Run the test matrix (§5). **Decision**: continue with GPUI or switch to fallback.
      *Go, 2026-12-10 (ADR-000042), on the GNOME, Sway and Xvfb results.
      macOS, Windows and the other desktops' rows are done after all other
      work; the open items above wait for that.*

### Phase 1 — Headless core (parallel with Phase 0) — done 2026-12-09
- [x] `dc-core`: model, `FileSource`, operation queue, progress/ask protocol.
      *Model, `FileSource`, operation thread with pause/cancel, progress and
      ask protocol, copy names (ADR-000023), queues (ADR-000026), moving
      operations within and between queues (ADR-000027), watch model with
      merged batches (ADR-000028).*
- [x] `dc-vfs-local`: listing, copy/move/delete with conflict rules, symlinks,
      attributes/timestamps preservation, watcher. *Listing, copy/move
      (ADR-000024), delete and create directory (ADR-000025), watcher on
      `notify` (ADR-000028), owner and extended attributes (ADR-000029), with
      tests. Windows ACLs and data streams later.*
- [x] `dc-vfs-archive`, `dc-vfs-trash`. *Trash on the `trash` crate
      (ADR-000030). Archives: zip and tar (gz/bz2/xz/zst) read/write, 7z
      read-only (ADR-000031); RAR left out; external archivers
      (`multiarc.ini`) in Phase 3.*
- [x] `dc-config` with DC import (read-only first). *Own settings in TOML;
      import of `doublecmd.xml` file operations and column sets, the
      shortcut file and file colours (ADR-000032).*
- [x] Unit + integration tests; behaviour cross-checked against upstream.
      *131 tests across the workspace (temp dirs, a throw-away freedesktop
      trash, hand-made DC config fixtures); each port cites its upstream
      source and lists deliberate differences in its ADR.*

### Phase 2 — Minimum usable file manager — done 2026-12-10
- [x] Two panels, tabs, column view (sort, colors by type, selection model).
      *Archives open in panels like folders (ADR-000033).*
- [x] Path bar, drive/mount bar, command line, quick search/filter.
- [x] F3–F8 operations with progress window and queue. *Progress strip
      instead of a window; F3/F4 external (ADR-000035, ADR-000036).*
- [x] System icons, open / open-with (ADR-000037). *Checked on GNOME.*
- [x] DnD + file clipboard integrated from Phase 0. *ADR-000039,
      ADR-000040, fork patch 0005; checked headless on X11 and on GNOME 50
      (Wayland + XWayland, against Nautilus) on 2026-12-10.*
- [x] Keymap compatible with DC (ADR-000034).
- [x] Visual pass at scale 2 (ADR-000041). *Menus at the pointer, checked
      on GNOME 50 ×2. 179 tests across the workspace; the UI is checked
      headless on Xvfb (`.claude/skills/headless-ui-test`) and in two
      desktop batches on GNOME.*

### Phase 3 — Power features
- [x] Find files, core (ADR-000045): masks, excludes, depth, links, text
      in several encodings, date/size/attributes; own window; go to file,
      view/edit, feed to panel.
- [x] Find files, rest (ADR-000055): saved templates (with import of
      upstream's), duplicates, search in archives, replace, field
      histories. WDX conditions (ADR-000071), DSX plugins (ADR-000072). Office files (ADR-000133). *Later:
      `>template` masks, saving histories across restarts.*
- [x] Multi-rename core (Ctrl+M, ADR-000046): masks, find/replace, styles, counter, live preview, swaps via temporary names.
- [x] Multi-rename rest (ADR-000056): presets, `[V:x]` variables, rename log,
      names lists (file, clipboard, editor), upstream keys,
      content-plugin fields (ADR-000071). *Later: options page, undo.*
- [x] Compare (ADR-000057): `cm_CompareContents` in an external diff tool
      (detected or `[differ]`; asks to install OxideMerge/Meld, WinMerge on
      Windows), `cm_CompareDirectories`, `cm_SyncChangeDir`.
- [x] Brief + thumbnail views (ADR-000067): per tab, upstream keys and
      options, previews through the shared desktop cache. *No built-in
      viewer/editor (ADR-000036). Later: scrolling while dragging near an
      edge, options page.*
- [x] Directory hotlist (ADR-000047): Ctrl+D popup with sub-menus and
      mnemonics, add current/selected dirs, targets and sorts, commands,
      editor window (Ctrl+Shift+D), import from DC.
- [x] Big listings stay responsive (ADR-000048): rows merged in a few
      times a second, Esc stops a listing (flat view of a whole home dir).
- [x] Main menu (ADR-000049): upstream's menu under the title bar, implemented
      commands only. *Keyboard opening, check marks and the Tab Options
      sub-menu with upstream's four tab lock modes: ADR-000060.*
- [x] Toolbar (ADR-000051): upstream items and default bar, import, embedded
      `cm_*` icons, commands/programs/menus, percent variables
      (`dc_core::params`), editor window (`cm_ConfigToolbars`, right click).
      *Later: middle toolbar, button drag and drop, Cut/Copy/Paste/CD,
      `cm_ExecuteToolbarItem`, TC `.bar` import.*
- [x] Favorite tabs (ADR-000052): import of `favoritetabs.xml` and options,
      `cm_*FavoriteTabs` with upstream load/keep/resave rules, popup and
      Favorites menu entries, editor window (`cm_ConfigFavoriteTabs`).
      *Open tabs come back after a restart: ADR-000079, with the
      window's size and place: ADR-000084. Later: export to
      `favoritetabs.xml`.*
- [x] Hotlist rest (ADR-000053): special dirs in the popup and the editor's
      path helper, relative-path options, `.hotlist` import/export, backup
      and restore. *Later: TC `wincmd.ini` (Windows), tree-view menu,
      missing-drive check, tree drag and drop.*
- [x] `dc-plugins`: WCX + WFX first, then WDX (custom columns), DSX.
      *WCX reading done (ADR-000068): list, copy out, test, drag out,
      plugin questions, in a helper process. Packing, deleting and moving
      done (ADR-000069), on a copy that is checked before it replaces the
      archive. WFX done (ADR-000070): `wfx://` list of plugins, copying,
      moving, deleting, folders, Enter and Alt+Enter, passwords in the
      keyring, promises out, disconnect. WDX done (ADR-000071): columns and
      sorting filled in the background, Find Files conditions, Multi-rename
      masks. DSX done (ADR-000072): search plugins in Find Files, their
      results checked against the form, and our own `locate` search in
      place of `dsxlocate` (ADR-000073). WDX scripts in Lua done
      (ADR-000074). Columns and icons of WFX plugins done (ADR-000075).
      Opening files and archives inside archives done (ADR-000076).
      Plugins window done (ADR-000077).
      Encryption when packing (ADR-000110). Find Files in plugin archives
      (ADR-000111).
      Later: translated field names, the plugins' own dialogs, Find Files in
      WFX file systems.*
- [x] `dc-vfs-net`: SFTP, FTP, FTP over TLS in panels (ADR-000066):
      "Connect to server" window, quick connect, transfers through the
      operation queue, promises out, sync dirs. Nothing on a network (or a
      dead mount) is waited for on the UI thread.
      *Later: server ↔ archive moves,
      dropping onto other apps as Move, MTP.*
- [x] External archivers (`multiarc.ini`), moved here from Phase 1
      (ADR-000031). *ADR-000109: upstream's addons through
      `dc_vfs_archive::multiarc`, after our own readers and WCX plugins;
      7z writable with 7-Zip; own `multiarc.ini`, Double Commander's taken
      over once; Options ▸ Archivers. Passwords and "Encrypt" when packing
      (ADR-000110). Later: volumes, `%S` parameters, self-extracting
      archives.*
- [x] Carried-over commands: `cm_CalculateSpace`, `cm_CountDirContent`,
      `cm_PackFiles`/`cm_ExtractFiles` dialogs, `cm_TestArchive`,
      `cm_FileProperties`, `cm_DirHistory`, `cm_ShowCmdLineHistory`,
      `cm_ShowTabsList`, `cm_FlatView`, `cm_Wipe`, `cm_EditComment`
      (ADR-000043). `cm_QuickView`: ADR-000128.
- [x] Flat view Path column (ADR-000044).
- [x] Sorting, view and column set remembered per folder (ADR-000100): local
      folders in `folders.toml`, archives/servers for the session, `inherit`
      option, reset button/commands, Options ▸ Folder views.
- [x] Configurable column sets: the imported `ColumnsSets` drive the panel
      (order, widths, functions such as `GETFILEPATH`), user-defined
      positions for every column, including Path (ADR-000044).
      *ADR-000058; later: custom fonts/colours per set, auto-fill
      columns option.*
- [x] Synchronize directories (`cm_SyncDirs`): native window, works in
      archives and through the operation queue (after column sets,
      ADR-000057). *ADR-000059; later: archive ↔ archive, delete empty
      dirs after the run, verify, templates, saved options.*
- [x] Still carried over from Phase 2: move out of / into archives and
      archive → archive (ADR-000061, also Alt+F5 "Move to archive");
      links by drag and drop (ADR-000062, with `cm_SymLink` /
      `cm_HardLink`); a separate progress window (ADR-000063); comments
      following files on copy/move/delete and shown in the panel
      (ADR-000064); MIME by content for files without a known extension
      (ADR-000065).
- [ ] Icons (ADR-000088): own toolbar line icons (coloured by kind in light,
      light grey in dark), new app icon, `dblcmdr.desktop` +
      `scripts/install-linux-desktop.sh` for the Dock. *GNOME-checked 2026-12-15:
      Dock icon after the install script, toolbar in light and dark. Mac
      app icon checked on the user's M3 (build d58f505).*
- [ ] Options window (`cm_Options`, upstream `foptions.pas` and its ~50
      frames). *First round (ADR-000087): Fonts; Tools ▸ Viewer, Editor,
      Differ; Terminal (ADR-000086). Desktop-checked on GNOME 2026-12-15:
      main font size/bold, path font, external viewer by F3, F9 unchanged. The page
      scrolls with a scrollbar (the user found only the wheel worked).*
      *Page plan (2026-12-16, one page at a time, upstream tree order
      `doublecmd/src/frames/foptionsframe.pas:368`; pages over settings
      dblcmdr already has come first):*
      - [x] File operations (ADR-000090): progress kind, read-only flag,
            trash, the 8 confirmations, buffer, wipe passes, comments,
            skip errors, duplicate-name style.
      - [x] Mouse ▸ Drag & drop (ADR-000091): dialog after a drop, drop copies vs moves.
      - [x] Files views ▸ Brief view, Thumbnails (ADR-000092).
      - [x] Colors ▸ File types (ADR-000093).
      - [x] Keyboard ▸ Hot keys (ADR-000095; keys work after a restart).
      - [x] Custom columns, Plugins, Toolbar, Favorite tabs, Directory
            hotlist: pages that open the editors that exist; tree in
            upstream's order (ADR-000094).
      - [x] Folder tabs (ADR-000096): the options dblcmdr can honour now.
      - [x] Ignore list (ADR-000101): settings, panel filter, import.
      - [x] Auto refresh (ADR-000102).
      - [x] Quick search/filter (ADR-000103).
      - [x] Behavior, Layout, Tooltips, Misc, Configuration (ADR-000104..108)
      - [x] Language (ADR-000113).
      - Not planned: Editor colours (no built-in
        editor), WLX (ADR-000128), Log (no log window), iCloud (macOS later).

- [x] Smaller commands and mouse work found missing by a comparison with
      upstream (2026-12-22, ADR-000114): saved selections, tab commands and
      menu, sorting one side, divider and panels one above the other, menus
      on the right button, side and middle mouse buttons, Ctrl+wheel, list of
      all commands (Shift+F12), macOS Command keys and volumes, unmounting.
- [x] Copy/move options in the dialog, with verify and the free-space question
      (ADR-000115). Reserving space, correcting links and
      property errors: ADR-000135. Append and
      resume: ADR-000138. *Later: wildcards in the target.*
- [x] Checksums: create, verify, compare with a pasted one; split and
      combine files (ADR-000116). *Later: order of the parts by hand,
      opening the checksum file afterwards.*
- [x] Trash list (ADR-000117); sorting rules, date and size formats
      (ADR-000118); times, owner and group (ADR-000119); tabs moved with the
      mouse, files dropped on tabs (ADR-000114).
- [x] Renaming in the row (ADR-000120).
- [x] Own actions by file type (ADR-000121).
- [x] Colours of the file panels (ADR-000122).
- [x] Tabs in files, commands for the Find Files windows (ADR-000123).
- [x] Log file (ADR-000124).
- [x] `cm_EditNew` (Shift+F4) and `cm_ShellExecute` (Ctrl+Alt+Enter): both were
      listed and had keys but no handler. A test now finds such commands.
- [x] F4 on servers and in archives; new folders and new names in archives
      (ADR-000136).
- [x] Find Files on servers and in file system plugins (ADR-000137).
- [x] Sorting by several columns (ADR-000139).
- [x] Multi-rename and permissions on servers (ADR-000141).
- [x] Histories kept between runs (ADR-000142). *Later: new folder names, Multi-rename masks, volume sizes.*
- [x] Selecting by attributes and saved searches (ADR-000143). *Later: case and accents.*
- [x] Servers through SOCKS and HTTP proxies (ADR-000144).
- [x] SCP: files over an SSH shell, for servers without SFTP (ADR-000145).
- [x] Windows shares, SMB 2 and 3 (ADR-000146).
- [x] The stash (ADR-000140). *Later: the Lua functions of `Stash`.*
- [x] Folder tree beside the panels (ADR-000125).
- [x] Drive bar, list of drives and hotlist under their buttons (ADR-000130);
      light or dark style (ADR-000131); one colour for all bars (ADR-000134).

### Phase 4 — Long tail & release
- [x] Quick View in the desktop's preview window instead of WLX lister plugins
      (ADR-000128), and in the other panel (ADR-000132).
- [x] Lua scripting: scripts as commands (`cm_ExecuteScript`, ADR-000112;
      libraries ADR-000074). *Later: `Stash`, `Clipbrd.SetAsHtml`.*
- [x] Translations from upstream's `language/*.po`, Options ▸ Language
      (ADR-000113). *Later: our own texts (about half are not in upstream's
      files), right-to-left layout.*
- [x] Linux packages: `.deb` (`scripts/make-deb.sh`, ADR-000126) and Flatpak
      (`scripts/make-flatpak.sh`, ADR-000127). *Later: Flathub (a manifest that
      builds from source, homepage, screenshots), builds for older releases.*
- [ ] Packaging: signed/notarized `.app`, signed installer; CI on all 3 OSes.
      (Signing: not for now, no paid Apple account, user 2026-12-23.)
      *macOS test builds (unsigned `.app`) on GitHub, started by hand
      (ADR-000078); file icons and the application icon: ADR-000080; thumbnails: ADR-000081.*
- [ ] Windows, before the first public release 0.8.0 (branch `windows`):
  - [x] builds, runs, tests on GitHub (ADR-000148)
  - [x] drives, attributes, links, streams, Recycle Bin (ADR-000149)
  - [x] opening files, icons, thumbnails, file clipboard, terminal, light/dark,
        preview (ADR-000150, 151),
        and Explorer's own right-click menu (ADR-000153)
  - [x] dragging files out (OLE), also from archives (ADR-000152). *Later:
        virtual files dropped on us.*
  - [x] plugins and external archivers, with their tests (ADR-000154)
  - [x] the user's checks on Windows (2026-12-25)
  - [x] installer and portable zip, licence files, release workflow, README
        (ADR-000156)
  - [x] the name "RR Commander" (ADR-000158)
  - [ ] F3 with the configured viewer on a server and "View left/right" of
        Synchronize, tried in the app (fixed, only a zip was tried);
        `macos-input-check.sh` run once: it finds the app by its id now
  - [x] credits and links (ADR-000159)
  - [ ] public repository `rr-commander`, a trial of `release.yml`
- [x] Git: status icons, stage/commit/pull/push, comparing with the repository.
      *Design and phases: [docs/git-integration.md](docs/git-integration.md). Done: G1,
      status icons, ignored files paler, branch (ADR-000172); G2, comparing (ADR-000161);
      G3, stage, unstage, discard (ADR-000162). A State column (ADR-000163).
      G4, the commit window (ADR-000164). G5, fetch, pull and push
      (ADR-000165). G6.1 to G6.4: switching branches (ADR-000166), changed files,
      .gitignore, web address, clone (ADR-000167). G6.5, an external
      merge tool (ADR-000168). G6.6, git's stash
      (ADR-000169). G6.7, a commit as a folder (ADR-000170). G6.8, the
      history of a file (ADR-000171). A git toolbar, one switch, new signs (ADR-000173).*

---

## 8. Risks

| Risk | Mitigation |
|---|---|
| GPUI API churn | Pin a revision, keep patches small and isolated, try to upstream DnD |
| Outbound DnD harder than expected (X11/XDS, Wayland promises) | Phase 0 first; fallback frameworks listed |
| Missing widgets (menus, tree, rich text input) | gpui-component; custom widgets where needed |
| Plugins crash the app | Run plugins in a helper process over IPC |
| WLX needs native child windows (impossible on Wayland) | No WLX; the desktop's own preview (ADR-000128) |
| Scope (270k LOC upstream) | Strict phase gates; ship a usable Phase 2 early |

## 9. Licensing

Upstream Double Commander is **GPL-2.0-or-later** (source headers say "or (at
your option) any later version"). GPUI is Apache-2.0, which is compatible with
GPLv3 but not GPLv2-only. Therefore dblcmdr is licensed
**GPL-3.0-or-later**, which allows both reusing upstream logic and linking GPUI.
Upstream assets (icons, translations) keep their own licences — check each
before importing.
