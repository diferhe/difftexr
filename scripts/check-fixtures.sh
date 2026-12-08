#!/usr/bin/env bash
# Checks difftexr against the fixtures in the directory given as the first
# argument (default: tests/fixtures). A fixture is either a directory with an
# old.tex and a new.tex, or a line in roundtrip-cases.txt in that directory.
# For each fixture it checks that:
#
#   1. old.tex and new.tex compile on their own,
#   2. the output of difftexr compiles, in every style and with both kinds of
#      math markup (whole and fine). Fine math markup is also compiled with
#      xelatex, if it is installed and new.tex compiles with it,
#   3. each word in the fixture's visible.txt, if it has one, can be found in
#      the text of the compiled output, so that the change can be seen, and
#      no citation or reference in it is undefined,
#   4. latexrevise turns each output back into new.tex (accepting all
#      changes) and into old.tex (declining all changes), and both of those
#      compile. Comments and the amount of whitespace are ignored when
#      comparing, but paragraph breaks and the line breaks that comments
#      remove are not.
#
# Fixtures without \begin{document} are fragments, so only the comparison
# in step 4 runs for them.
#
# A fixture can also hold an old/ and a new/ directory, each with a main.tex
# and the files it uses, such as images. Then the same file name can have
# different contents in the two versions. The output and the accepted
# document are compiled in new/, and the declined document in old/.
#
# Needs pdflatex, pdftotext, latexrevise and perl on the PATH. The difftexr
# binary is taken from $DIFFTEXR if set, and from the PATH otherwise.
# Fixtures are checked in parallel. Set $JOBS to limit how many at a time.
# A fixture directory may hold an options file with extra difftexr options,
# such as `--citation-markup keys`, on one line.

set -euo pipefail

# A missing tool must stop the checks: without perl, for example, every
# comparison would compare two empty texts and pass.
for tool in latexrevise pdflatex pdftotext perl; do
  command -v "$tool" > /dev/null || { echo "check-fixtures.sh needs $tool on the PATH" >&2; exit 1; }
done

fixtures=$(realpath "${1:-tests/fixtures}")
difftexr=$(realpath "$(command -v "${DIFFTEXR:-difftexr}")")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
failures=0

fail() {
  echo "FAIL $1"
  failures=$((failures + 1))
}

# shellcheck source=scripts/tex-common.sh
source "$(dirname "$(realpath "${BASH_SOURCE[0]}")")/tex-common.sh"

# Runs all checks on the fixture in the directory $1, which may be changed.
# $2 names the fixture in messages. The fixture is either old.tex and
# new.tex, or old/main.tex and new/main.tex.
check() {
  local dir=$1 name=$2 full_document=true old new
  if [[ -d "$dir/new" ]]; then
    old="$dir/old/main.tex"
    new="$dir/new/main.tex"
  else
    old="$dir/old.tex"
    new="$dir/new.tex"
  fi
  local new_dir
  new_dir=$(dirname "$new")
  # Extra difftexr options for this fixture, from its options file.
  local -a options=()
  if [[ -f "$dir/options" ]]; then read -r -a options < "$dir/options" || true; fi
  grep -q '\\begin{document}' "$new" || full_document=false

  if $full_document; then
    compile "$old" || fail "$name: the old version does not compile"
    compile "$new" || fail "$name: the new version does not compile"
  fi

  local style math out xelatex=false
  # The output is compiled with xelatex too, where the new version itself
  # compiles with it. Some classes need fonts for xelatex that may not be
  # installed.
  if $full_document && command -v xelatex > /dev/null \
    && (cd "$new_dir" && xelatex -interaction=nonstopmode -halt-on-error "$(basename "$new")" > /dev/null); then
    xelatex=true
  fi
  for math in whole fine; do
    for style in underline cfont; do
      out="$new_dir/diff-$style-$math.tex"
      "$difftexr" --style "$style" --math-markup "$math" "${options[@]}" "$old" "$new" -o "$out" 2> /dev/null
      if $full_document; then
        compile "$out" || fail "$name: output in $style style, $math math, does not compile"
        if [[ $math == fine ]] && $xelatex; then
          compile "$out" xelatex \
            || fail "$name: output in $style style, $math math, does not compile with xelatex"
        fi
        check_visible "$dir" "$name ($style style, $math math)" "${out%.tex}.pdf"
      fi
      check_revisions "$name ($style style, $math math)" "$old" "$new" "$out" "$full_document" "$math"
    done
  done
}

# Checks that each word listed in visible.txt in directory $1, one per line,
# appears in the text of the PDF at path $3, ignoring case. Compiling and
# round trips do not show whether a change can actually be seen. This does,
# for example for front matter, which the class prints in its title block or
# not at all.
check_visible() {
  local dir=$1 name=$2 pdf=$3 text word
  [[ -f "$dir/visible.txt" && -f "$pdf" ]] || return 0
  # A citation or reference that did not resolve would still let the words
  # appear, as "?", so it fails here.
  if grep -qiE "(citation|reference) .* undefined|There were undefined" "${pdf%.pdf}.log"; then
    fail "$name: the PDF has undefined citations or references"
  fi
  text=$(pdftotext "$pdf" - 2> /dev/null | tr '\n' ' ')
  while IFS= read -r word || [[ -n $word ]]; do
    [[ -z $word ]] && continue
    grep -qiF -- "$word" <<< "$text" || fail "$name: \"$word\" is not visible in the PDF"
  done < "$dir/visible.txt"
}

# The fixtures are checked in parallel, at most $JOBS at a time: by default
# as many as Nix allows in a build (NIX_BUILD_CORES), or one per processor.
# Each check writes its messages to a log and its number of failures to a
# file. The logs are printed in order at the end, so the output reads as if
# the fixtures had been checked one by one.
max_jobs=${JOBS:-${NIX_BUILD_CORES:-0}}
((max_jobs > 0)) || max_jobs=$(nproc)
checked=()

# Starts the checks of the fixture in directory $1, named $2 in messages, in
# the background, once a job slot is free.
start() {
  local dir=$1 name=$2
  while (($(jobs -rp | wc -l) >= max_jobs)); do
    wait -n || true
  done
  (
    failures=0
    check "$dir" "$name" > "$dir.log" 2>&1
    echo "$failures" > "$dir.failures"
  ) &
  checked+=("$dir")
}

for dir in "$fixtures"/*/; do
  name=$(basename "$dir")
  # The whole fixture is copied, so that tree fixtures keep their images.
  # The fixtures can be read-only, as in the Nix store, but the checks write
  # into the copy.
  cp -r "${dir%/}" "$work/$name"
  chmod -R u+w "$work/$name"
  start "$work/$name" "$name"
done

number=0
if [[ -f "$fixtures/roundtrip-cases.txt" ]]; then
  while IFS='|' read -r old new; do
    [[ -z $old || $old == \#* ]] && continue
    number=$((number + 1))
    dir="$work/case-$number"
    mkdir -p "$dir"
    printf '\\documentclass{article}\n\\usepackage{amsmath}\n\\begin{document}\n%b\n\\end{document}\n' "$old" > "$dir/old.tex"
    printf '\\documentclass{article}\n\\usepackage{amsmath}\n\\begin{document}\n%b\n\\end{document}\n' "$new" > "$dir/new.tex"
    start "$dir" "case $number ($old | $new)"
  done < "$fixtures/roundtrip-cases.txt"
fi
wait

# A check that stopped before it wrote its number of failures, for example
# because difftexr crashed, counts as one failure.
for dir in "${checked[@]}"; do
  cat "$dir.log"
  if [[ -f "$dir.failures" ]]; then
    failures=$((failures + $(cat "$dir.failures")))
  else
    echo "FAIL $(basename "$dir"): the checks stopped early"
    failures=$((failures + 1))
  fi
done

if ((failures > 0)); then
  echo "$failures check(s) failed"
  exit 1
fi
echo "all fixtures passed (${number:-0} short cases included)"
