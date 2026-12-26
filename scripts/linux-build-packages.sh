#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
#
# Prints the packages of Ubuntu and Debian that building needs:
#   sudo apt install $(scripts/linux-build-packages.sh)
echo build-essential cmake pkg-config git dpkg-dev python3 \
  libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libxcb1-dev \
  libx11-xcb-dev libvulkan-dev libfontconfig-dev libssl-dev
