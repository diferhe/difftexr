#!/usr/bin/env bash
# Measures how long difftexr and pdflatex take with each feature of the
# command line, and writes the results as a Markdown table.
#
# The script makes an old and a new version of a document. Every paragraph
# has a sentence with a changed word and a reference to a section. Every
# fifth paragraph also has an equation with a changed term, every seventh a
# changed citation, and every tenth a figure. The image file of every other
# figure changes. Each case runs difftexr with one feature switched on and
# then compiles its output once, in rounds in which every case takes a turn.
# The baseline compares images as text only, so that each case shows what
# its feature adds. Each round also compiles the new version of every
# document without a diff, so that the table shows how much longer the
# output of difftexr takes to compile than the document it comes from.
#
# Usage: bench.sh [-n PARAGRAPHS] [-r ROUNDS] [-o RESULTS.md] [-k WORKDIR] [-i IMAGES]
#
#   -n  paragraphs in the document (default 300)
#   -r  timed rounds (default 7), after one round that is not timed
#   -o  where the table goes (default: standard output)
#   -k  keep the documents and outputs in WORKDIR instead of a temporary one
#   -i  the directory with old.png and new.png for the figures (default
#       tests/graphics-protocol next to this script)
#
# The table names the commit from $BENCH_COMMIT if set, and otherwise from
# the git repository that holds this script.
#
# Needs difftexr, git and pdflatex on the PATH. The difftexr binary is taken
# from $DIFFTEXR if set, and from the PATH otherwise.
set -euo pipefail

paragraphs=300
runs=7
results=
keep=
images=$(dirname "$(realpath "${BASH_SOURCE[0]}")")/../tests/graphics-protocol
while getopts "n:r:o:k:i:" option; do
  case $option in
    n) paragraphs=$OPTARG ;;
    r) runs=$OPTARG ;;
    o) results=$OPTARG ;;
    k) keep=$OPTARG ;;
    i) images=$OPTARG ;;
    *) exit 2 ;;
  esac
done

# A missing tool must stop the benchmark, instead of timing a command that
# fails at once.
for tool in git pdflatex; do
  command -v "$tool" > /dev/null || { echo "bench.sh needs $tool on the PATH" >&2; exit 1; }
done
difftexr=$(realpath "$(command -v "${DIFFTEXR:-difftexr}")")
images=$(realpath "$images")
if [[ -n $results ]]; then results=$(realpath "$results"); fi

if [[ -n $keep ]]; then
  mkdir -p "$keep"
  work=$(realpath "$keep")
  # The files of an earlier run are removed from the directory, so that none
  # of its files or times are counted again.
  rm -rf "$work/old" "$work/new" "$work/repo" "$work/times"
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

# Prints the command that runs difftexr for a case, with the output $3 and
# the options $2, for the document $1.
difftexr_command() {
  local document=$1 options=$2 output=$3
  case $document in
    git) printf 'cd %q && %q %s --git HEAD main.tex -o %q' "$work/repo" "$difftexr" "$options" "$output" ;;
    *) printf '%q %s %q %q -o %q' "$difftexr" "$options" "$work/old/$document.tex" "$work/new/$document.tex" "$output" ;;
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

# Runs the command $1 in the round that is not timed, and otherwise times
# it into file $2. A failing command stops the benchmark.
run() {
  if ((round == 0)); then
    bash -c "$1" > /dev/null 2>&1 || { echo "bench.sh: this failed: $1" >&2; exit 1; }
  else
    timed "$1" "$2"
  fi
}

# Runs the command $1 and appends how long it took, in milliseconds, to
# file $2. A failing command stops the benchmark.
timed() {
  local start end
  start=$EPOCHREALTIME
  bash -c "$1" > /dev/null 2>&1 || { echo "bench.sh: this failed: $1" >&2; exit 1; }
  end=$EPOCHREALTIME
  awk -v s="$start" -v e="$end" 'BEGIN { printf "%.3f\n", (e - s) * 1000 }' >> "$2"
}

# The cases take turns: each round runs every case once. If the machine is
# slower for a while, all cases are then slowed alike, and not only the
# cases that run in that time. The first round is not timed. It fills the
# caches of the system and writes the auxiliary files that pdflatex reads in
# later rounds.
mkdir -p "$work/times"
for ((round = 0; round <= runs; round++)); do
  echo "bench.sh: round $round of $runs" >&2
  for case in "${cases[@]}"; do
    IFS='|' read -r name _ document options <<< "$case"
    # The output is compiled where the new version's images are.
    if [[ $document == git ]]; then dir="$work/repo"; else dir="$work/new"; fi
    for tool in difftexr pdflatex; do
      if [[ $tool == difftexr ]]; then
        # The copies of old images from the run before are removed, so that
        # each run of --graphics-markup both writes them, as a first run does.
        # Other cases leave them, so that the kept output of that case still
        # shows them.
        if [[ $options == *"--graphics-markup both"* ]]; then rm -rf "$dir/difftexr-graphics"; fi
        command=$(difftexr_command "$document" "$options" "$dir/out-$name.tex")
      else
        command=$(compile_command "out-$name" "$dir")
      fi
      run "$command" "$work/times/$name-$tool"
    done
  done
  for document in "${sources[@]}"; do
    run "$(compile_command "$document" "$work/new")" "$work/times/source-$document"
  done
done

# --- The table ---------------------------------------------------------------

# Prints the median and the shortest of the times in file $1, separated by
# a space. Both depend less on other work on the machine than the mean.
timing() {
  sort -n "$1" | awk '{ t[NR] = $1 } END {
    median = NR % 2 ? t[(NR + 1) / 2] : (t[NR / 2] + t[NR / 2 + 1]) / 2
    print median, t[1]
  }'
}

# Prints the change from $2 to $1 in per cent, with a sign.
change() {
  awk -v value="$1" -v base="$2" 'BEGIN { printf "%+.0f %%", (value - base) / base * 100 }'
}

table() {
  local name description document options median fastest base base_d base_p row source
  read -r _ base_d < <(timing "$work/times/baseline-difftexr")
  read -r _ base_p < <(timing "$work/times/baseline-pdflatex")
  echo "# difftexr benchmark"
  echo
  echo "- Commit: ${BENCH_COMMIT:-$(git -C "$(dirname "$(realpath "${BASH_SOURCE[0]}")")" rev-parse --short HEAD 2> /dev/null || echo unknown)}"
  echo "- Date: $(date -u +%Y-%m-%dT%H:%MZ)"
  echo "- difftexr: $("$difftexr" --version 2> /dev/null || echo unknown)"
  echo "- pdfTeX: $(pdflatex --version | head -n 1)"
  echo "- Machine: $(uname -sm), $(nproc) processors"
  echo "- Document: $paragraphs paragraphs, $((paragraphs / 10)) figures"
  echo "- Rounds: $runs timed rounds"
  echo
  echo "Times are those of the fastest run, with the median in brackets. Other"
  echo "work on the machine can only slow a run down, so the fastest run shows"
  echo "best what a feature costs. The change compares the fastest runs with the"
  echo "baseline. Each round runs every case once."
  echo
  echo "The source column gives the time that pdflatex takes for the new version"
  echo "of the document, without a diff. The last column compares the output of"
  echo "difftexr with it, so it shows what the markup adds to the compilation."
  echo
  echo "| Case | What it adds | difftexr (ms) | Change | pdflatex (ms) | Change | Source pdflatex (ms) | Diff vs source |"
  echo "|---|---|---:|---:|---:|---:|---:|---:|"
  for case in "${cases[@]}"; do
    IFS='|' read -r name description document options <<< "$case"
    row="| $name | $description"
    for tool in difftexr pdflatex; do
      read -r median fastest < <(timing "$work/times/$name-$tool")
      if [[ $tool == difftexr ]]; then base=$base_d; else base=$base_p; fi
      row+=$(awk -v m="$median" -v f="$fastest" 'BEGIN { printf " | %.1f (%.1f)", f, m }')
      if [[ $name == baseline ]]; then row+=" | –"; else row+=" | $(change "$fastest" "$base")"; fi
    done
    # $fastest still holds the fastest compilation of the output.
    read -r median source < <(timing "$work/times/source-$(source_of "$document")")
    row+=$(awk -v m="$median" -v f="$source" 'BEGIN { printf " | %.1f (%.1f)", f, m }')
    row+=" | $(change "$fastest" "$source")"
    echo "$row |"
  done
}

if [[ -n $results ]]; then
  table > "$results"
  echo "bench.sh: wrote $results" >&2
else
  table
fi
