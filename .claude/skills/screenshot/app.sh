#!/usr/bin/env bash
# Drives the desktop app at phone size on its own headless display, for UI checks.
#
#   app.sh start DIR [WIDTH HEIGHT]  build (touch-preview), start Xvfb + the app; state in DIR
#   app.sh shot  DIR FILE [CROP]     screenshot to FILE (CROP: ImageMagick geometry, e.g. 420x140+0+720)
#   app.sh click DIR X Y             left click at X,Y (logical px of the 412-wide window)
#   app.sh key   DIR KEY...          key presses (xdotool names: Escape, Return, ctrl+f…)
#   app.sh type  DIR TEXT            type text
#   app.sh stop  DIR                 stop this DIR's app and display (never anyone else's)
#
# DIR is the caller's own folder (a scratchpad): it holds the app's XDG dirs (so the user's
# favorites and saved view are untouched; empty = default Burgundy view), the log, and the
# display number. Several sessions run this at once, so the display is a random free one.
set -euo pipefail

cmd=${1:?usage: app.sh start|shot|click|key|type|stop DIR ...}
dir=${2:?state DIR required}
mkdir -p "$dir"
repo=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)

display() { cat "$dir/display"; }
window() { DISPLAY=$(display) xdotool search --name Freya | head -1; }

case $cmd in
start)
    w=${3:-412} h=${4:-860}
    (cd "$repo" && cargo build --features touch-preview 2>&1 | grep -E '^(error|warning: unused)|Finished' >&2)
    for _ in $(seq 50); do
        n=$((100 + RANDOM % 150))
        [ -e "/tmp/.X11-unix/X$n" ] || [ -e "/tmp/.X$n-lock" ] || break
    done
    echo ":$n" >"$dir/display"
    Xvfb ":$n" -screen 0 "$((w + 8))x${h}x24" >/dev/null 2>&1 &
    echo $! >"$dir/xvfb.pid"
    sleep 1
    mkdir -p "$dir"/xdg/{data,cache,config}
    (cd "$repo" && DISPLAY=":$n" XDG_DATA_HOME="$dir/xdg/data" XDG_CACHE_HOME="$dir/xdg/cache" \
        XDG_CONFIG_HOME="$dir/xdg/config" ./target/debug/rusty_map >"$dir/app.log" 2>&1 &
        echo $! >"$dir/app.pid")
    for _ in $(seq 30); do window >/dev/null 2>&1 && break; sleep 1; done
    count=$(DISPLAY=":$n" xdotool search --name Freya | wc -l)
    [ "$count" = 1 ] || { echo "expected 1 app window on :$n, found $count" >&2; exit 1; }
    DISPLAY=":$n" xdotool windowsize "$(window)" "$w" "$h"
    sleep 6 # tiles
    echo "running on :$n (log: $dir/app.log)"
    ;;
shot)
    file=${3:?FILE required}
    DISPLAY=$(display) import -window root "$file"
    [ -n "${4:-}" ] && convert "$file" -crop "$4" +repage "$file"
    echo "$file"
    ;;
click)
    d=$(display)
    DISPLAY=$d xdotool mousemove "$3" "$4" sleep 0.05 mousedown 1 sleep 0.08 mouseup 1
    sleep 1
    ;;
key)
    d=$(display); shift 2
    DISPLAY=$d xdotool windowfocus --sync "$(window)" key "$@"
    sleep 1
    ;;
type)
    d=$(display)
    DISPLAY=$d xdotool windowfocus --sync "$(window)" type --delay 40 "$3"
    sleep 1
    ;;
stop)
    # By recorded PID only: `pkill -f` would match the calling shell too.
    for f in app.pid xvfb.pid; do
        [ -f "$dir/$f" ] && kill "$(cat "$dir/$f")" 2>/dev/null || true
        rm -f "$dir/$f"
    done
    ;;
*)
    echo "unknown command $cmd" >&2; exit 2
    ;;
esac
