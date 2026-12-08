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

# Compiles a .tex file twice, so that the table of contents and references
# are complete. Prints the end of the log if compilation fails. The engine
# is the second argument, pdflatex by default.
compile() {
  local dir file engine=${2:-pdflatex}
  dir=$(dirname "$1")
  file=$(basename "$1")
  for _ in 1 2; do
    if ! (cd "$dir" && "$engine" -interaction=nonstopmode -halt-on-error "$file" > /dev/null); then
      tail -n 20 "${1%.tex}.log"
      return 1
    fi
  done
}

# Prints a file the way TeX reads it, roughly: comments are removed together
# with the line break after them (a blank line after a comment still ends the
# paragraph), a blank line becomes a paragraph mark, and other runs of
# whitespace become one space.
normalise() {
  perl -0777 -pe '
    s/(?<!\\)((?:\\\\)*)%[^\n]*\n[ \t]*\n/$1\n\n/g;
    s/(?<!\\)((?:\\\\)*)%[^\n]*\n?[ \t]*/$1/g;
    s/[ \t]*\n[ \t]*\n\s*/\x{b6}/g;
    s/\s+/ /g;
    s/ ?\x{b6} ?/\x{b6}/g;
    s/^ | $//g;
  ' "$1"
}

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

# Prints file $1 the way check_revisions compares it. With fine math markup
# ($2 is fine), spaces are removed as well: TeX ignores them inside
# mathematics, and the spacing inside a changed equation follows the new
# version, so declining all changes may move them.
form() {
  if [[ $2 == fine ]]; then
    normalise "$1" | tr -d ' '
  else
    normalise "$1"
  fi
}

# Checks that latexrevise turns the output $4 back into the new version $3
# and the old version $2. The accepted document is written next to the new
# version, and the declined one next to the old version, so that each finds
# the files of its own version. $5 says whether the files are full
# documents, and $6 is the math markup.
check_revisions() {
  local name=$1 old=$2 new=$3 output=$4 full_document=$5 math=$6
  local accepted declined
  accepted="$(dirname "$new")/accepted.tex"
  declined="$(dirname "$old")/declined.tex"
  latexrevise -a -q "$output" > "$accepted" 2> /dev/null
  latexrevise -d -q "$output" > "$declined" 2> /dev/null
  if [[ "$(form "$accepted" "$math")" != "$(form "$new" "$math")" ]]; then
    fail "$name: accepting all changes does not give the new version"
    diff <(form "$new" "$math" | fold -w 80) <(form "$accepted" "$math" | fold -w 80) | head -n 6 || true
  fi
  if [[ "$(form "$declined" "$math")" != "$(form "$old" "$math")" ]]; then
    fail "$name: declining all changes does not give the old version"
    diff <(form "$old" "$math" | fold -w 80) <(form "$declined" "$math" | fold -w 80) | head -n 6 || true
  fi
  if $full_document; then
    compile "$accepted" || fail "$name: the accepted document does not compile"
    compile "$declined" || fail "$name: the declined document does not compile"
  fi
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
