#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
#
# Tries the Windows installer in Wine: installs and uninstalls without
# questions, and shows what is there after each. Needs what
# scripts/wine-tests.sh sets up, with the program it links by LINK=1, and
# makensis (NSISDIR set if it is only unpacked).
# Usage: scripts/wine-installer.sh
set -euo pipefail
cd "$(dirname "$0")/.."
tools=$PWD/target/windows-tools
work=$PWD/target/wine-installer
windows=$work/prefix/drive_c/windows
rm -rf "$work"
mkdir -p "$windows/system32" "$windows/syswow64" "$work/home"
trap 'rm -rf "$work"' EXIT

# The installer is a 32-bit program. Without both libraries before the first
# start, Wine makes a folder in which nothing 32-bit runs.
cp -L "$tools/root/usr/x86_64-w64-mingw32/lib/zlib1.dll" "$windows/system32/"
cp -L "$tools/root/usr/i686-w64-mingw32/lib/zlib1.dll" "$windows/syswow64/"
sed "s#$tools/prefix#$work/prefix#; s#--setenv HOME $tools/home#--setenv HOME $work/home#" \
  "$tools/run" > "$work/run"
chmod +x "$work/run"
PROGRAM=target/windows-check/x86_64-pc-windows-gnu/debug/dblcmdr.exe \
  scripts/make-windows-package.sh "$work/out" > /dev/null
mv "$work"/out/*-setup.exe "$work/setup.exe"

cat > "$work/try.bat" <<'BAT'
@echo off
set key=HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\dblcmdr
set folder=%LOCALAPPDATA%\Programs\dblcmdr
start /wait setup.exe /S
echo installed: %errorlevel%
dir /b "%folder%"
C:\windows\system32\reg.exe query %key%
rem _? makes it wait; it cannot delete itself then.
start /wait "" "%folder%\uninstall.exe" /S _?=%folder%
echo uninstalled: %errorlevel%
dir /b "%folder%"
C:\windows\system32\reg.exe query %key%
BAT
cd "$work"
timeout 150 ./run wineboot -i > /dev/null 2>&1
timeout 200 ./run cmd /c try.bat 2>&1 | grep -av XDG_RUNTIME | tr -d '\r'
