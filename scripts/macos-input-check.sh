#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
#
# Tries the file clipboard and drag and drop with real key presses and mouse
# moves. For the build machine on GitHub (ADR-000078, ADR-000083): it takes
# over the mouse and the clipboard and writes the app's settings, so it does
# not run elsewhere.
# Usage: scripts/macos-input-check.sh APP OUTPUT_DIR
set -uo pipefail
[ "${GITHUB_ACTIONS:-}" = true ] || { echo "only for the build machine" >&2; exit 2; }
# Installed and started as a user does: a drag once moved the app itself.
bundle=/Applications/RR Commander.app
rm -rf "$bundle"; ditto "$1" "$bundle"
mkdir -p "$2"
out=$(cd "$2" && pwd)
repo=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d "$HOME/dblcmdr-check.XXXXXX")
input=$work/send-input
swiftc -O "$(dirname "$0")/macos-input-check.swift" -o "$input" || exit 1
sw_vers

# Ends instead of waiting for a permission nobody can give.
apple() { perl -e 'alarm 20; exec @ARGV' osascript -e "$1"; }
"$input" access

# Under ~/Pictures, where a user dragged from.
fx=$HOME/Pictures/dblcmdr-check
rm -rf "$fx"
mkdir -p "$fx" && mkdir "$fx/left" "$fx/right" "$fx/finder"
for name in a b c d e f; do echo "$name" > "$fx/left/$name.txt"; done
echo from-finder > "$fx/finder/x.txt"
(cd "$fx" && echo inside > inzip.txt && zip -q left/z.zip inzip.txt && rm inzip.txt)

config="$HOME/Library/Application Support/dblcmdr"
mkdir -p "$config"
# Two tabs a side: the tab bar is there, so the rows are where they are below.
printf '[[%s.tabs]]\npath = "%s"\nview = "columns"\n' \
  left "$fx/left" left / right "$fx/right" right / > "$config/tabs.toml"
printf '[file-operations]\ndialog-on-drop = false\n' > "$config/settings.toml"
start() {
  # As from the Finder, so that macOS knows it as an app.
  open --env RUST_LOG=info,dc_ui=debug,gpui_macos=debug --env RUST_BACKTRACE=1 \
    --stdout "$out/log.txt" --stderr "$out/log.txt" "$bundle"
  sleep 8
  app=$(pgrep -o -x dblcmdr) || { echo "FAIL  the app does not start"; cat "$out/log.txt"; exit 1; }
}
start
# Room for a Finder window below.
apple 'tell application "System Events" to tell (first process whose bundle identifier is "org.dblcmdr.dblcmdr")
  set frontmost to true
  set position of window 1 to {0, 25}
  set size of window 1 to {1024, 480}
end tell'
sleep 2

step=0 failed=0
shot() { step=$((step + 1)); screencapture -x "$out/$(printf %02d $step)-$1.png"; }
check() { # NAME COMMAND...
  local name=$1; shift
  sleep 2
  shot "$name"
  if "$@"; then echo "ok    $name"; else echo "FAIL  $name"; failed=1; fi
}
# What the last drag offered to other programs, one line for each item.
dragged() {
  perl -e 'alarm 20; exec @ARGV' osascript -l JavaScript -e 'ObjC.import("AppKit");
    $.NSPasteboard.pasteboardWithName("Apple CFPasteboard drag").pasteboardItems.js
      .map(i => ObjC.unwrap(i.stringForType("public.file-url")) + "  "
        + ObjC.deepUnwrap(i.types).join(" ")).join("\n")'
}
# A drag once moved the app itself to the Finder folder: say so, put it back.
app_still_there() { # DIR
  if [ -d "$bundle" ]; then
    echo "the app is still in /Applications"
  else
    echo "THE APP WAS MOVED"; ls -la "$1"
    mv "$1/RR Commander"*.app "$bundle"
  fi
}
row() { echo $((186 + 20 * $1)); } # 0 is [..]
left_x=60 right_x=700 empty_y=350 # below the rows, above the scroll bar

shot start
"$input" click $left_x "$(row 1)"; sleep 1
"$input" key 8 cmd; sleep 1 # C
check copy-for-other-apps test \
  "$(apple 'POSIX path of (the clipboard as «class furl»)')" = "$fx/left/a.txt"
"$input" click $right_x $empty_y; sleep 1
"$input" key 9 cmd # V
check paste test -f "$fx/right/a.txt" -a -f "$fx/left/a.txt"

apple "set the clipboard to (POSIX file \"$fx/finder/x.txt\")"; sleep 1
"$input" key 9 cmd
check paste-from-other-app test -f "$fx/right/x.txt" -a -f "$fx/finder/x.txt"

"$input" click $left_x "$(row 2)"; sleep 1
"$input" key 7 cmd; sleep 1 # X
"$input" click $right_x $empty_y; sleep 1
"$input" key 9 cmd
check cut-and-paste test -f "$fx/right/b.txt" -a ! -e "$fx/left/b.txt"

# Left now: a c d e f z.
"$input" drag $left_x "$(row 2)" $right_x $empty_y
check drag-copies test -f "$fx/right/c.txt" -a -f "$fx/left/c.txt"
"$input" drag $left_x "$(row 3)" $right_x $empty_y shift
check shift-drag-moves test -f "$fx/right/d.txt" -a ! -e "$fx/left/d.txt"
# Left now: a c e f z.
"$input" drag $left_x "$(row 3)" $right_x $empty_y escape
check escape-cancels test ! -e "$fx/right/e.txt" -a -f "$fx/left/e.txt"
"$input" drag $left_x "$(row 3)" $right_x $empty_y right
check right-drag-asks test ! -e "$fx/right/e.txt"
"$input" key 53; sleep 1 # Escape closes the menu

apple "tell application \"Finder\"
  open (POSIX file \"$fx/finder\" as alias)
  set bounds of window 1 to {150, 520, 900, 700}
  activate
end tell"
sleep 3
shot finder
"$input" drag $left_x "$(row 3)" 750 640
check drag-to-finder test -f "$fx/finder/e.txt"
app_still_there "$fx/finder"

# Out of the archive.
kill -0 "$app" || { echo "FAIL  the app ended"; cat "$out/log.txt"; exit 1; }
"$input" double $left_x "$(row "$(ls "$fx/left" | wc -l | tr -d ' ')")"; sleep 3
shot archive
"$input" drag $left_x "$(row 1)" $right_x $empty_y
check drag-from-archive-to-panel grep -q inside "$fx/right/inzip.txt"
apple 'tell application "Finder" to set index of window 1 to 1'; sleep 1
"$input" drag $left_x "$(row 1)" 750 640; sleep 3
check drag-from-archive-to-finder grep -q inside "$fx/finder/inzip.txt"

# Several marked files, from the right panel: a to d. Nothing else may arrive,
# and nothing may be missing.
finder_shows() {
  apple "tell application \"Finder\"
    set target of window 1 to (POSIX file \"$1\" as alias)
    set index of window 1 to 1
  end tell"
  sleep 1
}
arrived() { # NAME DIR
  echo "in the Finder folder ($1):"; ls -laT "$2"
  app_still_there "$2"
  check "$1" test "$(ls "$2" | xargs)" = "a.txt b.txt c.txt d.txt"
}
for name in a b c d; do echo "$name" > "$fx/right/$name.txt"; done
sleep 2
mkdir "$fx/several"; finder_shows "$fx/several"
"$input" click $right_x "$(row 1)"; sleep 1
for _ in 1 2 3 4; do "$input" key 125 shift; done; sleep 1 # Down
shot marked
"$input" drag $right_x "$(row 1)" 750 640; sleep 2
echo "offered:"; dragged
arrived drag-several-to-finder "$fx/several"
# As a user did it when the first file went missing and the app itself was
# moved instead: pictures with spaces in their names from ~/Pictures, into a
# folder of ~ in a Finder window with columns; the drag begun on the last or
# the first marked file. After each drop: is the app still there, and what did
# the Finder say about it.
apple 'tell application "Finder" to set current view of window 1 to column view'
for try in pictures-from-last pictures-from-first texts-from-last pictures-copy; do
  names=$(for n in 1 2 3 4 5; do
    case $try in
      (texts*) echo "note $n.txt" ;;
      (*) echo "Screenshot 2026-11-0$n at 15-20-1$n.png" ;;
    esac
  done)
  rm -f "$fx/right"/*
  echo "$names" | while read -r name; do
    cp "$repo/assets/icon/dblcmdr-512.png" "$fx/right/$name"
  done
  sleep 2
  to=$HOME/tmp-$try
  mkdir -p "$to"; finder_shows "$to"
  since=$(date '+%Y-%m-%d %H:%M:%S')
  "$input" click $right_x "$(row 1)"; sleep 1
  for _ in 1 2 3 4 5; do "$input" key 125 shift; done; sleep 1 # Down
  shot "marked-$try"
  from=5 key=
  case $try in *first*) from=1 ;; *copy*) key=alt ;; esac
  "$input" drag $right_x "$(row $from)" 750 640 $key
  sleep 3
  echo "== $try"; echo "offered:"; dragged; echo
  echo "arrived:"; ls -la "$to"
  log show --style compact --start "$since" --predicate 'process == "Finder"' 2>/dev/null |
    grep -i -E 'dblcmdr|drag|drop|copy|move|\.png|\.txt' | grep -v -i 'sandbox' | tail -40
  app_still_there "$to"
  check "$try" test "$(ls "$to")" = "$names"
done

# The window comes back where it was.
place() {
  apple 'tell application "System Events" to tell (first process whose bundle identifier is "org.dblcmdr.dblcmdr")
    get {position, size} of window 1
  end tell'
}
apple 'tell application "System Events" to tell (first process whose bundle identifier is "org.dblcmdr.dblcmdr")
  set frontmost to true
  set position of window 1 to {60, 70}
  set size of window 1 to {800, 520}
end tell'
sleep 1
before=$(place)
"$input" key 12 cmd; sleep 3 # Q
kill -0 "$app" 2>/dev/null && { echo "FAIL  Cmd+Q"; failed=1; kill "$app"; }
start
after=$(place)
echo "window before: $before, after: $after"
check window-place test -n "$before" -a "$before" = "$after"

(cd "$fx" && ls -lR . && cat "$out/log.txt")
if kill -0 "$app" 2>/dev/null; then kill "$app"; else echo "FAIL  the app ended"; failed=1; fi
rm -rf "$work" "$fx"
exit $failed
