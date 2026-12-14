#!/usr/bin/env bash
# Times three comparison tools on the shared benchmark documents.
# Usage: bench-latexdiff.sh [-n PARAGRAPHS] [-r ROUNDS] [-t SECONDS]
#                          [-j RESULTS.json] [-i IMAGES] [-c] [-K]
# -c checks each output with pdflatex outside the timed interval.
# -K prints the cache key without building or running any comparison tool.
set -euo pipefail
here=$(dirname "$(realpath "${BASH_SOURCE[0]}")")
paragraphs=300
runs=2
limit=40
json=
images=${BENCH_IMAGES:-$here/../tests/graphics-protocol}
version=${BENCH_LATEXDIFF_VERSION:-$(cat "$here/../nix/latexdiff-version")}
check=false
key_only=false
while getopts 'n:r:t:j:i:cK' option; do
  case $option in
    n) paragraphs=$OPTARG ;;
    r) runs=$OPTARG ;;
    t) limit=$OPTARG ;;
    j) json=$OPTARG ;;
    i) images=$OPTARG ;;
    c) check=true ;;
    K) key_only=true ;;
    *) exit 2 ;;
  esac
done
for value in "$paragraphs" "$runs" "$limit"; do
  [[ $value =~ ^[1-9][0-9]*$ ]] || { echo 'Expected positive integers.' >&2; exit 2; }
done
# shellcheck source=scripts/bench-inputs.sh
source "${BENCH_INPUTS:-$here/bench-inputs.sh}"
suite=$(bench_suite)
# The measurement script covers the mapping, rounds and timeout policy.
# The package definition covers the fast variant's source and dependencies.
key=$({ printf '%s\n' "$suite" "$version" "$runs" "$limit";
  cat "${BENCH_LATEXDIFF_SCRIPT:-${BASH_SOURCE[0]}}" "${BENCH_FAST_PACKAGE:-$here/../nix/latexdiff-fast.nix}" \
    "${BENCH_FLAKE_LOCK:-$here/../flake.lock}";
} | sha256sum | cut -c1-32)
if $key_only; then echo "$key"; exit; fi

for tool in jq git timeout latexdiff latexdiff-fast latexdiff-vc; do
  command -v "$tool" > /dev/null || { echo "Missing $tool" >&2; exit 1; }
done
difftexr=$(realpath "$(command -v "${DIFFTEXR:-difftexr}")")
for tool in latexdiff latexdiff-fast; do
  actual=$("$tool" --version 2>&1 | head -n 1)
  [[ $actual == "This is LATEXDIFF $version ("* ]] || {
    echo "Expected $tool $version, got $actual" >&2; exit 1;
  }
done
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
prepare_documents
tools=(difftexr latexdiff latexdiff-fast)
for side in "${tools[@]}"; do
  mkdir -p "$work/$side"
  cp -a "$work/new" "$work/$side/new"
  cp -a "$work/repo" "$work/$side/repo"
done

# These are the closest upstream options. Unmapped cases are omitted.
# Graphics modes mark changes in the source, not changes in image bytes.
upstream_options() {
  case $1 in
    baseline|generic-driver|git) echo '-t UNDERLINE --graphics-markup=none' ;;
    graphics) echo '-t UNDERLINE --graphics-markup=new-only' ;;
    graphics-both) echo '-t UNDERLINE --graphics-markup=both' ;;
    cfont) echo '-t CFONT --graphics-markup=none' ;;
    fine-math) echo '-t UNDERLINE --graphics-markup=none --math-markup=fine' ;;
    flatten) echo '-t UNDERLINE --graphics-markup=none --flatten' ;;
    *) return 1 ;;
  esac
}

# A timeout is censored at the limit. Errors keep their exit code and log.
# There is no warm-up round. All tools get the same timed rounds.
for ((round = 0; round < runs; round++)); do
  echo "bench-latexdiff.sh: round $((round + 1)) of $runs" >&2
  for case in "${cases[@]}"; do
    IFS='|' read -r name _ document options <<< "$case"
    if ! upstream=$(upstream_options "$name"); then continue; fi
    # Rotate which tool goes first in each round.
    for ((slot = 0; slot < ${#tools[@]}; slot++)); do
      side=${tools[$(((slot + round) % ${#tools[@]}))]}
      dir="$work/$side/new"
      [[ $document != git ]] || dir="$work/$side/repo"
      output="$dir/out-$name.tex"
      if [[ $side == difftexr ]]; then
        if [[ $options == *'--graphics-markup both'* ]]; then rm -rf "$dir/difftexr-graphics"; fi
        command=$(difftexr_command "$difftexr" "$document" "$options" "$output" "$side")
      elif [[ $document == git ]]; then
        fast=
        [[ $side != latexdiff-fast ]] || fast=--fast
        printf -v command 'cd %q && latexdiff-vc --git --force %s -r HEAD %s main.tex && cp main-diffHEAD.tex %q' \
          "$dir" "$fast" "$upstream" "$output"
      else
        printf -v command 'cd %q && %q %s %q %q > %q' \
          "$dir" "$side" "$upstream" "$work/old/$document.tex" "$dir/$document.tex" "$output"
      fi
      status=measured
      code=0
      call_limit=$limit
      if [[ $side == difftexr ]] && ((call_limit > 5)); then call_limit=5; fi
      start=$EPOCHREALTIME
      timeout --signal=TERM --kill-after=2 "$call_limit" bash -c "$command" > "$work/last.log" 2>&1 || code=$?
      end=$EPOCHREALTIME
      elapsed=$(awk -v s="$start" -v e="$end" 'BEGIN { printf "%.3f", (e - s) * 1000 }')
      if ((code == 124 || code == 137)); then status=timeout
      elif ((code != 0)); then status=error
      fi
      compile=unchecked
      if $check && [[ $status == measured ]]; then
        if (cd "$dir" && timeout --kill-after=5 30 pdflatex -interaction=nonstopmode -halt-on-error "out-$name.tex") > "$work/compile.log" 2>&1; then
          compile=passed
        else
          compile=failed
        fi
      fi
      jq -nc --arg name "$name" --arg tool "$side" --arg options "$upstream" \
        --argjson round "$round" \
        --arg status "$status" --arg compile "$compile" --argjson exit_code "$code" \
        --argjson elapsed "$elapsed" --argjson limit "$((call_limit * 1000))" \
        --rawfile log "$work/last.log" \
        '{name: $name, tool: $tool, options: $options,
          sample: {round: $round, status: $status, elapsed: $elapsed, limit: $limit,
            exit_code: $exit_code, compile: $compile}
            + if $status == "error" then {log: $log[-2000:]} else {} end}' >> "$work/samples.jsonl"
    done
  done
done
jq -s --arg suite "$suite" --arg key "$key" --arg version "$version" \
  --arg commit "${BENCH_COMMIT:-$(git -C "$here" rev-parse HEAD 2>/dev/null || echo unknown)}" \
  --arg date "$(date -u +%Y-%m-%dT%H:%M:%SZ)" --arg system "$(uname -sm)" \
  --arg cpu "$(sed -n 's/^model name[[:space:]]*: //p' /proc/cpuinfo 2>/dev/null | head -n 1)" \
  --arg difftexr_version "$("$difftexr" --version)" --argjson processors "$(nproc)" \
  --argjson paragraphs "$paragraphs" --argjson rounds "$runs" --argjson timeout "$limit" \
  '{meta: {suite: $suite, key: $key, latexdiff_version: $version, commit: $commit,
      date: $date, system: $system, cpu: $cpu, processors: $processors,
      difftexr_version: $difftexr_version, paragraphs: $paragraphs, rounds: $rounds, timeout: $timeout},
    cases: (group_by(.name) | map({name: .[0].name, options: .[0].options,
      tools: (group_by(.tool) | map({key: .[0].tool, value: {samples: map(.sample)}}) | from_entries)}))}' \
  "$work/samples.jsonl" > "${json:-/dev/stdout}"
