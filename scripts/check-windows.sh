#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
#
# Type-checks the workspace for Windows on Linux, before paying for a build on
# GitHub (ADR-000148). Finds Rust errors only: nothing is linked, and C code
# is replaced by stubs.
# Needs: rustup target add x86_64-pc-windows-msvc
# Usage: [CHECK=clippy] scripts/check-windows.sh [cargo check arguments]
set -euo pipefail
cd "$(dirname "$0")/.."

target=x86_64-pc-windows-msvc
dir=$PWD/target/windows-check
tools=$dir/tools
mkdir -p "$tools"
# Takes the arguments of cl.exe and lib.exe, and makes an empty output file.
cat > "$tools/wincc" <<'CC'
#!/bin/bash
for arg in "$@"; do
  case "$arg" in
    -E|/E|-EP|/EP) exec /usr/bin/cc -E "${@: -1}" ;;
    -Fo*|/Fo*) : > "${arg:3}" ;;
    -out:*|/out:*|-OUT:*|/OUT:*) : > "${arg:5}" ;;
  esac
done
while [ $# -gt 1 ]; do
  [ "$1" != -o ] || : > "$2"
  shift
done
CC
# The resource compiler: makes the file after /fo.
cat > "$tools/llvm-rc" <<'RC'
#!/bin/bash
while [ $# -gt 1 ]; do
  case "$1" in /fo|-fo|/FO) : > "$2" ;; esac
  shift
done
RC
chmod +x "$tools"/{wincc,llvm-rc}
export PATH=$PATH:$tools

export CARGO_TARGET_DIR=$dir
export CC_x86_64_pc_windows_msvc=$tools/wincc CXX_x86_64_pc_windows_msvc=$tools/wincc
export AR_x86_64_pc_windows_msvc=$tools/wincc
[ $# -gt 0 ] || set -- --workspace --exclude dnd-lab --all-targets
cargo "${CHECK:-check}" --target "$target" --keep-going "$@"
