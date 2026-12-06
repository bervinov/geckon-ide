#!/bin/zsh
# Measures geckon against Zed and Cursor on what can be measured from
# outside all three: the time from launch to the first window, how long
# each takes to go quiet and what that costs, and what each costs while it
# sits idle (processor, wake-ups, energy, memory, processes).
#
# Three things are opened, each in turn: nothing, a folder of 100,000 small
# text files in 1,000 folders, and one text file of 50 MB. None of it is
# code, so that no language server is started or fetched by any of them.
# The folder and the file are made outside this repository (in VERSUS_DATA,
# the temporary folder when it is not set): under target/ they would be
# files git ignores, which Zed does not list until their folder is opened,
# so the three would not be holding the same folder.
#
# Idle is measured from 45 to 55 seconds after launch, once each has done
# what it does with a folder it is given: geckon reads the text of every
# file for its searches for about half a minute, at a pace that leaves the
# foreground alone. What that and the launch cost is given as the processor
# seconds used in the first 45.
#
# Typing and scrolling are not compared here: driving another editor's
# window would need accessibility access. geckon's own figures for those
# come from scripts/bench.sh.
#
# Each app is started with a home folder of its own under target/bench, so
# none reads or changes the user's settings, history or sessions, and a
# Cursor or Zed the user has open is left alone. Zed and Cursor are told
# there not to update themselves, Zed not to fetch the extension it adds on
# its first run, and Cursor to trust the folder it is given; everything
# else is as each ships. Cursor is not signed in, so its
# indexing of the folder for the model does not run: in daily use it costs
# more than is measured here.
#
# The screen must be unlocked and the machine left alone for the seventeen
# minutes or so that this takes.
#
# Named among the apps, `bare` is measured too, with nothing open: an
# application that does nothing but put an empty window on screen
# (bench/bare.swift). What it takes is what the system takes for any
# application with a window, the floor under the others.
#
# usage: scripts/versus.sh [app ...]     (geckon zed cursor when none is named)
#        RUNS=5 launches are timed for each; SCENARIOS="folder" opens only
#        that (of empty, folder and large); WATCH=<pid> measures instead a
#        process that is already running, for 20 seconds.
set -e
ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT="$ROOT/target/bench"
RUNS=${RUNS:-5}
typeset -A BUNDLE
BUNDLE=(geckon "$ROOT/dist/Geckon Code.app" zed /Applications/Zed.app cursor /Applications/Cursor.app bare "$OUT/bare/Bare.app")
if (( $# )); then APPS=("$@"); else APPS=(geckon zed cursor); fi

mkdir -p "$OUT"
swiftc -O "$ROOT/bench/measure.swift" -o "$OUT/measure"
if [[ -n "$WATCH" ]]; then
  "$OUT/measure" --watch "$WATCH" 20
  exit
fi

if ioreg -n Root -d1 -a | grep -A1 CGSSessionScreenIsLocked | grep -q true; then
  echo "The screen is locked; nothing is drawn on a locked screen. Unlock it and run this again." >&2
  exit 1
fi
[[ -d "$BUNDLE[geckon]" ]] || "$ROOT/scripts/bundle.sh"
if (( $APPS[(Ie)bare] )); then
  mkdir -p "$BUNDLE[bare]/Contents/MacOS"
  swiftc -O "$ROOT/bench/bare.swift" -o "$BUNDLE[bare]/Contents/MacOS/Bare"
  cat > "$BUNDLE[bare]/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>Bare</string>
<key>CFBundleIdentifier</key><string>io.geckon.bench.bare</string>
<key>CFBundleName</key><string>Bare</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
fi

DATA="${VERSUS_DATA:-${TMPDIR:-/tmp}/geckon-versus}"
mkdir -p "$DATA"
if git -C "$DATA" rev-parse --git-dir >/dev/null 2>&1; then
  echo "$DATA is inside a git repository; set VERSUS_DATA to a folder that is not." >&2
  exit 1
fi
TREE="$DATA/tree"
if [[ ! -f "$TREE/f999/99.txt" ]]; then
  rm -rf "$TREE"
  python3 - "$TREE" <<'PY'
import os, sys
root = sys.argv[1]
for folder in range(1000):
    path = os.path.join(root, f"f{folder}")
    os.makedirs(path)
    for file in range(100):
        with open(os.path.join(path, f"{file}.txt"), "w") as out:
            out.write(f"line one of {folder}/{file}\nline two\n")
PY
fi
LARGE="$DATA/large.txt"
if [[ ! -f "$LARGE" ]]; then
  python3 - "$LARGE" <<'PY'
import sys
# 50 MB of lines like a server's log, the same on every run.
words = "request served cache miss retry shard worker queue flush commit index merge".split()
size, number = 0, 0
with open(sys.argv[1], "w") as out:
    while size < 50 * 1024 * 1024:
        number += 1
        line = f"{number:08d} 2026-12-06T10:{number // 60 % 60:02d}:{number % 60:02d} " \
               f"{words[number % 12]} {words[number * 7 % 12]} id={number * 2654435761 % 4294967296:08x} " \
               f"took={number * 37 % 991}ms\n"
        out.write(line)
        size += len(line)
PY
fi

# A home of its own for the app, and what it is started with besides the
# thing to open.
prepare() { # name home
  rm -rf "$2"; mkdir -p "$2"
  EXTRA=()
  case $1 in
    zed)
      mkdir -p "$2/.config/zed"
      print '{ "auto_update": false, "auto_install_extensions": { "html": false } }' > "$2/.config/zed/settings.json" ;;
    cursor)
      mkdir -p "$2/data/User"
      print '{ "update.mode": "none", "security.workspace.trust.enabled": false }' > "$2/data/User/settings.json"
      EXTRA=(--user-data-dir "$2/data" --extensions-dir "$2/extensions" --use-mock-keychain) ;;
  esac
}

measure() { # name home from to [path]
  "$OUT/measure" "$BUNDLE[$1]" "$3" "$4" --env "HOME=$2" -- ${5:+"$5"} $EXTRA 2>/dev/null || echo '{}'
}

for name in $APPS; do
  [[ -d "$BUNDLE[$name]" ]] || { echo "$name: $BUNDLE[$name] is not there, so it is left out." >&2; continue; }
  for scenario in ${=SCENARIOS:-empty folder large}; do
    [[ $name == bare && $scenario != empty ]] && continue
    case $scenario in empty) target="" ;; folder) target=$TREE ;; large) target=$LARGE ;; esac
    home="$OUT/versus-home-$name-$scenario"
    prepare $name "$home"
    # The first launch in a fresh home sets things up; it is not counted.
    measure $name "$home" 1 3 "$target" >/dev/null
    sleep 1
    starts=()
    if [[ $scenario != large ]]; then
      for run in {1..$RUNS}; do
        starts+=("$(measure $name "$home" 1 2 "$target")")
        sleep 1
      done
    fi
    idles=()
    for run in 1 2; do
      idles+=("$(measure $name "$home" 45 55 "$target")")
      sleep 1
    done
    python3 - "$name" "$scenario" "${#starts}" "${starts[@]}" "${idles[@]}" <<'PY'
import json, statistics, sys
name, scenario, count = sys.argv[1], sys.argv[2], int(sys.argv[3])
starts = [json.loads(s) for s in sys.argv[4:4 + count]]
idles = [json.loads(i) for i in sys.argv[4 + count:]]
median = lambda runs, key: statistics.median(r.get(key, -1) for r in runs)
front = min(i.get("in_front", 0) for i in idles)
note = "" if front >= 0.9 else "   NOT IN FRONT: the idle figures mean nothing"
window = [s.get("window_after_s", -1) * 1000 for s in starts] or [i.get("window_after_s", -1) * 1000 for i in idles]
print(f"{name:7} {scenario:7} first window {statistics.median(window):5.0f} ms ({min(window):4.0f}-{max(window):4.0f}) | "
      f"quiet after {median(idles, 'quiet_after_s'):5.2f} s, {median(idles, 'cpu_s_at_from'):5.2f} cpu-s and "
      f"{median(idles, 'joules_at_from'):5.2f} J in the first 45 s | "
      f"idle: cpu {median(idles, 'cpu_percent'):5.2f}%  wake-ups {median(idles, 'wakeups_per_s'):5.0f}/s  "
      f"{median(idles, 'milliwatts'):5.0f} mW  memory {median(idles, 'memory_least_mb'):5.0f}-{median(idles, 'memory_most_mb'):5.0f} MB  "
      f"in {median(idles, 'processes'):.0f} processes{note}")
print("  " + json.dumps({"app": name, "scenario": scenario, "starts": starts, "idles": idles}))
PY
  done
done
