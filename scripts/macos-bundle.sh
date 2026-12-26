#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
#
# Makes RR Commander.app from a built program, signed ad hoc (ADR-000078).
# Usage: scripts/macos-bundle.sh PROGRAM OUT_DIR      (on macOS)
set -euo pipefail

program=$1
out=$2
app="$out/RR Commander.app"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$(dirname "$0")/../Cargo.toml" | head -1)

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$program" "$app/Contents/MacOS/dblcmdr"
cp "$(dirname "$0")/../assets/icon/dblcmdr.icns" "$app/Contents/Resources/"
cp "$(dirname "$0")/../LICENSE" "$app/Contents/Resources/LICENSE.txt"
"$(dirname "$0")/third-party-licenses.py" "${TARGET:-aarch64-apple-darwin}" \
  > "$app/Contents/Resources/third-party-licenses.txt"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>RR Commander</string>
  <key>CFBundleDisplayName</key><string>RR Commander</string>
  <key>CFBundleIdentifier</key><string>org.dblcmdr.dblcmdr</string>
  <key>CFBundleExecutable</key><string>dblcmdr</string>
  <key>CFBundleIconFile</key><string>dblcmdr</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>${GITHUB_RUN_NUMBER:-0}</string>
  <key>LSMinimumSystemVersion</key><string>${MACOSX_DEPLOYMENT_TARGET:-11.0}</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSAppleEventsUsageDescription</key><string>Running commands in Terminal.</string>
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist"
codesign --force --sign - "$app"
codesign --verify --strict "$app"
