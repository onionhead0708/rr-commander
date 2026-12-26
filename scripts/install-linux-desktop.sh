#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
#
# Makes dblcmdr known to the desktop (GNOME, KDE, …) for the current user:
# the menu entry and the icon the Dock and task switcher show. The windows'
# app id is "dblcmdr", the name of the .desktop file.
#
# Usage: scripts/install-linux-desktop.sh [PROGRAM]
#   PROGRAM: the dblcmdr binary to start; by default target/release/dblcmdr,
#   else target/debug/dblcmdr of this repository, else dblcmdr on the PATH.
#   --remove takes the entry and the icons away again.
set -eu
repo=$(cd "$(dirname "$0")/.." && pwd)
data=${XDG_DATA_HOME:-$HOME/.local/share}
apps=$data/applications
icons=$data/icons/hicolor

if [ "${1:-}" = --remove ]; then
  rm -f "$apps/dblcmdr.desktop" "$icons/scalable/apps/dblcmdr.svg" \
    "$icons/128x128/apps/dblcmdr.png" "$icons/512x512/apps/dblcmdr.png"
  echo "removed"
  exit 0
fi

program=${1:-}
if [ -z "$program" ]; then
  for candidate in "$repo/target/release/dblcmdr" "$repo/target/debug/dblcmdr"; do
    if [ -x "$candidate" ]; then program=$candidate; break; fi
  done
fi
[ -n "$program" ] || program=$(command -v dblcmdr || true)
if [ -z "$program" ] || [ ! -x "$program" ]; then
  echo "no dblcmdr program found: build it (cargo build --release) or name it" >&2
  exit 1
fi
program=$(cd "$(dirname "$program")" && pwd)/$(basename "$program")

mkdir -p "$apps" "$icons/scalable/apps" "$icons/128x128/apps" "$icons/512x512/apps"
cp "$repo/assets/icon/dblcmdr.svg" "$icons/scalable/apps/dblcmdr.svg"
cp "$repo/assets/icon/dblcmdr-128.png" "$icons/128x128/apps/dblcmdr.png"
cp "$repo/assets/icon/dblcmdr-512.png" "$icons/512x512/apps/dblcmdr.png"
# Exec gets the program's full path, quoted for the .desktop format.
quoted=$(printf '%s' "$program" | sed 's/\\/\\\\/g; s/"/\\"/g; s/`/\\`/g; s/\$/\\$/g')
sed "s|^Exec=.*|Exec=\"$quoted\" %F|" "$repo/assets/linux/dblcmdr.desktop" > "$apps/dblcmdr.desktop"
command -v update-desktop-database >/dev/null && update-desktop-database -q "$apps" || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t "$icons" 2>/dev/null || true
echo "installed: $apps/dblcmdr.desktop starts $program"
