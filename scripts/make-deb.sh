#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
#
# Builds dblcmdr and packs it as a .deb (ADR-000126).
# Usage: scripts/make-deb.sh [OUT_DIR]        (default: target/package)
# Needs dpkg-dev. The package runs on the distribution release it was built
# on and newer ones: dpkg-shlibdeps writes the oldest glibc it accepts.
set -euo pipefail
umask 022

repo=$(cd "$(dirname "$0")/.." && pwd)
cd "$repo"
out=${1:-$repo/target/package}
mkdir -p "$out"
out=$(cd "$out" && pwd)
arch=$(dpkg --print-architecture)

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root=$work/root
doc=$root/usr/share/doc/dblcmdr
icons=$root/usr/share/icons/hicolor
version=$(scripts/build-for-package.sh "$root/usr/bin/dblcmdr" "$doc/third-party-licenses.txt.gz")
install -Dm644 assets/linux/dblcmdr.desktop "$root/usr/share/applications/dblcmdr.desktop"
install -Dm644 assets/icon/dblcmdr.svg "$icons/scalable/apps/dblcmdr.svg"
install -Dm644 assets/icon/dblcmdr-128.png "$icons/128x128/apps/dblcmdr.png"
install -Dm644 assets/icon/dblcmdr-512.png "$icons/512x512/apps/dblcmdr.png"
cat > "$doc/copyright" <<'END'
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: dblcmdr
Source: https://github.com/onionhead0708/rr-commander

Files: *
Copyright: 2026 Raymond Chiu
License: GPL-3.0-or-later
 On Debian systems the full text of the GNU General Public License
 version 3 is in /usr/share/common-licenses/GPL-3.
Comment:
 The libraries built into the program and their licences are listed in
 third-party-licenses.txt.gz.
END

# Libraries the program is linked to, with their lowest versions …
mkdir -p "$work/debian"
echo "Source: dblcmdr" > "$work/debian/control"
linked=$(cd "$work" && dpkg-shlibdeps -O root/usr/bin/dblcmdr | sed -n 's/^shlibs:Depends=//p')
[ -n "$linked" ] || { echo "dpkg-shlibdeps found nothing" >&2; exit 1; }
# … and those it loads while running, which no tool sees: Vulkan or EGL to
# draw, Wayland; `gio` opens files and moves drives.
loaded="libvulkan1, libegl1, libwayland-client0, libwayland-egl1, libglib2.0-bin, fontconfig-config"

mkdir -p "$root/DEBIAN"
cat > "$root/DEBIAN/control" <<END
Package: dblcmdr
Version: $version
Architecture: $arch
Maintainer: Raymond Chiu <noreply@dblcmdr.invalid>
Installed-Size: $(du -k -s --apparent-size "$root/usr" | cut -f1)
Depends: $linked, $loaded
Recommends: mesa-vulkan-drivers | vulkan-icd, xdg-utils
Suggests: 7zip, plocate, meld, gnome-sushi
Section: utils
Priority: optional
Homepage: https://github.com/onionhead0708/rr-commander
Description: RR Commander, a twin-panel file manager
 A keyboard-first file manager with two panels, tabs, archives and servers
 as folders, and drag and drop that works with other programs. Inspired by
 Double Commander, whose settings it can import.
END
(cd "$root" && find usr -type f -print0 | sort -z | xargs -0 md5sum > DEBIAN/md5sums)

deb=$out/dblcmdr_${version}_$arch.deb
dpkg-deb --root-owner-group --build "$root" "$deb" > /dev/null
echo "$deb"
