#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
#
# Builds dblcmdr and packs it as a single-file Flatpak (ADR-000127).
# Usage: scripts/make-flatpak.sh [OUT_DIR]    (default: target/package)
# Needs flatpak and the runtime: flatpak install flathub org.freedesktop.Platform//26.08
# The program is built on this system, not in the SDK: its glibc must not be
# newer than the runtime's. The script checks that.
set -euo pipefail
umask 022

id=org.dblcmdr.dblcmdr
runtime=org.freedesktop.Platform
branch=26.08
repo=$(cd "$(dirname "$0")/.." && pwd)
cd "$repo"
out=${1:-$repo/target/package}
mkdir -p "$out"
out=$(cd "$out" && pwd)
files=$(flatpak info --show-location "$runtime//$branch")/files

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
build=$work/build
# The runtime stands in for the SDK, which only a build in there would need.
flatpak build-init "$build" $id $runtime $runtime $branch
app=$build/files
version=$(scripts/build-for-package.sh "$app/bin/dblcmdr" "$app/share/doc/dblcmdr/third-party-licenses.txt.gz")

needed=$(objdump -T "$app/bin/dblcmdr" | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1)
libc=$(find "$files/lib" -name libc.so.6 -print -quit)
if ! objdump -p "$libc" | grep -qwF "$needed"; then
  echo "the program needs $needed, which $runtime $branch does not have" >&2
  exit 1
fi

install -Dm755 assets/flatpak/dblcmdr.sh "$app/bin/dblcmdr-flatpak"
install -Dm644 "assets/flatpak/$id.metainfo.xml" "$app/share/metainfo/$id.metainfo.xml"
icons=$app/share/icons/hicolor
install -Dm644 assets/icon/dblcmdr.svg "$icons/scalable/apps/$id.svg"
install -Dm644 assets/icon/dblcmdr-128.png "$icons/128x128/apps/$id.png"
install -Dm644 assets/icon/dblcmdr-512.png "$icons/512x512/apps/$id.png"
mkdir -p "$app/share/applications"
sed -e "s/^Exec=dblcmdr /Exec=dblcmdr-flatpak /" -e "s/^Icon=.*/Icon=$id/" \
  -e "s/^StartupWMClass=.*/StartupWMClass=$id/" \
  assets/linux/dblcmdr.desktop > "$app/share/applications/$id.desktop"

# org.freedesktop.Flatpak starts programs outside (editors, terminals, 7z):
# with it and all files the sandbox protects nothing, and does not claim to.
flatpak build-finish "$build" --command=dblcmdr-flatpak \
  --socket=wayland --socket=fallback-x11 --share=ipc --device=dri \
  --share=network --socket=ssh-auth \
  --filesystem=host --filesystem=/tmp \
  --filesystem=/var/lib/flatpak:ro --filesystem=/var/lib/snapd/desktop:ro \
  --filesystem=xdg-run/gvfs \
  --talk-name=org.freedesktop.Flatpak \
  --talk-name=org.gnome.NautilusPreviewer
flatpak build-export "$work/repo" "$build" --subject="dblcmdr $version" > /dev/null
file=$out/dblcmdr_${version}_$(flatpak --default-arch).flatpak
flatpak build-bundle --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo \
  "$work/repo" "$file" $id
echo "$file"
