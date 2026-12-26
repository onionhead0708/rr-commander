#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
#
# Builds dblcmdr for 64-bit Windows and makes the installer and the portable
# zip (ADR-000156).
# Usage: scripts/make-windows-package.sh [OUT_DIR]   (default: target/package)
# Runs in Git Bash on Windows; needs NSIS, 7-Zip and Python.
# PROGRAM=file.exe packs a program that is built already, on Linux too.
set -euo pipefail

cd "$(dirname "$0")/.."
out=${1:-target/package}
mkdir -p "$out"
out=$(cd "$out" && pwd)
version=$(scripts/package-version.sh)
target=x86_64-pc-windows-msvc
# Before the long build, not after it.
python=$(command -v python || command -v python3)
makensis=$(command -v makensis || echo "/c/Program Files (x86)/NSIS/makensis.exe")
for tool in "$python" "$makensis" 7z; do
  command -v "$tool" > /dev/null || { echo "$tool is missing" >&2; exit 1; }
done
"$python" -c "import json"

if [ -z "${PROGRAM:-}" ]; then
  # Without the runtime library of Visual C++, which a fresh Windows lacks.
  export RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static"
  cargo build --release --locked -p dc-ui --target $target >&2
  PROGRAM=target/$target/release/dblcmdr.exe
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
files=$work/dblcmdr
mkdir -p "$files"
cp "$PROGRAM" "$files/dblcmdr.exe"
# Notepad of older Windows 10 needs both kinds of line ends.
sed 's/$/\r/' LICENSE > "$files/LICENSE.txt"
"$python" scripts/third-party-licenses.py $target | sed 's/$/\r/' > "$files/third-party-licenses.txt"

# Paths as makensis on Windows wants them.
native() { if command -v cygpath > /dev/null; then cygpath -w "$1"; else echo "$1"; fi; }
name=dblcmdr-$version-windows-x64
numbers=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1).0
# "-" options: "/D" would be changed into a path by Git Bash.
"$makensis" -V2 -WX -INPUTCHARSET UTF8 \
  "-DFILES=$(native "$files")" "-DOUT=$(native "$out/$name-setup.exe")" \
  "-DICON=$(native "$PWD/assets/icon/dblcmdr.ico")" \
  "-DVERSION=$version" "-DNUMBERS=$numbers" \
  "$(native "$PWD/assets/windows/dblcmdr.nsi")" >&2

mkdir "$files/settings"
sed 's/$/\r/' assets/windows/portable.txt > "$files/settings/portable.txt"
rm -f "$out/$name-portable.zip"
(cd "$work" && 7z a -tzip -mx=9 "$(native "$out/$name-portable.zip")" dblcmdr > /dev/null)
echo "$out/$name-setup.exe"
echo "$out/$name-portable.zip"
