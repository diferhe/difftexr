#!/usr/bin/env bash
# Checks difftexr against the fixtures in the directory given as the first
# argument (default: tests/fixtures). A fixture is either a directory with an
# old.tex and a new.tex, or a line in roundtrip-cases.txt in that directory.
# For each fixture it checks that:
#
#   1. old.tex and new.tex compile on their own,
#   2. the output of difftexr compiles, in every style,
#   3. latexrevise turns the output back into new.tex (accepting all changes)
#      and into old.tex (declining all changes), and both of those compile.
#      Comments and the amount of whitespace are ignored when comparing, but
#      paragraph breaks and the line breaks that comments remove are not.
#
# Fixtures without \begin{document} are fragments, so only the comparison
# in step 3 runs for them.
#
# Needs pdflatex, latexrevise and perl on the PATH. The difftexr binary is
# taken from $DIFFTEXR if set, and from the PATH otherwise.

set -euo pipefail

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
# are complete. Prints the end of the log if compilation fails.
compile() {
  local dir file
  dir=$(dirname "$1")
  file=$(basename "$1")
  for _ in 1 2; do
    if ! (cd "$dir" && pdflatex -interaction=nonstopmode -halt-on-error "$file" > /dev/null); then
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

# Runs all checks on the old.tex and new.tex in the directory $1, which may
# be changed. $2 names the fixture in messages.
check() {
  local dir=$1 name=$2 full_document=true
  cd "$dir"
  grep -q '\\begin{document}' new.tex || full_document=false

  if $full_document; then
    compile "$dir/old.tex" || fail "$name: old.tex does not compile"
    compile "$dir/new.tex" || fail "$name: new.tex does not compile"
  fi

  for style in underline cfont; do
    "$difftexr" --style "$style" old.tex new.tex -o "diff-$style.tex" 2> /dev/null
    if $full_document; then
      compile "$dir/diff-$style.tex" || fail "$name: output in $style style does not compile"
    fi
  done

  latexrevise -a -q diff-underline.tex > accepted.tex 2> /dev/null
  latexrevise -d -q diff-underline.tex > declined.tex 2> /dev/null
  if [[ "$(normalise accepted.tex)" != "$(normalise new.tex)" ]]; then
    fail "$name: accepting all changes does not give new.tex"
    diff <(normalise new.tex | fold -w 80) <(normalise accepted.tex | fold -w 80) | head -n 6 || true
  fi
  if [[ "$(normalise declined.tex)" != "$(normalise old.tex)" ]]; then
    fail "$name: declining all changes does not give old.tex"
    diff <(normalise old.tex | fold -w 80) <(normalise declined.tex | fold -w 80) | head -n 6 || true
  fi
  if $full_document; then
    compile "$dir/accepted.tex" || fail "$name: the accepted document does not compile"
    compile "$dir/declined.tex" || fail "$name: the declined document does not compile"
  fi
  cd - > /dev/null
}

for dir in "$fixtures"/*/; do
  name=$(basename "$dir")
  mkdir -p "$work/$name"
  cp "$dir/old.tex" "$dir/new.tex" "$work/$name/"
  check "$work/$name" "$name"
done

number=0
if [[ -f "$fixtures/roundtrip-cases.txt" ]]; then
  while IFS='|' read -r old new; do
    [[ -z $old || $old == \#* ]] && continue
    number=$((number + 1))
    dir="$work/case-$number"
    mkdir -p "$dir"
    printf '\\documentclass{article}\n\\begin{document}\n%b\n\\end{document}\n' "$old" > "$dir/old.tex"
    printf '\\documentclass{article}\n\\begin{document}\n%b\n\\end{document}\n' "$new" > "$dir/new.tex"
    check "$dir" "case $number ($old | $new)"
  done < "$fixtures/roundtrip-cases.txt"
fi

if ((failures > 0)); then
  echo "$failures check(s) failed"
  exit 1
fi
echo "all fixtures passed (${number:-0} short cases included)"
