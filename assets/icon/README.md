# The dblcmdr icon

A folder outline holding two lists, in the line style of the toolbar icons
(Lucide's folder shape, ISC; ADR-000088, ADR-000155). Drawn for dblcmdr, GPL-3.0-or-later.

- `dblcmdr.svg`: the icon, transparent around the folder.
- `dblcmdr-small.svg`: thicker lines, for 64 px and less; sharp at 24 and 48.
- `dblcmdr-mac.svg`: on a white tile, for macOS.
- `dblcmdr-128.png`: the icon of X11 windows. `dblcmdr-512.png`: for packages.
- `dblcmdr.icns`: for the macOS app (`scripts/macos-bundle.sh`).
- `dblcmdr.ico`: in the Windows program (`crates/dc-ui/build.rs`).

Comments go inside `<svg>`: Ubuntu 24.04 does not recognise a file that starts
with them.

After a change to an SVG run `./make.sh`. It needs `resvg`
(`cargo install resvg`, or `RESVG=program`) and Python's Pillow.
