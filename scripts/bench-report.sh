#!/usr/bin/env bash
# Turns the results that scripts/bench.sh writes with -j into reports, and
# keeps the history of main for the Pages site.
#
# Usage:
#   bench-report.sh markdown RESULTS.json
#       prints the table, as the job summary shows it
#   bench-report.sh comment RESULTS.json
#       prints the comment for a pull request, from a run with -b
#   bench-report.sh html RESULTS.json [HISTORY.json] [LATEXDIFF.json]
#       prints the page, with history and upstream comparisons if given
#   bench-report.sh history HISTORY.json RESULTS.json ORDER
#       prints the history with the run added. ORDER is a file with the
#       commits of main, newest first, as `git rev-list --first-parent`
#       prints them. A missing HISTORY.json counts as an empty history.
#
# The comment and the page link to the workflow run if $BENCH_RUN_URL is
# set. The page template is taken from $BENCH_TEMPLATE if set, and otherwise
# from next to this script.
#
# Needs jq.
set -euo pipefail

here=$(dirname "$(realpath "${BASH_SOURCE[0]}")")
template=${BENCH_TEMPLATE:-$here/bench-report.html}

# The jq functions that the reports share.
# shellcheck disable=SC2016
lib='
def median: sort | if length % 2 == 1 then .[length / 2 | floor]
                   else (.[length / 2 - 1] + .[length / 2]) / 2 end;

def choose($n; $k): reduce range(0; $k) as $i (1; . * ($n - $i) / ($i + 1));

# The number of rounds out of $n that must point the same way for a
# two-sided sign test at the 5 % level, or $n + 1 if no number is enough.
def needed($n):
  [range(0; $n + 1) as $k
   | select(2 * ([range($k; $n + 1) as $j | choose($n; $j)] | add) / pow(2; $n) <= 0.05)
   | $k] | first // ($n + 1);

# Compares the times of a pull request with those of its base, round by
# round. A case counts as slower or faster if the median of the ratios
# differs from 1 by more than 5 % and enough rounds point the same way. A
# large change on which the rounds do not agree is uncertain.
def verdict($pr; $base; $needed):
  [range(0; $pr | length) as $i | $pr[$i] / $base[$i]] as $ratios
  | ($ratios | median) as $median
  | ([$ratios[] | select(. > 1)] | length) as $up
  | ([$ratios[] | select(. < 1)] | length) as $down
  | {ratio: $median,
     verdict: (if ($median - 1 | fabs) <= 0.05 then "no clear change"
               elif ([$up, $down] | max) >= $needed then
                 (if $median > 1 then "slower" else "faster" end)
               else "uncertain" end)};

# Adds the comparison with the base to each case that the base ran.
def compared:
  needed(.meta.rounds) as $needed
  | .needed = $needed
  | .cases |= map(
      if .base.status == "measured" then
        .compare = {difftexr: verdict(.difftexr.times; .base.difftexr.times; $needed),
                    pdflatex: verdict(.pdflatex.times; .base.pdflatex.times; $needed)}
      else . end);

def comparing: any(.cases[]; has("base"));

def pct($value; $base):
  (($value - $base) / $base * 100 | round) as $p
  | (if $p > 0 then "+" elif $p < 0 then "−" else "±" end) + ($p | fabs | tostring) + " %";

# Prints a number with one decimal, or with none if $digits is 0.
def fixed($digits):
  if $digits == 0 then round | tostring
  else (. * 10 | round) as $t | "\($t / 10 | floor).\($t % 10)" end;

# Prints a time in milliseconds with a precision that suits its size.
def ms:
  if . >= 1000 then (. / 10 | round) as $t | "\($t / 100 | floor).\($t % 100 + 100 | tostring | .[1:]) s"
  elif . >= 100 then "\(fixed(0)) ms"
  else "\(fixed(1)) ms" end;

def short: if test("^[0-9a-f]{12,}") then .[0:7] else . end;

def facts:
  "- Commit: \(.meta.commit | short)",
  (if .meta.base_commit then "- Base: \(.meta.base_commit | short)" else empty end),
  "- Date: \(.meta.date)",
  "- difftexr: \(.meta.version)",
  "- pdfTeX: \(.meta.pdftex)",
  "- Machine: \(.meta.system), \(.meta.processors) processors\(if .meta.cpu then ", \(.meta.cpu)" else "" end)",
  "- Document: \(.meta.paragraphs) paragraphs, \(.meta.figures) figures",
  "- Rounds: \(.meta.rounds) timed, after one warm-up round";

def table:
  .sources as $sources
  | .cases[0] as $baseline
  | "| Case | What it adds | difftexr (ms) | Change | pdflatex (ms) | Change | Source pdflatex (ms) | Diff vs source |",
    "|---|---|---:|---:|---:|---:|---:|---:|",
    (.cases | to_entries[] | .key as $i | .value
     | $sources[.source] as $source
     | "| \(.name) | \(.description)"
       + " | \(.difftexr.fastest | fixed(1)) (\(.difftexr.median | fixed(1)))"
       + " | \(if $i == 0 then "–" else pct(.difftexr.fastest; $baseline.difftexr.fastest) end)"
       + " | \(.pdflatex.fastest | fixed(0)) (\(.pdflatex.median | fixed(0)))"
       + " | \(if $i == 0 then "–" else pct(.pdflatex.fastest; $baseline.pdflatex.fastest) end)"
       + " | \($source.fastest | fixed(0)) (\($source.median | fixed(0)))"
       + " | \(pct(.pdflatex.fastest; $source.fastest)) |");

def mark: if . == "slower" or . == "faster" then "**\(.)**" else . end;

def comparison_cell($tool):
  if .compare then
    "\(.base[$tool].median | ms) → \(.[$tool].median | ms), \(pct(.[$tool].median; .base[$tool].median)) | \(.compare[$tool].verdict | mark)"
  else "new in this pull request | –" end;

def comparison:
  [.cases[].compare | select(.) | .difftexr.verdict, .pdflatex.verdict] as $verdicts
  | (["slower", "faster", "uncertain"] | map(. as $v | {($v): ($verdicts | map(select(. == $v)) | length)}) | add) as $count
  | (if $count.slower + $count.faster + $count.uncertain == 0 then "No clear change in any case."
     else [($count | to_entries[] | select(.value > 0) | "\(.value) \(.key)")] | join(", ") | "Changes: \(.)."
     end),
    "",
    "| Case | difftexr: base → this PR | | pdflatex: base → this PR | |",
    "|---|---:|---|---:|---|",
    (.cases[] | "| \(.name) | \(comparison_cell("difftexr")) | \(comparison_cell("pdflatex")) |"),
    "",
    "Times are the medians of the rounds, and the change compares them. The verdict pairs each round of this pull request with the same round of the base instead, which removes most of the noise that the two share. A case counts as slower or faster when the median of the ratios from each round moves by more than 5 % and "
    + (if .needed > .meta.rounds then "enough rounds point the same way for a sign test at the 5 % level, which \(.meta.rounds) rounds are too few for."
       else "at least \(.needed) of the \(.meta.rounds) rounds point the same way (a sign test at the 5 % level)." end)
    + " Uncertain means a large change on which the rounds do not agree.";
'

# Prints the markdown table for the results in file $1.
markdown() {
  jq -r "$lib"'
    compared
    | "# difftexr benchmark", "", facts, "",
      "Each time is that of the fastest run, with the median in brackets. The",
      "fastest run depends least on other work on the machine. The change",
      "compares the fastest runs with the baseline. The source column is the new",
      "version of the document compiled without a diff, and the last column",
      "compares the diff with it, so it shows what the markup adds.",
      "", table,
      (if comparing then "", "## Against the base", "", comparison else empty end)
  ' "$1"
}

# Prints the comment for a pull request for the results in file $1.
comment() {
  jq -r --arg run "${BENCH_RUN_URL:-}" "$lib"'
    compared
    | "<!-- difftexr-bench -->",
      "### Benchmark against the base",
      "",
      "The merge of this pull request (`\(.meta.commit | short)`) against its base (`\(.meta.base_commit // "unknown" | short)`), both timed in the same \(.meta.rounds) rounds on one runner"
      + (if $run != "" then ". [Full report](\($run))" else "" end) + ".",
      "",
      comparison
  ' "$1"
}

# Prints the page for the results in file $1, with the history in file $2
# if it is given.
page() {
  local data page marker='/*BENCH-DATA*/'
  # A "<" inside a string could close the script element, so it is written
  # as an escape, which means the same in JSON and in JavaScript.
  data=$(jq -c --arg run "${BENCH_RUN_URL:-}" --slurpfile history "${2:-/dev/null}" \
    --slurpfile latexdiff "${3:-/dev/null}" "$lib"'
    {results: compared, history: ($history[0] // null),
      latexdiff: (if $latexdiff[0].meta.suite == .meta.suite
        and $latexdiff[0].meta.key == .meta.latexdiff_key then $latexdiff[0] else null end),
      runUrl: (if $run == "" then null else $run end)}
  ' "$1" | sed 's/</\\u003c/g')
  page=$(< "$template")
  printf '%s%s%s\n' "${page%%"$marker"*}" "$data" "${page#*"$marker"}"
}

# Prints the history in file $1 with the results in file $2 added. Each
# entry keeps what the charts need. An entry for the same commit is
# replaced, so that a run that is repeated is not counted twice. The entries
# are ordered by the commits of main in file $3, newest first, and entries
# for commits that are not on main are dropped. The newest 100 are kept.
history() {
  local history=$1
  if [[ ! -e $history ]]; then history=/dev/null; fi
  jq -n --slurpfile history "$history" --slurpfile results "$2" --rawfile order "$3" "$lib"'
    ($order | split("\n") | map(select(. != "")) | to_entries | map({(.value): .key}) | add // {}) as $position
    | $results[0] as $run
    | ($run.sources) as $sources
    | {
        commit: $run.meta.commit, date: $run.meta.date, cpu: $run.meta.cpu, suite: $run.meta.suite,
        difftexr: $run.cases[0].difftexr.fastest,
        markup: ([$run.cases[] | .pdflatex.fastest / $sources[.source].fastest - 1] | median)
      } as $entry
    | {entries: (
        [($history[0].entries // [])[] | select(.commit != $entry.commit)] + [$entry]
        | map(select($position[.commit] != null))
        | sort_by($position[.commit])
        | .[:100])}
  '
}

case ${1:-} in
  markdown) markdown "$2" ;;
  comment) comment "$2" ;;
  html) page "$2" "${3:-}" "${4:-}" ;;
  history) history "$2" "$3" "$4" ;;
  *)
    echo "usage: bench-report.sh markdown|comment|html|history ..." >&2
    exit 2
    ;;
esac
