# UI framework options considered

| Framework | Rendering | Drag files *out* to other apps | Fit for a file manager | Notes |
|---|---|---|---|---|
| **GPUI** (chosen) | GPU, own platform layer | ❌ must be added in a fork | ★★★★★ fast virtual lists, actions/keymaps | API changes often, few widgets (use gpui-component) |
| **iced / libcosmic** | wgpu / tiny-skia | ✅ Wayland in the COSMIC fork; weaker on X11/macOS/Windows | ★★★★ — COSMIC Files is a Rust file manager built on it | Strongest on Linux; elm-style architecture |
| **Tauri 2** (+ React/Svelte) | System webview | ✅ via `drag` crate (macOS, Windows, Linux-GTK) | ★★★ needs careful list virtualization | Mature, quick to build; web stack, webview quirks on Linux |
| **gtk4-rs + libadwaita** | GTK4 | ✅ `GtkDragSource` with file lists, solid on Wayland/X11 | ★★★★ on Linux | macOS/Windows ports exist but feel foreign; macOS DnD weak |
| **Qt 6 via cxx-qt** | Qt | ✅ mature on all platforms | ★★★★ | C++ build chain; this is the toolkit layering we want to leave behind |
| **Slint** | Own renderer (Skia/femtovg/software) | ❌ no outbound OS DnD | ★★★ good declarative UI, embedded focus | Royalty-free licence for desktop; DnD would need patches |
| **Dioxus / Freya** | Webview or Skia | ⚠️ webview: like Tauri; Freya: no | ★★★ | Young; React-like model |
| **egui** | Immediate mode | ❌ | ★★ | Great for tools, not for a polished native-feeling app |
| **Xilem / Makepad** | GPU | ❌ | ★★ | Promising but immature |

Short version:
- **GPUI** gives the best performance and keyboard UX, but we must build
  outbound drag and drop ourselves. Phase 0 of the plan exists to prove this
  works before committing.
- **iced/libcosmic** is the best fallback if Linux matters most.
- **Tauri** is the best fallback if getting cross-platform drag and drop working quickly matters most.

The decision is [ADR-000002](adr/adr-000002.md).
