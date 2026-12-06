#!/bin/zsh
# Measures what geckon costs to run, on screen.
#
# The app drives itself through a few scenarios (GECKON_BENCH, see
# src/bench.rs) while bench/measure.swift reads what the system charged the
# process: processor time, wake-ups and energy. Each scenario runs twice:
# as geckon draws frames now, and as GPUI drew them before geckon's changes
# (GECKON_STEADY_FRAMES), so that the two can be compared. Besides what the
# system charged, each line gives the time from input reaching the window to
# the display reporting its frame shown.
#
# Memory is given as the least and the most seen during the run. A process
# that is drawing has some 98 MB of the graphics driver's working memory
# counted against it, whatever the size of its window, and loses it about a
# second after its last frame; the range shows both states.
#
# TRIALS="label=VARIABLE=value,VARIABLE=value ..." runs each scenario with
# those settings instead; vendor/README.md lists the variables.
# GECKON_BENCH_WINDOW=1600x1000 among them gives the window another size.
#
# REPEAT=5 runs everything that many times and ends with the median and the
# range of each. One run is not enough to compare two builds by: on a
# display that changes its own rate (ProMotion), the time from a key to the
# screen came out anywhere from 18 to 29 ms in six runs of one build,
# typing at ten keys a second, with the frame at 2.4-2.6 ms in all of them.
#
# The screen must be unlocked, and the machine left alone for the four
# minutes or so that one round takes: a window that is not in front is not
# drawn.
#
# usage: scripts/bench.sh [scenario ...]     (all of them when none is named)
set -e
ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT="$ROOT/target/bench"
APP="$ROOT/dist/Geckon Code.app"
if (( $# )); then SCENARIOS=("$@"); else SCENARIOS=(idle pointer pointer-files scroll type type-slowly); fi

if ioreg -n Root -d1 -a | grep -A1 CGSSessionScreenIsLocked | grep -q true; then
  echo "The screen is locked; nothing is drawn on a locked screen. Unlock it and run this again." >&2
  exit 1
fi
[[ -d "$APP" ]] || "$ROOT/scripts/bundle.sh"
mkdir -p "$OUT/home" "$OUT/runs"
swiftc -O "$ROOT/bench/measure.swift" -o "$OUT/measure"
# A long file to scroll and type in: the app's own source, end to end.
cat "$ROOT"/src/*.rs "$ROOT"/src/editor/*.rs > "$OUT/long.rs"

run() { # label scenario [variable=value ...]
  local label="$1" scenario="$2" line front attempt log extra setting
  shift 2
  for attempt in 1 2 3; do
    log="$OUT/runs/$label-$scenario.log"; rm -f "$log"
    extra=(); for setting in "$@"; do extra+=(--env "$setting"); done
    # Measured from 3.5 to 9.5 seconds after launch, inside the eight
    # seconds for which the scenario runs.
    line=$("$OUT/measure" "$APP" 3.5 9.5 --env "HOME=$OUT/home" --env "GECKON_BENCH=$scenario" \
        --env "GECKON_BENCH_FILE=$OUT/long.rs" --env "GECKON_FRAME_LOG=$log" $extra -- "$ROOT" 2>&1) || true
    front=$(print -r -- "$line" | sed -E 's/.*"in_front":([0-9.]+).*/\1/')
    [[ "$front" == 1 || "$front" == 0.9* ]] && break
    sleep 2
  done
  python3 - "$log" "$label" "$scenario" "$line" "$attempt" <<'PY'
import json, sys
log, label, scenario, line, attempt = sys.argv[1:6]
inside, on = [], False
for row in open(log).read().split("\n"):
    counts = {}
    for part in row.split("  ")[1:]:
        if " " in part:
            name, count = part.rsplit(" ", 1)
            counts[name] = int(count)
    if "bench.end" in counts: on = False
    if on: inside.append(counts)
    if "bench.start" in counts: on = True
seconds = max(len(inside), 1)
total = lambda name: sum(counts.get(name, 0) for counts in inside)
try: measured = json.loads(line)
except ValueError: measured = {}
drawn, answers = total("drawn"), total("answers")
delay = f" | input to screen {total('delay-us') / answers / 1000:5.1f} ms, at worst " \
        f"{max(counts.get('longest-delay-us', 0) for counts in inside) / 1000:5.1f} ms, " \
        f"off the display's beat by {total('off-beat-us') / answers / 1000:4.2f} ms" if answers else ""
note = "" if measured.get("in_front", 0) >= 0.9 else "   NOT IN FRONT: these numbers mean nothing"
print(f"{label:7} {scenario:14} cpu {measured.get('cpu_percent', -1):5.1f}%  {measured.get('milliwatts', -1):6.0f} mW  "
      f"wake-ups {measured.get('wakeups_per_s', -1):5.0f}/s  memory {measured.get('memory_least_mb', -1):3.0f}-"
      f"{measured.get('memory_most_mb', -1):3.0f} MB | each second: "
      f"clock ticks {total('ticks') / seconds:4.0f}, frames drawn {drawn / seconds:4.0f}, shown again {total('shown') / seconds:4.0f} | "
      f"a frame takes {total('draw-us') / max(drawn, 1) / 1000:5.2f} ms{delay}{note}")
PY
}

REPEAT=${REPEAT:-1}
LINES_FILE="$OUT/runs/lines.txt"; : > "$LINES_FILE"
for round in {1..$REPEAT}; do
  for scenario in $SCENARIOS; do
    if [[ -n "$TRIALS" ]]; then
      for trial in ${=TRIALS}; do run "${trial%%=*}" "$scenario" ${(s:,:)${trial#*=}}; done
      continue
    fi
    run now "$scenario"
    run before "$scenario" GECKON_STEADY_FRAMES=1
  done
done | tee "$LINES_FILE"

(( REPEAT > 1 )) || exit 0
echo
python3 - "$LINES_FILE" <<'PY'
import re, statistics, sys
runs = {}
for line in open(sys.argv[1]):
    words = line.split()
    if len(words) < 2 or "NOT IN FRONT" in line:
        continue
    found = {name: re.search(pattern, line) for name, pattern in (
        ("cpu", r"cpu\s+([\d.]+)%"), ("frame", r"a frame takes\s+([\d.]+) ms"), ("delay", r"input to screen\s+([\d.]+) ms"))}
    runs.setdefault((words[0], words[1]), []).append({name: float(match[1]) for name, match in found.items() if match})
print(f"Median of {max(len(r) for r in runs.values())} runs (lowest-highest); runs not in front are left out")
for (label, scenario), group in runs.items():
    def spread(name, unit):
        values = [run[name] for run in group if name in run]
        return f"{statistics.median(values):5.1f}{unit} ({min(values):.1f}-{max(values):.1f})" if values else "    -"
    print(f"{label:7} {scenario:14} cpu {spread('cpu', '%')}  a frame {spread('frame', ' ms')}  input to screen {spread('delay', ' ms')}")
PY
