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
#   4. the colours in the fixture's colours.txt, if it has one, are right in
#      the rendered pages of the output. Each colour listed as present must
#      be found there. Each colour listed as absent must not be found there,
#      but must be found in the rendered pages of old.tex or new.tex. This
#      shows, for example, that links in changed text take the colour of the
#      markup and that other links keep their own,
#   5. latexrevise turns each output back into new.tex (accepting all
#      changes) and into old.tex (declining all changes), and both of those
#      compile. Comments and the amount of whitespace are ignored when
#      comparing, but paragraph breaks and the line breaks that comments
#      remove are not.
#
# Fixtures without \begin{document} are fragments, so only the comparison
# in step 5 runs for them.
#
# A fixture can also hold an old/ and a new/ directory, each with a main.tex
# and the files it uses, such as images. Then the same file name can have
# different contents in the two versions. The output and the accepted
# document are compiled in new/, and the declined document in old/.
#
# Needs pdflatex, pdftotext, pdftoppm, latexrevise and perl on the PATH. The
# difftexr binary is taken from $DIFFTEXR if set, and from the PATH otherwise.
# Fixtures are checked in parallel. Set $JOBS to limit how many at a time.
# A fixture directory may hold an options file with extra difftexr options,
# such as `--citation-markup keys`, on one line.

set -euo pipefail

# A missing tool must stop the checks: without perl, for example, every
# comparison would compare two empty texts and pass.
for tool in latexrevise pdflatex pdftotext pdftoppm perl; do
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

  check_colours_file "$dir" "$name"
  if $full_document; then
    compile "$old" || fail "$name: the old version does not compile"
    compile "$new" || fail "$name: the new version does not compile"
    check_colours_seen "$dir" "$name" "${old%.tex}.pdf" "${new%.tex}.pdf"
  fi

  local style math out xelatex=false
  # The output is compiled with xelatex too, where the new version itself
  # compiles with it. Some classes need fonts for xelatex that may not be
  # installed.
  if $full_document && command -v xelatex > /dev/null \
    && (cd "$new_dir" && xelatex -interaction=nonstopmode -halt-on-error "$(basename "$new")" > /dev/null); then
    xelatex=true
  fi
  # A fixture with a requires-xelatex file is a check of xelatex itself, so
  # it fails instead of skipping xelatex.
  if [[ -f "$dir/requires-xelatex" ]] && ! $xelatex; then
    fail "$name: the new version does not compile with xelatex, or xelatex is missing"
  fi
  for math in whole fine; do
    for style in underline cfont; do
      out="$new_dir/diff-$style-$math.tex"
      "$difftexr" --style "$style" --math-markup "$math" "${options[@]}" "$old" "$new" -o "$out" 2> /dev/null
      if $full_document; then
        rm -f "${out%.tex}.pdf"
        compile "$out" || fail "$name: output in $style style, $math math, does not compile"
        check_visible "$dir" "$name ($style style, $math math)" "${out%.tex}.pdf"
        check_colours "$dir" "$name ($style style, $math math)" "${out%.tex}.pdf"
        # xelatex writes the same PDF and log, so the checks run again on
        # its output.
        if [[ $math == fine ]] && $xelatex; then
          if compile "$out" xelatex; then
            check_visible "$dir" "$name ($style style, $math math, xelatex)" "${out%.tex}.pdf"
            check_colours "$dir" "$name ($style style, $math math, xelatex)" "${out%.tex}.pdf"
          else
            fail "$name: output in $style style, $math math, does not compile with xelatex"
          fi
        fi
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

# Prints the colours of all pixels in the pages of PDF $1, each once, as six
# hexadecimal digits. The pages are rendered without anti-aliasing, so that
# the pixels of text have exactly the colour of the text. The function fails
# if the rendered pages cannot be read.
pixel_colours() {
  pdftoppm -r 150 -aa no -aaVector no "$1" | perl -e '
    binmode STDIN;
    local $/;
    my $data = <STDIN>;
    my %seen;
    my $pages = 0;
    pos($data) = 0;
    while (pos($data) < length $data) {
      $data =~ /\GP6\s+(\d+)\s+(\d+)\s+255\s/gc or die "pdftoppm wrote no binary PPM image\n";
      my $size = 3 * $1 * $2;
      pos($data) + $size <= length $data or die "pdftoppm wrote an incomplete image\n";
      # The pixels are read in chunks of 65536, so that the list of pixels
      # that unpack makes stays small.
      my $start = pos($data);
      for (my $offset = 0; $offset < $size; $offset += 3 * 65536) {
        my $length = $size - $offset < 3 * 65536 ? $size - $offset : 3 * 65536;
        $seen{$_} = 1 for unpack("(a3)*", substr($data, $start + $offset, $length));
      }
      pos($data) = $start + $size;
      $pages++;
    }
    $pages > 0 or die "pdftoppm wrote no pages\n";
    print "$_\n" for sort map { unpack("H6", $_) } keys %seen;
  '
}

# Checks that each line of colours.txt in directory $1, if there is one, is
# empty or holds "absent" or "present", a colour as six hexadecimal digits
# and possibly a description, and that at least one line holds a colour.
# Otherwise a misspelt line would silently check nothing.
check_colours_file() {
  local dir=$1 name=$2 line kind colour checks=0
  [[ -f "$dir/colours.txt" ]] || return 0
  while IFS= read -r line || [[ -n $line ]]; do
    [[ -z ${line//[[:space:]]/} ]] && continue
    read -r kind colour _ <<< "$line"
    if [[ $kind =~ ^(absent|present)$ && $colour =~ ^[0-9A-Fa-f]{6}$ ]]; then
      checks=$((checks + 1))
    else
      fail "$name: colours.txt has a line that is not a colour check: $line"
    fi
  done < "$dir/colours.txt"
  ((checks > 0)) || fail "$name: colours.txt has no colour checks"
}

# Prints the colours listed in colours.txt in directory $1 after the word $2,
# which is "absent" or "present". Each line of colours.txt holds one of these
# words, a colour as six hexadecimal digits and possibly a description.
listed_colours() {
  awk -v kind="$2" '$1 == kind { print tolower($2) }' "$1/colours.txt"
}

# Checks that each absent colour in colours.txt in directory $1 can be found
# in the PDF of the old version ($3) or of the new one ($4). Otherwise
# check_colours could not show that the output lacks it.
check_colours_seen() {
  local dir=$1 name=$2 old_pdf=$3 new_pdf=$4 colour seen
  [[ -f "$dir/colours.txt" && -f "$old_pdf" && -f "$new_pdf" ]] || return 0
  if ! seen=$(pixel_colours "$old_pdf" && pixel_colours "$new_pdf"); then
    fail "$name: the PDF of the old or the new version cannot be rendered"
    return
  fi
  for colour in $(listed_colours "$dir" absent); do
    grep -qx -- "$colour" <<< "$seen" || fail "$name: colour $colour is not in the old or the new version"
  done
}

# Checks the colours of the PDF at path $3 against colours.txt in directory
# $1: no absent colour may be found in it, and each present colour must be.
check_colours() {
  local dir=$1 name=$2 pdf=$3 colour seen
  [[ -f "$dir/colours.txt" && -f "$pdf" ]] || return 0
  if ! seen=$(pixel_colours "$pdf"); then
    fail "$name: the PDF cannot be rendered"
    return
  fi
  for colour in $(listed_colours "$dir" absent); do
    if grep -qx -- "$colour" <<< "$seen"; then
      fail "$name: colour $colour can be seen in the PDF"
    fi
  done
  for colour in $(listed_colours "$dir" present); do
    grep -qx -- "$colour" <<< "$seen" || fail "$name: colour $colour is not in the PDF"
  done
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
