#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
#
# Starts dblcmdr inside its Flatpak (ADR-000127). A file manager works with
# the user's own folders, not with the private ones a Flatpak gets: the same
# settings as a dblcmdr installed otherwise, the desktop's trash, its default
# applications and icons.
export XDG_CONFIG_HOME="${HOST_XDG_CONFIG_HOME:-$HOME/.config}"
export XDG_DATA_HOME="${HOST_XDG_DATA_HOME:-$HOME/.local/share}"
export XDG_CACHE_HOME="${HOST_XDG_CACHE_HOME:-$HOME/.cache}"
export XDG_STATE_HOME="${HOST_XDG_STATE_HOME:-$HOME/.local/state}"
export XDG_CONFIG_DIRS="/run/host/etc/xdg:${XDG_CONFIG_DIRS:-/etc/xdg}"
flatpaks=/var/lib/flatpak/exports/share
export XDG_DATA_DIRS="$XDG_DATA_HOME/flatpak/exports/share:$flatpaks:/run/host/usr/local/share:/run/host/usr/share:/var/lib/snapd/desktop:$XDG_DATA_DIRS"
exec /app/bin/dblcmdr "$@"
