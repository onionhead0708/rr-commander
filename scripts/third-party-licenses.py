#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
"""Writes the licences of the crates built into dblcmdr, for the packages.

Usage: scripts/third-party-licenses.py [TARGET] > third-party-licenses.txt
Each licence text is printed once, under the crates that come with it.
"""
import collections
import json
import pathlib
import subprocess
import sys

# Windows would write its own code page and line ends.
sys.stdout.reconfigure(encoding="utf-8", newline="\n")
target = sys.argv[1] if len(sys.argv) > 1 else "x86_64-unknown-linux-gnu"
root = pathlib.Path(__file__).resolve().parent.parent
meta = json.loads(subprocess.run(
    ["cargo", "metadata", "--format-version", "1", "--locked",
     "--filter-platform", target],
    cwd=root, check=True, stdout=subprocess.PIPE, encoding="utf-8").stdout)
packages = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}

# What is linked in: normal dependencies from dc-ui on, without build and
# test tools.
start = next(i for i, p in packages.items() if p["name"] == "dc-ui")
seen, todo = {start}, [start]
while todo:
    for dep in nodes[todo.pop()]["deps"]:
        if any(k["kind"] is None for k in dep["dep_kinds"]) and dep["pkg"] not in seen:
            seen.add(dep["pkg"])
            todo.append(dep["pkg"])
crates = sorted((packages[i] for i in seen
                 if packages[i]["source"] or "vendor" in pathlib.Path(packages[i]["manifest_path"]).parts),
                key=lambda p: (p["name"], p["version"]))

NAMES = ("licen", "copying", "notice", "copyright", "unlicense")
texts = collections.defaultdict(list)
print("dblcmdr contains the following libraries.\n")
for p in crates:
    print(f"{p['name']} {p['version']}: {p['license'] or 'see its licence file'}"
          f"{'  ' + p['repository'] if p['repository'] else ''}")
    for f in sorted(pathlib.Path(p["manifest_path"]).parent.iterdir()):
        if f.is_file() and f.name.lower().startswith(NAMES):
            text = f.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n").strip()
            texts[text].append(f"{p['name']} {p['version']}")
lucide = root / "crates/dc-ui/assets/lucide/LICENSE"
print("Lucide icons: ISC  https://lucide.dev")
texts[lucide.read_text(encoding="utf-8").strip()].append("Lucide icons")
for text, users in texts.items():
    print("\n" + "=" * 78 + "\n" + ", ".join(users) + "\n" + "-" * 78 + "\n" + text)
