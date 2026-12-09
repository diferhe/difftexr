#!/usr/bin/env bash
# Measures how long difftexr and pdflatex take with each feature of the
# command line, and writes the results as JSON and as a Markdown table.
#
# The script makes an old and a new version of a document. Every paragraph
# has a sentence with a changed word and a reference to a section. Every
# fifth paragraph also has an equation with a changed term, every seventh a
# changed citation, and every tenth a figure. The image file of every other
# figure changes. Each case runs difftexr with one feature switched on and
# then compiles its output once, in rounds in which every case takes a turn.
# The baseline compares images as text only, so that each case shows what
# its feature adds. Each round also compiles the new version of every
# document without a diff, so that the results show how much longer the
# output of difftexr takes to compile than the document it comes from.
#
# With -b, every case also runs a second difftexr, the base, in the same
# rounds, so that the two can be compared on the same machine at the same
# time. This is how CI compares a pull request with the branch it targets.
#
# Usage: bench.sh [-n PARAGRAPHS] [-r ROUNDS] [-o RESULTS.md] [-j RESULTS.json]
#                 [-b BASE_DIFFTEXR] [-k WORKDIR] [-i IMAGES]
#
#   -n  paragraphs in the document (default 300)
#   -r  timed rounds (default 7), after one round that is not timed
#   -o  where the Markdown table goes (default: standard output, unless -j
#       is given)
#   -j  where the results go as JSON, for bench-report.sh
#   -b  a second difftexr binary to compare with
#   -k  keep the documents and outputs in WORKDIR instead of a temporary one
#   -i  the directory with old.png and new.png for the figures (default
#       tests/graphics-protocol next to this script)
#
# The results name the commit from $BENCH_COMMIT if set, and otherwise from
# the git repository that holds this script. $BENCH_BASE_COMMIT names the
# commit of the base.
#
# Needs difftexr, git, jq and pdflatex on the PATH. The difftexr binary is
# taken from $DIFFTEXR if set, and from the PATH otherwise. The report script
# is taken from $BENCH_REPORT if set, and otherwise from next to this script.
set -euo pipefail

here=$(dirname "$(realpath "${BASH_SOURCE[0]}")")
paragraphs=300
runs=7
markdown=
json=
base_binary=
keep=
images=$here/../tests/graphics-protocol
while getopts "n:r:o:j:b:k:i:" option; do
  case $option in
    n) paragraphs=$OPTARG ;;
    r) runs=$OPTARG ;;
    o) markdown=$OPTARG ;;
    j) json=$OPTARG ;;
    b) base_binary=$OPTARG ;;
    k) keep=$OPTARG ;;
    i) images=$OPTARG ;;
    *) exit 2 ;;
  esac
done

# A missing tool must stop the benchmark, instead of timing a command that
# fails at once.
for tool in git jq pdflatex; do
  command -v "$tool" > /dev/null || { echo "bench.sh needs $tool on the PATH" >&2; exit 1; }
done
report=${BENCH_REPORT:-$here/bench-report.sh}
difftexr=$(realpath "$(command -v "${DIFFTEXR:-difftexr}")")
if [[ -n $base_binary ]]; then base_binary=$(realpath "$base_binary"); fi
images=$(realpath "$images")
if [[ -n $markdown ]]; then markdown=$(realpath "$markdown"); fi
if [[ -n $json ]]; then json=$(realpath "$json"); fi

if [[ -n $keep ]]; then
  mkdir -p "$keep"
  work=$(realpath "$keep")
  # The files of an earlier run are removed from the directory, so that none
  # of its files or times are counted again.
  rm -rf "$work/old" "$work/new" "$work/repo" "$work/pr" "$work/base" "$work/times"
else
  work=$(mktemp -d)
  trap 'rm -rf "$work"' EXIT
fi

# --- The documents -----------------------------------------------------------

# Prints the preamble of a version. $1 is "generic" for hyperref's generic
# driver, which \DocumentMetadata selects, and anything else for the classic
# one.
preamble() {
  if [[ $1 == generic ]]; then echo '\DocumentMetadata{}'; fi
  cat << 'EOF'
\documentclass{article}
\usepackage{amsmath}
\usepackage{graphicx}
\usepackage[colorlinks]{hyperref}
\begin{document}
\section{Introduction}\label{sec:intro}
\section{Results}\label{sec:results}
EOF
}

# Prints paragraphs $2 to $3 of version $1, which is old or new.
paragraphs() {
  local version=$1 first=$2 last=$3 i word term key figure
  for ((i = first; i <= last; i++)); do
    if [[ $version == old ]]; then word=early term=b key=k2; else word=late term=c key=k3; fi
    echo "Paragraph $i starts with ordinary words, and this $word sentence refers to Section~\\ref{sec:results} before it ends."
    if ((i % 5 == 0)); then
      echo "\\begin{equation} x_{$i} = a + $term \\end{equation}"
    fi
    if ((i % 7 == 0)); then
      echo "This claim follows earlier work~\\cite{k1,$key}."
    fi
    if ((i % 10 == 0)); then
      figure=$((i / 10))
      printf '%s\n' '\begin{figure}[h]' '  \centering' \
        "  \\includegraphics[width=2cm]{fig$figure}" "  \\caption{Figure $figure.}" '\end{figure}'
    fi
    echo
  done
}

# Prints the end of a version, with the references that the citations use.
ending() {
  cat << 'EOF'
\begin{thebibliography}{9}
\bibitem{k1} A. Author, First work.
\bibitem{k2} B. Author, Second work.
\bibitem{k3} C. Author, Third work.
\end{thebibliography}
\end{document}
EOF
}

# Writes the files of version $1 into directory $1: main.tex, the same
# document with the generic driver in generic.tex, the document split into
# chapters that split.tex includes, and the images.
write_version() {
  local version=$1 dir="$work/$1" figures chapter first last
  mkdir -p "$dir"
  { preamble classic; paragraphs "$version" 1 "$paragraphs"; ending; } > "$dir/main.tex"
  { preamble generic; paragraphs "$version" 1 "$paragraphs"; ending; } > "$dir/generic.tex"
  {
    preamble classic
    for ((chapter = 0; chapter * 50 < paragraphs; chapter++)); do
      first=$((chapter * 50 + 1))
      last=$((first + 49 > paragraphs ? paragraphs : first + 49))
      paragraphs "$version" "$first" "$last" > "$dir/chapter$chapter.tex"
      echo "\\input{chapter$chapter}"
    done
    ending
  } > "$dir/split.tex"
  # The images may come from the Nix store, where files cannot be written,
  # so they are copied with permission to write.
  figures=$((paragraphs / 10))
  for ((i = 1; i <= figures; i++)); do
    # Every other image changes between the versions.
    if [[ $version == new ]] && ((i % 2 == 0)); then
      install -m 644 "$images/new.png" "$dir/fig$i.png"
    else
      install -m 644 "$images/old.png" "$dir/fig$i.png"
    fi
  done
}

write_version old
write_version new

# A repository whose last commit holds the old version, with the new one in
# its working tree, for --git.
mkdir -p "$work/repo"
cp "$work/old/"* "$work/repo/"
git -C "$work/repo" init -q
git -C "$work/repo" add -A
git -C "$work/repo" -c user.name=bench -c user.email=bench@localhost commit -qm old
cp "$work/new/"* "$work/repo/"

# The sides are the binaries that are timed: pr, the difftexr under test,
# and with -b also base. Each side gets its own copy of the new version and
# of the repository, so that no side reads files that another side wrote,
# such as the copies of old images or the auxiliary files of pdflatex. The
# source documents are compiled in new/, which no side writes to.
sides=(pr)
if [[ -n $base_binary ]]; then sides+=(base); fi
for side in "${sides[@]}"; do
  mkdir -p "$work/$side" "$work/times/$side"
  cp -a "$work/new" "$work/$side/new"
  cp -a "$work/repo" "$work/$side/repo"
done
mkdir -p "$work/times/source"

# Prints the difftexr binary of side $1.
binary_of() {
  if [[ $1 == base ]]; then echo "$base_binary"; else echo "$difftexr"; fi
}

# --- The cases ---------------------------------------------------------------

# Each case is a name, a description, the document and the options. The
# document is main, generic or split, compared from old/ to new/, or git,
# compared from the last commit of repo/ to its working tree.
cases=(
  "baseline|images compared as text|main|--graphics-markup none"
  "graphics|images framed when their file changes (the default)|main|"
  "graphics-both|old images shown next to new ones|main|--graphics-markup both"
  "cfont|colour and font markup instead of underlines|main|--graphics-markup none --style cfont"
  "fine-math|changed terms marked inside equations|main|--graphics-markup none --math-markup fine"
  "citation-keys|citations marked key by key|main|--graphics-markup none --citation-markup keys"
  "citation-off|citations compared as plain text|main|--graphics-markup none --citation-markup off"
  "colours|custom colours of added and deleted text|main|--graphics-markup none --add-color HTML:1f77b4 --del-color red!70!black"
  "generic-driver|hyperref's generic driver (\\DocumentMetadata)|generic|--graphics-markup none"
  "flatten|chapters inlined from included files|split|--graphics-markup none --flatten"
  "git|old version read from git|git|--graphics-markup none"
)

# Prints the command that runs the difftexr binary $1 for a case on side $5,
# with the document $2, the options $3 and the output $4.
difftexr_command() {
  local binary=$1 document=$2 options=$3 output=$4 side=$5
  case $document in
    git) printf 'cd %q && %q %s --git HEAD main.tex -o %q' "$work/$side/repo" "$binary" "$options" "$output" ;;
    *) printf '%q %s %q %q -o %q' "$binary" "$options" "$work/old/$document.tex" "$work/$side/new/$document.tex" "$output" ;;
  esac
}

# Prints the command that compiles the file $1.tex in directory $2.
compile_command() {
  printf 'cd %q && pdflatex -interaction=nonstopmode -halt-on-error %q.tex' "$2" "$1"
}

# The documents whose new version is compiled without a diff. The git case
# compares main.tex, so it needs no document of its own.
sources=(main generic split)

# Prints the document that holds the new version for the case document $1.
source_of() {
  if [[ $1 == git ]]; then echo main; else echo "$1"; fi
}

# --- The rounds --------------------------------------------------------------

# Reports that the command $1 failed, with the end of its output, and stops
# the benchmark.
failed() {
  echo "bench.sh: this failed: $1" >&2
  tail -n 20 "$work/last.log" >&2
  exit 1
}

# Runs the command $1 and appends how long it took, in milliseconds, to
# file $2.
timed() {
  local start end
  start=$EPOCHREALTIME
  bash -c "$1" > "$work/last.log" 2>&1 || failed "$1"
  end=$EPOCHREALTIME
  awk -v s="$start" -v e="$end" 'BEGIN { printf "%.3f\n", (e - s) * 1000 }' >> "$2"
}

# Runs the command $1 in the round that is not timed, and otherwise times
# it into file $2.
run() {
  if ((round == 0)); then
    bash -c "$1" > "$work/last.log" 2>&1 || failed "$1"
  else
    timed "$1" "$2"
  fi
}

# This is true if the base cannot run the case named $1.
unsupported() {
  [[ -e "$work/times/base/$1.unsupported" ]]
}

# Runs the case $1 on side $2: difftexr, and then pdflatex on its output.
run_case() {
  local side=$2 name document options dir command
  IFS='|' read -r name _ document options <<< "$1"
  if [[ $side == base ]] && unsupported "$name"; then return; fi
  # The output is compiled where the new version's images are.
  if [[ $document == git ]]; then dir="$work/$side/repo"; else dir="$work/$side/new"; fi
  # The copies of old images from the run before are removed, so that each
  # run of --graphics-markup both writes them, as a first run does. Other
  # cases leave them, so that the kept output of that case still shows them.
  if [[ $options == *"--graphics-markup both"* ]]; then rm -rf "$dir/difftexr-graphics"; fi
  command=$(difftexr_command "$(binary_of "$side")" "$document" "$options" "$dir/out-$name.tex" "$side")
  # The base may not know an option that the pull request adds. If clap
  # rejects an argument or a value in the first round, the case is not run
  # on the base. Any other failure stops the benchmark, so that a crash of
  # the base is not taken for a new feature.
  if ((round == 0)) && [[ $side == base ]] && ! bash -c "$command" > "$work/last.log" 2>&1; then
    if grep -qE '^error: (unexpected argument|invalid value)' "$work/last.log"; then
      echo "bench.sh: the base cannot run case $name" >&2
      touch "$work/times/base/$name.unsupported"
      return
    fi
    failed "$command"
  fi
  if ((round > 0)) || [[ $side != base ]]; then
    run "$command" "$work/times/$side/$name-difftexr"
  fi
  run "$(compile_command "out-$name" "$dir")" "$work/times/$side/$name-pdflatex"
}

# Compiles the source document $1 without a diff.
run_source() {
  run "$(compile_command "$1" "$work/new")" "$work/times/source/$1"
}

# The cases take turns: each round runs every case once. If the machine is
# slower for a while, all cases are then slowed alike, and not only the
# cases that run in that time. For the same reason, the source documents
# are compiled between the cases, and the two sides swap their order in
# every round. The first round is not timed. It fills the caches of the
# system and writes the auxiliary files that pdflatex reads in later rounds.
slot=$((${#cases[@]} / ${#sources[@]}))
if ((slot < 1)); then slot=1; fi
for ((round = 0; round <= runs; round++)); do
  echo "bench.sh: round $round of $runs" >&2
  order=("${sides[@]}")
  if ((round % 2 && ${#sides[@]} == 2)); then order=(base pr); fi
  next_source=0
  for i in "${!cases[@]}"; do
    for side in "${order[@]}"; do run_case "${cases[$i]}" "$side"; done
    if (((i + 1) % slot == 0 && next_source < ${#sources[@]})); then
      run_source "${sources[$next_source]}"
      next_source=$((next_source + 1))
    fi
  done
  for ((; next_source < ${#sources[@]}; next_source++)); do
    run_source "${sources[$next_source]}"
  done
done

# --- The results -------------------------------------------------------------

# Prints the times in file $1 as a JSON array.
times_of() {
  jq -s . "$1"
}

# Prints the results as JSON. Each list of times gets its fastest run and
# its median. Both depend less on other work on the machine than the mean.
results() {
  local case name description document options base suite
  suite=$(printf '%s\n' "$paragraphs" "${cases[@]}" | sha256sum | cut -c1-12)
  for case in "${cases[@]}"; do
    IFS='|' read -r name description document options <<< "$case"
    if [[ -z $base_binary ]]; then
      base=null
    elif unsupported "$name"; then
      base='{"status": "unsupported"}'
    else
      base=$(jq -n --argjson difftexr "$(times_of "$work/times/base/$name-difftexr")" \
        --argjson pdflatex "$(times_of "$work/times/base/$name-pdflatex")" \
        '{status: "measured", difftexr: $difftexr, pdflatex: $pdflatex}')
    fi
    jq -n --arg name "$name" --arg description "$description" --arg options "$options" \
      --arg source "$(source_of "$document")" \
      --argjson difftexr "$(times_of "$work/times/pr/$name-difftexr")" \
      --argjson pdflatex "$(times_of "$work/times/pr/$name-pdflatex")" \
      --argjson base "$base" \
      '{name: $name, description: $description, options: $options, source: $source,
        difftexr: $difftexr, pdflatex: $pdflatex}
       + if $base == null then {} else {base: $base} end'
  done | jq -s \
    --arg commit "${BENCH_COMMIT:-$(git -C "$here" rev-parse HEAD 2> /dev/null || echo unknown)}" \
    --arg base_commit "${BENCH_BASE_COMMIT:-}" \
    --arg date "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
    --arg version "$("$difftexr" --version 2> /dev/null || echo unknown)" \
    --arg base_version "$(if [[ -n $base_binary ]]; then "$base_binary" --version 2> /dev/null || echo unknown; fi)" \
    --arg pdftex "$(pdflatex --version | head -n 1)" \
    --arg system "$(uname -sm)" \
    --arg cpu "$(sed -n 's/^model name[[:space:]]*: //p' /proc/cpuinfo 2> /dev/null | head -n 1)" \
    --argjson processors "$(nproc)" \
    --argjson paragraphs "$paragraphs" \
    --argjson rounds "$runs" \
    --arg suite "$suite" \
    --argjson sources "$(for document in "${sources[@]}"; do
      jq -n --arg document "$document" --argjson times "$(times_of "$work/times/source/$document")" \
        '{($document): $times}'
    done | jq -s add)" \
    'def stats: {times: ., fastest: min,
        median: (sort | if length % 2 == 1 then .[length / 2 | floor]
                        else (.[length / 2 - 1] + .[length / 2]) / 2 end)};
     {
       meta: {
         commit: $commit, base_commit: (if $base_commit == "" then null else $base_commit end),
         date: $date, version: $version,
         base_version: (if $base_version == "" then null else $base_version end),
         pdftex: $pdftex, system: $system,
         cpu: (if $cpu == "" then null else $cpu end), processors: $processors,
         paragraphs: $paragraphs, figures: ($paragraphs / 10 | floor), rounds: $rounds,
         suite: $suite
       },
       sources: ($sources | map_values(stats)),
       cases: map(
         .difftexr |= stats | .pdflatex |= stats
         | if .base.status == "measured" then .base.difftexr |= stats | .base.pdflatex |= stats else . end
       )
     }'
}

results > "$work/results.json"
if [[ -n $json ]]; then
  cp "$work/results.json" "$json"
  echo "bench.sh: wrote $json" >&2
fi
if [[ -n $markdown ]]; then
  "$report" markdown "$work/results.json" > "$markdown"
  echo "bench.sh: wrote $markdown" >&2
elif [[ -z $json ]]; then
  "$report" markdown "$work/results.json"
fi
