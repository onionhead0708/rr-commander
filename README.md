<p align="center">
  <img src="assets/icon/dblcmdr.svg" width="144" height="144" alt="RR Commander icon: a blue folder holding two lists side by side">
</p>

<h1 align="center">RR Commander</h1>

<p align="center">
  <b>A fast, keyboard-first, twin-panel file manager written in Rust.</b><br>
  Linux · macOS · Windows
</p>

<p align="center">
  <a href="https://github.com/onionhead0708/rr-commander/releases"><b>Download</b></a> ·
  <a href="#features">Features</a> ·
  <a href="#installing">Installing</a> ·
  <a href="#building">Building</a> ·
  <a href="#licence">Licence</a>
</p>

RR Commander is inspired by
[Double Commander](https://github.com/doublecmd/doublecmd) and Total Commander.
It is an independent project, not made or supported by the Double Commander
team.

RR is said "double R": a Commander written in Rust. The program, its files and
its settings folder are called `dblcmdr`.

> [!NOTE]
> **Status:** 0.8.1, close to complete. Tested on Linux (GNOME Wayland) and
> macOS (Apple silicon); the Windows version is new and less tested.

## Why

Double Commander is great, but its Free Pascal / Lazarus stack sits on five
different widget toolkits, and some things never work reliably — most of all
**drag and drop on Linux (especially Wayland) and macOS**. RR Commander
rebuilds the design in Rust with a native, GPU-rendered UI and treats drag and
drop as a core feature rather than an add-on.

## Features

| Area | What you get |
|---|---|
| **Panels** | Two panels with tabs; column, brief and thumbnail views |
| **Drag and drop** | Works with every app, including files inside archives and on remote servers (delivered as file promises) |
| **File operations** | Run in the background, can be queued, paused and resumed |
| **Archives and servers** | Zip, tar and 7z archives, SFTP, SCP, FTP and Windows shares open as folders |
| **Git** | Status on the icons of files and folders, comparing with the last commit, staging, discarding, committing, pulling, pushing, cloning and switching branches ([pictures and icons](docs/git.md)) |
| **Tools** | Find files, multi-rename, synchronize directories, split and combine files, checksums |
| **External programs** | Viewing, editing and comparing in the programs you choose |
| **Plugins** | Total Commander plugins: WCX (archivers), WFX (file systems), WDX (columns), DSX (search) |
| **Scripts** | Lua scripts as commands |
| **Moving over** | Import of existing Double Commander settings and hotkeys |
| **Systems** | Linux (Wayland and X11), macOS and Windows |

## Git

[![A folder in a git repository](docs/images/git/panel.png)](docs/git.md)

The signs on the icons, the git toolbar and the windows are explained in
[docs/git.md](docs/git.md).

## Installing

Take the file for your system from the
[Releases](https://github.com/onionhead0708/rr-commander/releases) page.

| System | File |
|---|---|
| Windows 11, or 10 from version 1903 (64-bit) | `…-windows-x64-setup.exe`, or `…-portable.zip` to run it without installing |
| macOS 11 or later (Apple silicon) | `…-macos-arm64.zip` |
| Ubuntu 24.04, Debian 13 and later | `…_amd64.deb` |
| Other Linux systems | `….flatpak` |

`SHA256SUMS` there has the checksums. The programs are not signed with a paid
certificate, so Windows and macOS warn before the first start.

### Windows

At "Windows protected your PC", choose *More info*, then *Run anyway*. The
installer needs no administrator rights. The portable copy keeps its settings
in its own `settings` folder.

### macOS

1. Unpack the zip and move `RR Commander.app` to *Applications*.
2. Run this in *Terminal*. It removes the mark macOS puts on downloaded files,
   so that the program opens without the warning ("RR Commander" was not
   opened):

   ```sh
   xattr -dr com.apple.quarantine "/Applications/RR Commander.app"
   ```
3. Open *RR Commander*.

Without Terminal: open it once and close the message, then choose *Open
Anyway* in *System Settings ▸ Privacy & Security*.

### Linux

Ubuntu, Debian:

```sh
sudo apt install ./dblcmdr_*_amd64.deb
```

Flatpak:

```sh
flatpak install --user ./dblcmdr_*.flatpak
```

The Flatpak has access to all files and starts programs outside the sandbox.
The system's `/usr` and `/etc` are at `/run/host/usr` and `/run/host/etc` in
there; where the `.deb` works, take that ([ADR-000127](docs/adr/adr-000127.md)).

## Technology

- **Language:** Rust (stable)
- **UI:** [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui)
  with [gpui-component](https://github.com/longbridge/gpui-component), using a
  fork that adds dragging files out to other apps ([other frameworks looked at](docs/ui-frameworks.md))
- **Core:** UI-independent crates for the file model, virtual file systems and operations

## Repository layout

```
crates/dc-core        file model, FileSource trait, operation queue (no UI)
crates/dc-vfs-*       local, archive, net, trash backends
crates/dc-plugins     Total Commander plugin ABI host
crates/dc-git         repositories, through the installed git
crates/dc-config      settings + Double Commander import
crates/dc-platform    icons, open-with, mounts, file clipboard
crates/dc-dnd         drag payloads, formats, file promises
crates/dc-ui          GPUI application
examples/dnd-lab      drag-and-drop test bench
```

## Building

You need [Rust](https://rustup.rs) (stable) and git, and per system:

- **Linux** (Ubuntu, Debian): `sudo apt install $(scripts/linux-build-packages.sh)`
- **macOS:** Xcode's command line tools (`xcode-select --install`)
- **Windows:** the C++ build tools of Visual Studio with a Windows SDK. Run
  `git config --global core.autocrlf false` before cloning, or some tests fail.

```sh
cargo run -p dc-ui                  # the file manager
cargo test --workspace
cargo run --example dnd-lab [DIR]   # drag-and-drop test bench
```

### Packages

Each script prints the paths of what it made in `target/package`.

| Package | Command | Needs |
|---|---|---|
| `.deb` | `scripts/make-deb.sh` | dpkg-dev; runs on the release it was built on and newer ones |
| Flatpak | `scripts/make-flatpak.sh` | `flatpak install flathub org.freedesktop.Platform//26.08` |
| Windows | `scripts/make-windows-package.sh` in Git Bash | NSIS, 7-Zip, Python |
| macOS | `cargo build --release -p dc-ui`, then `scripts/macos-bundle.sh target/release/dblcmdr dist` | |

GitHub builds all of them when the tag `vVERSION` is pushed, and puts them on a
draft release page (`.github/workflows/release.yml`).

## Licence

Copyright (C) 2026 Raymond Chiu, [GPL-3.0-or-later](LICENSE).

Upstream Double Commander is GPL-2.0-or-later, so its logic can be reused.
GPLv3 is also compatible with GPUI's Apache-2.0 licence.
