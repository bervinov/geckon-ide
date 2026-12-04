#!/bin/zsh
# Measures geckon against Zed on what can be measured from outside both:
# the time from launch to the first window, and what each costs while it
# sits with a large folder open (processor, wake-ups, energy, memory).
#
# Typing and scrolling are not compared here: driving Zed's window would
# need accessibility access. geckon's own figures for those come from
# scripts/bench.sh.
#
# Each app is started with a home folder of its own under target/bench, so
# neither reads or changes the user's settings, history or sessions. The
# folder opened holds 100,000 small text files in 1,000 folders, with no
# code in it, so that no language server is started or fetched by either.
#
# The screen must be unlocked and the machine left alone for the six
# minutes or so that this takes.
#
# usage: scripts/versus.sh [runs]     (5 launches and 3 idle stretches each)
set -e
ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT="$ROOT/target/bench"
GECKON="$ROOT/dist/Geckon Code.app"
ZED="/Applications/Zed.app"
RUNS=${1:-5}

if ioreg -n Root -d1 -a | grep -A1 CGSSessionScreenIsLocked | grep -q true; then
  echo "The screen is locked; nothing is drawn on a locked screen. Unlock it and run this again." >&2
  exit 1
fi
[[ -d "$GECKON" ]] || "$ROOT/scripts/bundle.sh"
[[ -d "$ZED" ]] || { echo "Zed is not in /Applications." >&2; exit 1; }
mkdir -p "$OUT"
swiftc -O "$ROOT/bench/measure.swift" -o "$OUT/measure"

TREE="$OUT/versus-tree"
if [[ ! -f "$TREE/f999/999.txt" ]]; then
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

measure() { # app home from to
  "$OUT/measure" "$1" "$3" "$4" --env "HOME=$2" -- "$TREE" 2>/dev/null || echo '{}'
}

field() { print -r -- "$1" | python3 -c "import json,sys; print(json.load(sys.stdin).get('$2', -1))"; }

for name in geckon zed; do
  app=$GECKON; [[ $name == zed ]] && app=$ZED
  home="$OUT/versus-home-$name"
  rm -rf "$home"; mkdir -p "$home"
  # The first launch in a fresh home sets things up; it is not counted.
  measure "$app" "$home" 1 2 >/dev/null
  starts=()
  for run in {1..$RUNS}; do
    line=$(measure "$app" "$home" 1 2)
    starts+=($(field "$line" window_after_s))
    sleep 1
  done
  idles=()
  for run in {1..3}; do
    idles+=("$(measure "$app" "$home" 5 11)")
    sleep 1
  done
  python3 - "$name" "${(j:,:)starts}" "${idles[@]}" <<'PY'
import json, statistics, sys
name, starts, idles = sys.argv[1], [float(s) for s in sys.argv[2].split(",")], [json.loads(i) for i in sys.argv[3:]]
median = lambda key: statistics.median(i.get(key, -1) for i in idles)
front = min(i.get("in_front", 0) for i in idles)
note = "" if front >= 0.9 else "   NOT IN FRONT: the idle figures mean nothing"
print(f"{name:7} first window {statistics.median(starts) * 1000:6.0f} ms (best {min(starts) * 1000:4.0f}, worst {max(starts) * 1000:4.0f}) | "
      f"idle with 100k files open: cpu {median('cpu_percent'):5.2f}%  wake-ups {median('wakeups_per_s'):5.0f}/s  "
      f"{median('milliwatts'):5.0f} mW  memory {median('memory_least_mb'):4.0f}-{median('memory_most_mb'):4.0f} MB{note}")
PY
done
