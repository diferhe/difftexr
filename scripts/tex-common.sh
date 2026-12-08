# Functions shared by the scripts that compile and compare TeX documents.
# The script that sources this defines fail, which counts a failure.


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
