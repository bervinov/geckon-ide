#!/bin/sh
# A trial of the assistant with a real model: geckon, without a window,
# gives the assistant a few small jobs, answers its cards with a guard in
# the place of the user, and writes up what happened. See
# src/ai_panel/trial.rs for the jobs and the guard.
#
# This talks to the model your settings name, or the one GECKON_TRIAL_MODEL
# names, with the key geckon always uses for that model's provider (the
# Keychain may ask you to let this build read it; ANTHROPIC_API_KEY,
# OPENAI_API_KEY or DEEPSEEK_API_KEY in the environment works too), so it
# costs what those requests cost. Nothing else in the repository makes a
# request that costs anything.
#
#   scripts/trial.sh                              every job
#   GECKON_TRIAL_JOBS=fix scripts/trial.sh        one job, to see what one costs
#   GECKON_TRIAL_TOKENS=500000 scripts/trial.sh   stop after this many tokens sent
#   GECKON_TRIAL_MODEL=deepseek-v4-pro scripts/trial.sh   try this model
#   TRIAL_YES=1 scripts/trial.sh                  do not ask first
set -eu
cd "$(dirname "$0")/.."

stamp="$(date +%Y%m%d-%H%M%S)"
folder="${TRIAL_FOLDER:-${TMPDIR:-/tmp}/geckon-trial/$stamp}"
# The jobs are crates of their own: inside a repository they would be read
# as part of it, by cargo and by git.
parent="$(dirname "$folder")"
mkdir -p "$parent"
if git -C "$parent" rev-parse --show-toplevel >/dev/null 2>&1; then
    echo "$folder is inside a git repository; name a folder outside one with TRIAL_FOLDER." >&2
    exit 1
fi
if [ -e "$folder" ]; then
    echo "$folder is already there; a trial wants a folder of its own." >&2
    exit 1
fi

cat <<TEXT
A trial of geckon's assistant with a real model.

It will:
  - ask ${GECKON_TRIAL_MODEL:-the model your settings name} to do ${GECKON_TRIAL_JOBS:-four} small job(s), each on a
    Cargo crate of one page, in $folder
  - send requests with your key until the jobs are done, and no more than
    ${GECKON_TRIAL_TOKENS:-3000000} tokens in all (most of them read from the cache)
  - let the model build, test and run those crates, which runs code the
    model wrote, and refuse it every other command
  - write what happened to report.md there, with the tokens used

TEXT
if [ "${TRIAL_YES:-}" != 1 ]; then
    printf 'Type yes to go on: '
    read -r answer
    [ "$answer" = yes ] || { echo "Nothing was run."; exit 1; }
fi

cargo build --release --offline
# It leaves with 2, having asked nothing, when there is no key to ask with.
GECKON_TRIAL="$folder" target/release/geckon || exit $?

if [ -f "$folder/report.md" ]; then
    mkdir -p target/trial
    cp "$folder/report.md" "target/trial/$stamp.md"
    echo "A copy of the report is in target/trial/$stamp.md"
fi
