#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
#
# Runs the Windows tests of a crate on Linux: builds with MinGW, runs in Wine
# (ADR-000154). Good for plugins, archives and dc-core. Wine has no links, no
# Explorer and only some of the file system's features, so the tests of
# dc-vfs-local and dc-platform need a real Windows.
# Needs: rustup target add x86_64-pc-windows-gnu, bubblewrap, 7z, Ubuntu or
# Debian. The first run unpacks Wine, MinGW, 7-Zip and Double Commander (2 GB)
# into target/windows-tools; nothing is installed. Programs run in a sandbox
# without display, network or your home folder.
# Usage: scripts/wine-tests.sh CRATE [cargo test arguments]
#        LINK=1 scripts/wine-tests.sh dc-ui    only builds it, with linking
set -euo pipefail
cd "$(dirname "$0")/.."
repo=$PWD
tools=$repo/target/windows-tools
root=$tools/root

setup() {
  rm -rf "$tools"
  mkdir -p "$tools"/{debs,root,bin,home,dl}
  (
    cd "$tools/debs"
    packages=$(apt-get install -s --reinstall --no-install-recommends \
      wine64 gcc-mingw-w64-x86-64-posix libz-mingw-w64 | awk '/^Inst/ {print $2}')
    # shellcheck disable=SC2086
    apt-get download $packages
    for deb in *.deb; do dpkg-deb -x "$deb" "$root"; done
  )
  rm -r "$tools/debs"
  cp -L "$root/usr/x86_64-w64-mingw32/lib/zlib1.dll" \
    "$root/usr/lib/x86_64-linux-gnu/wine/x86_64-windows/"
  for tool in ar as dlltool ld nm objcopy ranlib strip windres; do
    cat > "$tools/bin/x86_64-w64-mingw32-$tool" <<TOOL
#!/bin/bash
export LD_LIBRARY_PATH=$root/usr/lib/x86_64-linux-gnu PATH=$tools/bin:\$PATH
exec $root/usr/bin/x86_64-w64-mingw32-$tool "\$@"
TOOL
  done
  cat > "$tools/bin/x86_64-w64-mingw32-gcc" <<TOOL
#!/bin/bash
export PATH=$root/usr/bin:\$PATH LD_LIBRARY_PATH=$root/usr/lib/x86_64-linux-gnu
export GCC_EXEC_PREFIX=$root/usr/lib/gcc/
exec $root/usr/bin/x86_64-w64-mingw32-gcc-posix \\
  -B$root/usr/lib/gcc/x86_64-w64-mingw32/13-posix/ \\
  -B$root/usr/x86_64-w64-mingw32/bin/ -B$root/usr/x86_64-w64-mingw32/lib/ \\
  -isystem $root/usr/x86_64-w64-mingw32/include -L$root/usr/x86_64-w64-mingw32/lib "\$@"
TOOL
  cat > "$tools/run" <<RUN
#!/bin/bash
exec bwrap --ro-bind / / --overlay-src /usr --overlay-src $root/usr --ro-overlay /usr \\
  --dev /dev --proc /proc --tmpfs /tmp --tmpfs /run --tmpfs /home --bind $repo $repo \\
  --unshare-net --unshare-pid --die-with-parent --chdir "\$PWD" \\
  --clearenv --setenv PATH /usr/bin:/bin --setenv LANG C.UTF-8 \\
  --setenv RUST_BACKTRACE "\${RUST_BACKTRACE:-0}" \\
  --setenv HOME $tools/home --setenv WINEPREFIX $tools/prefix \\
  --setenv WINEDEBUG "\${WINEDEBUG:--all}" \\
  --setenv WINEDLLOVERRIDES "winemenubuilder.exe=d;mscoree=d;mshtml=d" \\
  --setenv ProgramFiles 'C:\\Program Files' --setenv SystemRoot 'C:\\windows' \\
  --setenv PATHEXT '.COM;.EXE;.BAT;.CMD' \\
  --setenv DBLCMDR_DC_DIR 'Z:$tools/dl/dc/doublecmd' \\
  /usr/lib/x86_64-linux-gnu/wine/wine "\$@"
RUN
  chmod +x "$tools/run" "$tools"/bin/*
  # Makes the folders; it cannot run yet without the library below.
  "$tools/run" cmd /c ver > /dev/null 2>&1 || true
  mkdir -p "$tools/prefix/drive_c/windows/system32" "$tools/prefix/drive_c/Program Files/7-Zip"
  cp -L "$root/usr/x86_64-w64-mingw32/lib/zlib1.dll" "$tools/prefix/drive_c/windows/system32/"
  curl -sSLf -o "$tools/dl/7z.7z" https://www.7-zip.org/a/7z2501-extra.7z
  7z x -y -o"$tools/dl/7z" "$tools/dl/7z.7z" > /dev/null
  cp "$tools/dl/7z/x64/7za.exe" "$tools/prefix/drive_c/Program Files/7-Zip/"
  curl -sSLf -o "$tools/dl/dc.zip" \
    https://github.com/doublecmd/doublecmd/releases/download/v1.2.12/doublecmd-1.2.12.x86_64-win64.zip
  7z x -y -o"$tools/dl/dc" "$tools/dl/dc.zip" > /dev/null
  touch "$tools/ready"
}

[ -e "$tools/ready" ] || setup
export CARGO_TARGET_DIR=$repo/target/windows-check PATH=$tools/bin:$PATH
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER=$tools/run
if [ -n "${LINK:-}" ]; then
  exec cargo build --target x86_64-pc-windows-gnu -p "$@"
fi
cargo test --target x86_64-pc-windows-gnu --no-fail-fast -p "$@" 2>&1 |
  grep -av '^error: XDG_RUNTIME_DIR'
