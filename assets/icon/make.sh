#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
#
# Makes the PNG, ICNS and ICO files from the SVGs; see README.md.
set -euo pipefail
cd "$(dirname "$0")"
resvg=${RESVG:-resvg}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

draw() { for n in "${@:3}"; do "$resvg" -w "$n" -h "$n" "$1" "$work/$2$n.png"; done; }
draw dblcmdr-small.svg win 16 20 24 32 40 48 64
draw dblcmdr.svg win 128 256 512
draw dblcmdr-mac.svg mac 32 64 128 256 512 1024
cp "$work/win128.png" dblcmdr-128.png
cp "$work/win512.png" dblcmdr-512.png
python3 - "$work" <<'PY'
import sys
from PIL import Image
def load(kind, sizes):
    return [Image.open(f"{sys.argv[1]}/{kind}{n}.png") for n in sizes]
sizes = (16, 20, 24, 32, 40, 48, 64, 128)
load("win", [256])[0].save("dblcmdr.ico", append_images=load("win", sizes),
                           sizes=[(n, n) for n in (*sizes, 256)], bitmap_format="bmp")
load("mac", [1024])[0].save("dblcmdr.icns", append_images=load("mac", (32, 64, 128, 256, 512)))
PY
