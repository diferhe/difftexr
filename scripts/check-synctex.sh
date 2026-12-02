#!/usr/bin/env bash
# Checks that `difftexr synctex` makes SyncTeX link the marked-up PDF with the
# files of the new version, in both directions. Uses a small project with an
# included file.
#
# Needs pdflatex and synctex on the PATH. The difftexr binary is taken from
# $DIFFTEXR if set, and from the PATH otherwise.

set -euo pipefail

difftexr=$(realpath "$(command -v "${DIFFTEXR:-difftexr}")")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"

mkdir -p old/ch new/ch
printf '%s\n' '\documentclass{article}' '\begin{document}' 'Intro line one.' '' \
  '\input{ch/body}' '' 'Closing words.' '\end{document}' | tee old/main.tex > new/main.tex
printf '%s\n' 'First paragraph of the body.' '' 'Second paragraph stays.' > old/ch/body.tex
printf '%s\n' 'First paragraph of the new body.' '' 'Second paragraph stays.' '' \
  'A third, added paragraph.' > new/ch/body.tex

"$difftexr" --flatten old/main.tex new/main.tex -o diff.tex
pdflatex -synctex=1 -interaction=nonstopmode diff.tex > /dev/null
"$difftexr" synctex diff.synctex.gz

body=$(realpath new/ch/body.tex)
main=$(realpath new/main.tex)

# From the editor to the PDF: line 5 of the included file is the added
# paragraph, and must be found.
forward=$(synctex view -i "5:0:$body" -o diff.pdf)
x=$(grep -m1 '^x:' <<< "$forward" | cut -d: -f2)
y=$(grep -m1 '^y:' <<< "$forward" | cut -d: -f2)
[[ -n $x && -n $y ]] || { echo "FAIL forward search from $body:5"; exit 1; }
closing=$(synctex view -i "7:0:$main" -o diff.pdf | grep -m1 '^y:' | cut -d: -f2)
[[ -n $closing ]] || { echo "FAIL forward search from $main:7"; exit 1; }

# From the PDF back to the editor: the same place must lead to the same line.
inverse=$(synctex edit -o "1:$x:$y:diff.pdf")
grep -q "^Input:$body\$" <<< "$inverse" || { echo "FAIL inverse search: $inverse"; exit 1; }
grep -q '^Line:5$' <<< "$inverse" || { echo "FAIL inverse search: $inverse"; exit 1; }

echo "synctex check passed"
