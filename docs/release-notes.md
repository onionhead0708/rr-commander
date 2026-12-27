RR Commander is a twin-panel file manager for Linux, macOS and Windows, inspired
by Double Commander. It is an independent project, not made or supported by the
Double Commander team. The program and its files are called `dblcmdr`.

## New in @VERSION@

- **Git in the panels:** signs on the icons and a State column show what is
  changed, staged, new or in conflict. A toolbar and a menu stage, discard,
  commit, fetch, pull, push, switch branches, use git's stash and clone. You can
  see a file's history, open a commit, branch or tag as a folder, and compare or
  merge in your own tool. It uses the `git` installed on your computer.
  [Pictures and what the signs mean](https://github.com/@REPOSITORY@/blob/v@VERSION@/docs/git.md)
- **Enter and double click** on a file with changes in git now compare it instead
  of opening it. *Open* in the right-click menu still opens it. *Options ▸ Git*
  switches all of git off.
- **Dialog buttons** are in the order of your desktop, and have icons.
- **Toolbar and drive icons** are sharper on screens that are not high-resolution.
- Sub-menus of the right-click menu open under the pointer, and the horizontal
  scrollbar no longer covers the last file.

Git support was tried on Linux and macOS; on Windows it is new and less tested.

## Downloads

| System | File |
|---|---|
| Windows 11, or 10 from version 1903 (64-bit) | `dblcmdr-@VERSION@-windows-x64-setup.exe` |
| The same, without installing | `dblcmdr-@VERSION@-windows-x64-portable.zip` |
| macOS 11 or later, Apple silicon | `dblcmdr-@VERSION@-macos-arm64.zip` |
| Ubuntu 24.04, Debian 13 and later | `dblcmdr_@VERSION@_amd64.deb` |
| Other Linux systems | `dblcmdr_@VERSION@_x86_64.flatpak` |

The programs are not signed, so Windows and macOS warn before the first start.
The [README](https://github.com/@REPOSITORY@#installing) says how to open them.
