#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
#
# Scripted drag-and-drop tests in a headless session (PLAN.md §5).
#
#   examples/dnd-lab/scripts/headless-drag.sh [--x11] [CASE...]
#
# Runs dnd-lab (drag source, left half) and Nautilus (drop target, right half)
# on a private D-Bus session, so nothing touches the desktop you are logged in
# to, in one of two display servers:
#   default  Sway (headless backend); input from the `wl-input` example
#            (virtual pointer + keyboard). Tests the Wayland drag source.
#   --x11    Xvfb, no window manager; input from xdotool (XTEST). Tests the
#            X11 (XDND) drag source, with Nautilus on GTK's X11 backend.
# Each case prints PASS or FAIL; the exit status is the number of failures
# (XFAIL: a known compositor limitation, not counted). Logs stay in
# $DND_LAB_WORK (default: a temp dir).
#
# Needs: nautilus, dbus-run-session, and sway (Wayland) or Xvfb + xdotool
# (X11). Only processes started here are killed, by PID.

set -uo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
SELF=$(realpath "${BASH_SOURCE[0]}")
ALL_CASES=(copy_one copy_unicode_multi copy_dir self_drop esc_cancel move_shift
           virtual_copy virtual_dir virtual_self_drop virtual_cancel copy_1000)

if [[ "${1:-}" != "--inner" ]]; then
    BACKEND=wayland
    if [[ "${1:-}" == "--x11" ]]; then BACKEND=x11; shift; fi
    TOOLS=(nautilus dbus-run-session)
    if [[ $BACKEND == x11 ]]; then TOOLS+=(Xvfb xdotool); else TOOLS+=(sway swaymsg); fi
    for tool in "${TOOLS[@]}"; do
        command -v "$tool" >/dev/null || { echo "missing: $tool" >&2; exit 2; }
    done
    (cd "$ROOT" && cargo build -q --example dnd-lab --example wl-input) || exit 2
    WORK=${DND_LAB_WORK:-$(mktemp -d -t dnd-lab-XXXXXX)}
    mkdir -p "$WORK"
    echo "work dir: $WORK ($BACKEND)"
    exec dbus-run-session -- "$SELF" --inner "$BACKEND" "$WORK" "$@"
fi

shift
BACKEND=$1
WORK=$2
shift 2
CASES=("$@")
[[ ${#CASES[@]} -eq 0 ]] && CASES=("${ALL_CASES[@]}")

BIN=$ROOT/target/debug/examples
SRC=$WORK/src
DST=$WORK/dst
LOG=$WORK/dnd-lab.log
PIDS=()

cleanup() {
    for pid in "${PIDS[@]}"; do kill "$pid" 2>/dev/null; done
    wait 2>/dev/null
}
trap cleanup EXIT

# --- fixture -----------------------------------------------------------------
# dnd-lab sorts directories first, then case-insensitively; rows:
#   0 ..   1 folder/   2 many/   3 a.txt   4 b.txt   5 space name.txt   6 ünïcødé #1.txt
rm -rf "$SRC" "$DST"
mkdir -p "$SRC/folder/sub" "$SRC/many" "$DST"
echo a >"$SRC/a.txt"
echo b >"$SRC/b.txt"
echo s >"$SRC/space name.txt"
echo u >"$SRC/ünïcødé #1.txt"
echo i >"$SRC/folder/sub/inner.txt"
for i in $(seq -w 1 1000); do echo "$i" >"$SRC/many/file-$i-with-a-fairly-long-name.txt"; done

# --- session -----------------------------------------------------------------
# Both layouts: 1280x800, dnd-lab at (0, 0) 640x800, Nautilus at (640, 0)
# 640x800, no window decorations, so the coordinates below hold for both.
rm -f "$WORK/input"
mkfifo "$WORK/input"
sleep infinity >"$WORK/input" &
PIDS+=($!)

start_sway() {
    cat >"$WORK/sway.conf" <<EOF
output HEADLESS-1 resolution 1280x800 position 0 0
default_border none
focus_follows_mouse no
exec sh -c 'echo "\$WAYLAND_DISPLAY \$SWAYSOCK" >"$WORK/sway.env"'
EOF
    rm -f "$WORK/sway.env"
    env -u WAYLAND_DISPLAY -u DISPLAY -u SWAYSOCK WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 \
        WLR_RENDERER=pixman sway -c "$WORK/sway.conf" >"$WORK/sway.log" 2>&1 &
    PIDS+=($!)
    for _ in $(seq 50); do [[ -s "$WORK/sway.env" ]] && break; sleep 0.1; done
    read -r WAYLAND_DISPLAY SWAYSOCK <"$WORK/sway.env" || { echo "sway did not start" >&2; exit 2; }
    export WAYLAND_DISPLAY SWAYSOCK
    unset DISPLAY
    export GDK_BACKEND=wayland
    "$BIN/wl-input" <"$WORK/input" >"$WORK/wl-input.log" 2>&1 &
    PIDS+=($!)
}

# Plays the wl-input command language (see wl-input.rs) with xdotool.
x11_input() {
    local cmd a b
    while read -r cmd a b; do
        case $cmd in
            move) xdotool mousemove "$a" "$b" ;;
            # No window manager: focus the window under the pointer on
            # press, as a click-to-focus window manager would.
            down) xdotool getmouselocation --shell | grep '^WINDOW=' | cut -d= -f2 \
                      | xargs -r xdotool windowfocus
                  xdotool mousedown 1 ;;
            up) xdotool mouseup 1 ;;
            key) xdotool key "$a" ;;
            keydown) xdotool keydown "$a" ;;
            keyup) xdotool keyup "$a" ;;
            sleep) sleep "$((a / 1000)).$(printf '%03d' $((a % 1000)))" ;;
            *) echo "unknown command: $cmd" >&2 ;;
        esac
    done
}

start_x11() {
    local display
    for display in $(seq 90 120); do [[ -e /tmp/.X11-unix/X$display ]] || break; done
    Xvfb ":$display" -screen 0 1280x800x24 -nolisten tcp >"$WORK/xvfb.log" 2>&1 &
    PIDS+=($!)
    for _ in $(seq 50); do [[ -e /tmp/.X11-unix/X$display ]] && break; sleep 0.1; done
    export DISPLAY=":$display"
    unset WAYLAND_DISPLAY SWAYSOCK
    export GDK_BACKEND=x11 XDG_SESSION_TYPE=x11
    x11_input <"$WORK/input" >"$WORK/x11-input.log" 2>&1 &
    PIDS+=($!)
}

window_count() {
    swaymsg -t get_tree | python3 -c '
import json, sys
def walk(n):
    return (1 if n.get("pid") else 0) + sum(walk(c) for c in n.get("nodes", []) + n.get("floating_nodes", []))
print(walk(json.load(sys.stdin)))'
}

# Waits for the COUNT-th window. On X11 (no window manager) finds the visible
# window whose name or class matches PATTERN and places it at (X, 0), 640x800;
# Sway tiles the windows itself.
wait_window() { # COUNT PATTERN X
    if [[ $BACKEND == wayland ]]; then
        for _ in $(seq 100); do [[ $(window_count) -ge $1 ]] && return 0; sleep 0.1; done
    else
        local id
        for _ in $(seq 100); do
            id=$(xdotool search --onlyvisible --name "$2" 2>/dev/null | head -1)
            [[ -z $id ]] && id=$(xdotool search --onlyvisible --class "$2" 2>/dev/null | head -1)
            if [[ -n $id ]]; then
                xdotool windowsize "$id" 640 800 windowmove "$id" "$3" 0
                return 0
            fi
            sleep 0.1
        done
    fi
    echo "window $2 did not appear" >&2
    exit 2
}

if [[ $BACKEND == x11 ]]; then start_x11; else start_sway; fi

# Promise files go to $XDG_CACHE_HOME/dblcmdr/drag: keep them in the work dir.
export XDG_CACHE_HOME=$WORK/cache
STAGING=$XDG_CACHE_HOME/dblcmdr/drag
RUST_LOG=info,dc_dnd=debug,dnd_lab=debug,gpui_linux::linux::x11::client::platform_drag=${DND_LAB_DRAG_LOG:-debug} \
    "$BIN/dnd-lab" "$SRC" >"$LOG" 2>&1 &
PIDS+=($!)
wait_window 1 'dnd-lab' 0
sleep 1
nautilus --new-window "$DST" >"$WORK/nautilus.log" 2>&1 &
PIDS+=($!)
wait_window 2 'nautilus' 640
sleep 2

# --- helpers -------------------------------------------------------------------
TOP_BAR=28   # dnd-lab header height (px)
ROW=22       # dnd-lab row height (px)
row_y() { echo $((TOP_BAR + ROW * $1 + ROW / 2)); }
DROP_X=1100  # empty area in Nautilus
DROP_Y=700

send() { printf '%s\n' "$@" >"$WORK/input"; }
mark() { MARK=$(wc -l <"$LOG"); }
since_mark() { tail -n +$((MARK + 1)) "$LOG" | sed 's/\x1b\[[0-9;]*m//g'; }
wait_log() { # PATTERN [TIMEOUT_S]
    for _ in $(seq $((${2:-10} * 10))); do since_mark | grep -qE "$1" && return 0; sleep 0.1; done
    return 1
}
clean_dst() { rm -rf "${DST:?}"/* && sleep 1; }

# Presses on (x, y), crosses the drag threshold and glides to (tx, ty).
drag_path() { # X Y TX TY
    local x=$1 y=$2 tx=$3 ty=$4
    send "move $x $y" "sleep 200" down "sleep 150" "move $((x + 6)) $y" "sleep 60"
    for step in 1 2 3 4 5 6 7 8 9 10; do
        send "move $((x + (tx - x) * step / 10)) $((y + (ty - y) * step / 10))" "sleep 60"
    done
    send "sleep 400"
}
# Waits out the double-click interval, so the next press is a new click.
click_row() { send "move 150 $(row_y "$1")" down up "sleep 600"; }

FAILURES=0
result() { # NAME OK DETAIL
    if [[ $2 == 0 ]]; then echo "PASS  $1"; else echo "FAIL  $1  ($3)"; FAILURES=$((FAILURES + 1)); fi
    { echo "== $1"; since_mark; } >>"$WORK/cases.log"
}
# For a known limitation of the compositor or the target, not of dblcmdr;
# DETAIL names who owns it. Not counted as a failure.
xresult() { # NAME OK DETAIL
    if [[ $2 == 0 ]]; then echo "XPASS $1  (limitation gone: make it a PASS case)"
    else echo "XFAIL $1  ($3)"; fi
    { echo "== $1"; since_mark; } >>"$WORK/cases.log"
}
# Esc and Shift/Ctrl during a drag belong to the compositor on Wayland. Sway
# (wlroots) keeps the keyboard during a drag and neither cancels on Esc nor
# maps Shift/Ctrl to move/copy; the source never sees those keys, so it cannot
# do it either. Mutter does both. On X11 the source grabs the keyboard and
# does both itself, so there these are ordinary cases.
key_result() { # NAME OK DETAIL
    if [[ $BACKEND == x11 ]]; then result "$@"; else xresult "$1" "$2" "Sway: $3"; fi
}

# --- cases -------------------------------------------------------------------
case_copy_one() {
    clean_dst; mark
    drag_path 150 "$(row_y 3)" $DROP_X $DROP_Y
    send up
    wait_log 'Finished|Cancelled'
    for _ in $(seq 30); do [[ -f "$DST/a.txt" ]] && break; sleep 0.1; done
    [[ -f "$DST/a.txt" && -f "$SRC/a.txt" ]]
    result "1 file → Nautilus (copy)" $? "dst: $(ls "$DST")"
}

case_copy_unicode_multi() {
    clean_dst; mark
    click_row 5
    send "keydown Control_L"; click_row 6; send "keyup Control_L"
    drag_path 150 "$(row_y 6)" $DROP_X $DROP_Y   # row 6 is selected: drags both
    send up
    wait_log 'Finished|Cancelled'
    for _ in $(seq 30); do [[ -f "$DST/space name.txt" && -f "$DST/ünïcødé #1.txt" ]] && break; sleep 0.1; done
    [[ -f "$DST/space name.txt" && -f "$DST/ünïcødé #1.txt" ]]
    result "2 files, spaces + unicode, Ctrl+click → Nautilus" $? "dst: $(ls "$DST")"
}

case_copy_dir() {
    clean_dst; mark
    click_row 1
    drag_path 150 "$(row_y 1)" $DROP_X $DROP_Y
    send up
    wait_log 'Finished|Cancelled'
    for _ in $(seq 30); do [[ -f "$DST/folder/sub/inner.txt" ]] && break; sleep 0.1; done
    [[ -f "$DST/folder/sub/inner.txt" ]]
    result "directory (recursive) → Nautilus" $? "dst: $(ls -R "$DST" | head -5)"
}

case_self_drop() {
    mark
    click_row 3
    drag_path 150 "$(row_y 3)" 300 600
    send up
    wait_log 'own drag session|foreign|external drag' 5 && since_mark | grep -qF "$SRC/a.txt" \
        && since_mark | grep -q 'own drag session .*: 1 item'
    result "panel → same window (self drop, own session recognised)" $? \
        "$(since_mark | grep -E 'drop|session|Finished|Cancelled' | head -4)"
}

case_esc_cancel() {
    clean_dst; mark
    click_row 3
    drag_path 150 "$(row_y 3)" $DROP_X $DROP_Y
    send "key Escape" "sleep 300" up
    wait_log 'Finished|Cancelled' 5
    sleep 1
    since_mark | grep -q 'Cancelled' && [[ ! -e "$DST/a.txt" ]]
    key_result "cancel with Esc" $? "$(since_mark | grep -oE 'Finished.*|Cancelled' | head -1); dst: $(ls "$DST")"
}

case_move_shift() {
    clean_dst; mark
    click_row 4
    drag_path 150 "$(row_y 4)" $DROP_X $DROP_Y
    send "keydown Shift_L" "sleep 300" up "sleep 300" "keyup Shift_L"
    wait_log 'Finished|Cancelled'
    for _ in $(seq 30); do [[ -f "$DST/b.txt" && ! -e "$SRC/b.txt" ]] && break; sleep 0.1; done
    [[ -f "$DST/b.txt" && ! -e "$SRC/b.txt" ]]
    local moved=$? outcome
    outcome="$(since_mark | grep -oE 'Finished.*|Cancelled' | head -1); src has b.txt: $([[ -e $SRC/b.txt ]] && echo yes || echo no)"
    if [[ $BACKEND == wayland ]]; then
        key_result "Shift → move (target moves, source keeps nothing)" $moved "$outcome"
        return
    fi
    # X11: the source proposes XdndActionMove and the target confirms it...
    since_mark | grep -q 'ActionChanged(Some(Move))' && since_mark | grep -q 'Finished(Some(Move))'
    result "Shift → move negotiated (XdndActionMove proposed, confirmed, finished)" $? "$outcome"
    # ...but Nautilus on X11 copies drops from other processes whatever the
    # negotiated action: its workaround for GTK MR 4982 takes the action from
    # the GdkDrag, which exists only for its own drags, else GDK_ACTION_COPY
    # (nautilus src/nautilus-list-base.c, on_view_drop).
    xresult "Shift → move performed by Nautilus" $moved "Nautilus X11: copies external drops; $outcome"
}

case_copy_1000() {
    clean_dst; mark
    send "move 150 $(row_y 2)" down up "sleep 80" down up "sleep 1500"   # double-click "many"
    send "keydown Control_L" "key a" "keyup Control_L" "sleep 300"
    drag_path 150 "$(row_y 3)" $DROP_X $DROP_Y
    send up
    wait_log 'Finished|Cancelled' 15
    for _ in $(seq 300); do [[ $(ls "$DST" | wc -l) -ge 1000 ]] && break; sleep 0.1; done
    local n; n=$(ls "$DST" | wc -l)
    [[ $n -eq 1000 ]]
    result "1000 files (uri-list > 64 KB pipe buffer) → Nautilus" $? "copied $n"
}

# Virtual folder (F12), rows: 0 ..   1 virtual folder/   2 virtual big.bin   3 virtual note.txt
open_virtual() { click_row 0; send "key F12" "sleep 500"; }
close_virtual() { send "key F12" "sleep 500"; }
staged_sessions() { find "$STAGING" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | wc -l; }

case_virtual_copy() {
    clean_dst; mark
    open_virtual
    click_row 3
    drag_path 150 "$(row_y 3)" $DROP_X $DROP_Y
    send up
    wait_log 'Finished|Cancelled'
    for _ in $(seq 50); do [[ -f "$DST/virtual note.txt" ]] && break; sleep 0.1; done
    close_virtual
    [[ "$(cat "$DST/virtual note.txt" 2>/dev/null)" == $'dblcmdr virtual file\ndblcmdr virtual file' ]] \
        && since_mark | grep -q 'promises: Finished { written: 1, failed: 0 }'
    result "virtual file (promise) → Nautilus" $? \
        "dst: $(ls "$DST"); $(since_mark | grep -oE 'promises: .*' | tail -1)"
}

case_virtual_dir() {
    clean_dst; mark
    open_virtual
    click_row 1
    drag_path 150 "$(row_y 1)" $DROP_X $DROP_Y
    send up
    wait_log 'Finished|Cancelled'
    for _ in $(seq 50); do [[ -f "$DST/virtual folder/sub/deeper.txt" ]] && break; sleep 0.1; done
    close_virtual
    [[ -f "$DST/virtual folder/inside.txt" && -f "$DST/virtual folder/sub/deeper.txt" ]]
    result "virtual directory (promise, nested) → Nautilus" $? "dst: $(ls -R "$DST" | head -6 | tr '\n' ' ')"
}

case_virtual_self_drop() {
    mark
    local before; before=$(staged_sessions)
    open_virtual
    click_row 3
    drag_path 150 "$(row_y 3)" 300 600
    send up
    wait_log 'own drag session|foreign|external drag' 5
    sleep 1
    close_virtual
    since_mark | grep -q 'own drag session .*: 1 item' && since_mark | grep -q 'Promise("virtual note.txt")' \
        && ! since_mark | grep -qE 'promises: Started|target reads text/uri-list' \
        && [[ $(staged_sessions) -eq $before ]]
    result "virtual file → same window (session only, nothing written)" $? \
        "$(since_mark | grep -E 'session|promises|target reads' | head -4 | tr '\n' ' ')"
}

case_virtual_cancel() {
    clean_dst; mark
    open_virtual
    click_row 2
    drag_path 150 "$(row_y 2)" $DROP_X $DROP_Y
    send "sleep 1000" "key Escape" "sleep 300" up
    wait_log 'Finished|Cancelled' 5
    sleep 2
    close_virtual
    local session; session=$(since_mark | grep -oE 'session [0-9a-f-]{36}' | head -1 | cut -d' ' -f2)
    since_mark | grep -q 'Cancelled' && [[ ! -e "$DST/virtual big.bin" && -n $session && ! -e "$STAGING/$session" ]]
    key_result "Esc while a promise is written: stops, removes staged files" $? \
        "$(since_mark | grep -oE 'promises: [A-Za-z]+|Finished.*|Cancelled' | sort -u | tr '\n' ' '); staged: $(ls "$STAGING/$session" 2>&1 | head -1)"
}

for name in "${CASES[@]}"; do
    "case_$name"
    sleep 1
done
echo "logs: $WORK (cases.log, dnd-lab.log, nautilus.log)"
exit $FAILURES
