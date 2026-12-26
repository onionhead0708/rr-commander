#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
#
# Type-checks the workspace for macOS on Linux, before paying for a build on
# GitHub (ADR-000078). Finds Rust errors only: nothing is linked, and C code
# and shaders are replaced by stubs.
# Needs: rustup target add aarch64-apple-darwin
# Usage: scripts/check-macos.sh [cargo check arguments]
set -euo pipefail
cd "$(dirname "$0")/.."

target=aarch64-apple-darwin
dir=$PWD/target/macos-check
tools=$dir/tools
mkdir -p "$tools/sdk"
# Not named cc or ar: those on PATH would also be used for build scripts.
cat > "$tools/applecc" <<'CC'
#!/bin/bash
for arg in "$@"; do [ "$arg" = -E ] && exec /usr/bin/cc -E "${@: -1}"; done
out=
while [ $# -gt 0 ]; do
  if [ "$1" = -o ]; then out=$2; shift; fi
  shift
done
[ -z "$out" ] || echo 'int x;' | /usr/bin/cc -xc -c - -o "$out"
CC
printf '#!/bin/bash\nexec /usr/bin/ar "$@"\n' > "$tools/applear"
printf '#!/bin/bash\necho "%s"\n' "$tools/sdk" > "$tools/xcrun"
chmod +x "$tools"/{applecc,applear,xcrun}

export PATH=$tools:$PATH SDKROOT=$tools/sdk CARGO_TARGET_DIR=$dir
export CC_aarch64_apple_darwin=$tools/applecc CXX_aarch64_apple_darwin=$tools/applecc
export AR_aarch64_apple_darwin=$tools/applear

# GPUI's build script writes this file on a Mac only.
stub_shaders() {
  local out
  for out in "$dir/$target"/debug/build/gpui-pre-apple-*/out; do
    [ ! -d "$out" ] || [ -e "$out/stitched_shaders.metal" ] || echo > "$out/stitched_shaders.metal"
  done
}
# The first run makes the folder the stub goes to, and fails on its absence.
cargo check --target "$target" -p gpui-pre-apple >/dev/null 2>&1 || true
stub_shaders
[ $# -gt 0 ] || set -- --workspace --exclude dnd-lab --all-targets
# The features may differ from the run above, which makes another folder.
cargo check --target "$target" --keep-going "$@" || { stub_shaders; cargo check --target "$target" "$@"; }
