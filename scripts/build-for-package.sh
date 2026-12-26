#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
#
# Builds the program for a package (ADR-000126) and prints the version.
# Usage: scripts/build-for-package.sh PROGRAM_OUT LICENSES_OUT
set -euo pipefail
umask 022
program=$1
licenses=$2
repo=$(cd "$(dirname "$0")/.." && pwd)
cd "$repo"

version=$(scripts/package-version.sh)

# Panic messages and C sources carry the paths of the build; the package
# must not tell whose home folder it was built in. Own target folder: other
# flags would rebuild everything in target/release each time.
cargo_home=${CARGO_HOME:-$HOME/.cargo}
rust_home=$(rustc --print sysroot)
sep=$'\x1f'
flags="--remap-path-prefix=$HOME=/home"
flags+="$sep--remap-path-prefix=$cargo_home=/cargo"
flags+="$sep--remap-path-prefix=$rust_home=/rust"
flags+="$sep--remap-path-prefix=$repo=/dblcmdr"
export CARGO_ENCODED_RUSTFLAGS="$flags"
export CFLAGS="${CFLAGS:-} -ffile-prefix-map=$HOME=/home"
export CXXFLAGS="${CXXFLAGS:-} -ffile-prefix-map=$HOME=/home"
export CARGO_TARGET_DIR="$repo/target/package-build"
cargo build --release --locked -p dc-ui >&2

install -Dm755 "$CARGO_TARGET_DIR/release/dblcmdr" "$program"
strip --strip-unneeded "$program"
# (/root is also in names of libraries.)
if [ "$HOME" != /root ] && grep -aqF "$HOME" "$program"; then
  echo "the program still contains the path $HOME" >&2
  exit 1
fi
mkdir -p "$(dirname "$licenses")"
scripts/third-party-licenses.py "$(rustc -vV | sed -n 's/^host: //p')" | gzip -9n > "$licenses"
echo "$version"
