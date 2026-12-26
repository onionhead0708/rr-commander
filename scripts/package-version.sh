#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
#
# Prints the version for a package: the plain one for a commit with the tag
# vVERSION, else with the commit's time and hash (ADR-000126, ADR-000156).
set -euo pipefail
cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
changed=$(git status --porcelain --untracked-files=no)
if [ -z "$changed" ] && git tag --points-at HEAD | grep -qxF "v$version"; then
  echo "$version"
  exit
fi
# A later commit must be a higher version, or apt keeps the old one. The
# commit's time comes first for that, the hash only tells which one it is.
stamp=$(TZ=UTC git log -1 --date=format-local:%Y%m%d%H%M%S --format=%cd)
echo "$version+git$stamp.$(git rev-parse --short HEAD)${changed:+.modified}"
