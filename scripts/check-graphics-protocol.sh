#!/usr/bin/env bash
# Checks the TeX side of figure markup before difftexr writes any of it.
#
# Each case below is an old body, a new body, and the output that difftexr
# is going to write for them, by hand. For each case, in both styles and
# with both kinds of math markup, the script checks that:
#
#   1. the old and the new version compile, each with its own image,
#   2. the output compiles with the preamble extension and the graphics
#      macros from the file given as the first argument,
#   3. latexrevise turns the output back into the new and the old version
#      (compared as in check-fixtures.sh), and both of those compile.
#
# It also checks that the frame leaves the size of an image unchanged, and,
# by rendering one page, that the frame can be seen and lies on the edge of
# the image.
#
# Arguments: the graphics macros (default src/graphics.tex) and a directory
# with old.png and new.png (default tests/graphics-protocol). Needs
# pdflatex, latexrevise, pdftoppm and perl on the PATH, and difftexr as for
# check-fixtures.sh, for the rest of the preamble extension.

set -euo pipefail

# A missing tool must stop the checks: without perl, for example, every
# comparison would compare two empty texts and pass.
for tool in latexrevise pdflatex pdftoppm perl; do
  command -v "$tool" > /dev/null || { echo "check-graphics-protocol.sh needs $tool on the PATH" >&2; exit 1; }
done

macros=$(realpath "${1:-src/graphics.tex}")
images=$(realpath "${2:-tests/graphics-protocol}")
difftexr=$(realpath "$(command -v "${DIFFTEXR:-difftexr}")")
scripts=$(dirname "$(realpath "${BASH_SOURCE[0]}")")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
failures=0

# shellcheck source=scripts/tex-common.sh
source "$scripts/tex-common.sh"

fail() {
  echo "FAIL $1"
  failures=$((failures + 1))
}

# Prints the preamble extension that difftexr writes for style $1 and math
# markup $2, with the graphics macros added before its last line, which is
# where difftexr is going to put them.
extension() {
  local dir="$work/extension-$1-$2"
  mkdir -p "$dir"
  printf '\\documentclass{article}\n\\begin{document}\nA\n\\end{document}\n' > "$dir/old.tex"
  printf '\\documentclass{article}\n\\begin{document}\nB\n\\end{document}\n' > "$dir/new.tex"
  "$difftexr" --style "$1" --math-markup "$2" "$dir/old.tex" "$dir/new.tex" \
    | sed -n '/^%DIF PREAMBLE EXTENSION ADDED BY LATEXDIFF$/,/^%DIF END PREAMBLE EXTENSION/p' \
    | sed '$d'
  cat "$macros"
  echo '%DIF END PREAMBLE EXTENSION ADDED BY LATEXDIFF'
}

# Writes a document with preamble $2 and body $3 to file $1. With $4 set to
# a preamble extension, the extension goes at the end of the preamble, or at
# its start if $5 is "first".
document() {
  {
    echo '\documentclass{article}'
    if [[ ${5:-} == first ]]; then printf '%s\n' "$4"; fi
    printf '%s\n' "$2"
    if [[ -n ${4:-} && ${5:-} != first ]]; then printf '%s\n' "$4"; fi
    echo '\begin{document}'
    printf '%s\n' "$3"
    echo '\end{document}'
  } > "$1"
}

cases=()

# Defines case $1 with preamble $2, old body $3, new body $4 and output body
# $5. With $6 set to "first", the extension comes before the preamble, as
# when a package loads graphicx after it.
define() {
  local dir="$work/$1"
  mkdir -p "$dir/old" "$dir/new"
  cp "$images/old.png" "$dir/old/fig.png"
  cp "$images/new.png" "$dir/new/fig.png"
  # The old image, where difftexr copies it for --graphics-markup both.
  mkdir -p "$dir/new/difftexr-graphics"
  cp "$images/old.png" "$dir/new/difftexr-graphics/old.png"
  printf '%s' "$2" > "$dir/preamble"
  document "$dir/old/main.tex" "$2" "$3"
  document "$dir/new/main.tex" "$2" "$4"
  printf '%s' "$5" > "$dir/output-body"
  printf '%s' "${6:-}" > "$dir/placement"
  cases+=("$1")
}

graphicx='\usepackage{graphicx}'

# In these cases an image changes while its line stays the same. Text,
# punctuation, a comment or a paragraph break follows it.
define inline-text "$graphicx" \
  'Before \includegraphics[width=3cm]{fig} after.' \
  'Before \includegraphics[width=3cm]{fig} after.' \
  'Before \DIFdelbegin %DIFDELCMD < \includegraphics[width=3cm]{fig} %%%
\DIFdelend \DIFaddbegin %
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[width=3cm]{fig}}\DIFaddFL{ }\DIFaddend %
after.'

define inline-punctuation "$graphicx" \
  'Before \includegraphics[width=3cm]{fig}.' \
  'Before \includegraphics[width=3cm]{fig}.' \
  'Before \DIFdelbegin %DIFDELCMD < \includegraphics[width=3cm]{fig}%%%
\DIFdelend \DIFaddbegin %
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[width=3cm]{fig}}\DIFaddend %
.'

define inline-comment "$graphicx" \
  'Before \includegraphics[width=3cm]{fig} % note
after.' \
  'Before \includegraphics[width=3cm]{fig} % note
after.' \
  'Before \DIFdelbegin %DIFDELCMD < \includegraphics[width=3cm]{fig} %%%
\DIFdelend \DIFaddbegin %
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[width=3cm]{fig}}\DIFaddFL{ }\DIFaddend % note
after.'

define inline-paragraph "$graphicx" \
  'Before \includegraphics[width=3cm]{fig}

Next.' \
  'Before \includegraphics[width=3cm]{fig}

Next.' \
  'Before \DIFdelbegin %DIFDELCMD < \includegraphics[width=3cm]{fig}%%%
\DIFdelend \DIFaddbegin %
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[width=3cm]{fig}}\DIFaddend %

Next.'

# The same happens inside a figure, where the markers are the FL variants.
define figure "$graphicx" \
  '\begin{figure}[h]
\centering
\includegraphics[width=3cm]{fig}
\caption{A figure.}
\end{figure}' \
  '\begin{figure}[h]
\centering
\includegraphics[width=3cm]{fig}
\caption{A figure.}
\end{figure}' \
  '\begin{figure}[h]
\centering
\DIFdelbeginFL %DIFDELCMD < \includegraphics[width=3cm]{fig}
%DIFDELCMD < %%%
\DIFdelendFL \DIFaddbeginFL %
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[width=3cm]{fig}}\DIFaddFL{
}\DIFaddendFL \caption{A figure.}
\end{figure}'

# In these cases images are added inside a region that is already open: in
# an added paragraph, in a float, and two next to each other, one of them
# with options over two lines.
define added-paragraph "$graphicx" \
  'One.' \
  'One.

Text with \includegraphics[width=1cm]{fig} inline.' \
  'One.\DIFaddbegin 

\DIFadd{Text with }%
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[width=1cm]{fig}} \DIFadd{inline.}\DIFaddend '

define added-float "$graphicx" \
  '\begin{figure}[h]
\centering
\caption{Cap.}
\end{figure}' \
  '\begin{figure}[h]
\centering
\includegraphics[width=1cm]{fig}
\caption{Cap.}
\end{figure}' \
  '\begin{figure}[h]
\centering
\DIFaddbeginFL %
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[width=1cm]{fig}}
\DIFaddendFL \caption{Cap.}
\end{figure}'

define added-adjacent "$graphicx" \
  'One.' \
  'One.
\includegraphics[width=1cm]{fig}\includegraphics[width=1cm,
  angle=10]{fig} two.' \
  'One.\DIFaddbegin 
%
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[width=1cm]{fig}}%
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[width=1cm,
  angle=10]{fig}} \DIFadd{two.}\DIFaddend '

# In these cases a changed image stands in a place with rules of its own.
define caption "$graphicx" \
  '\listoffigures
\begin{figure}[h]
\caption{See \includegraphics[height=1em]{fig} here.}
\end{figure}' \
  '\listoffigures
\begin{figure}[h]
\caption{See \includegraphics[height=1em]{fig} here.}
\end{figure}' \
  '\listoffigures
\begin{figure}[h]
\caption{See \DIFdelbeginFL %DIFDELCMD < \includegraphics[height=1em]{fig} %%%
\DIFdelendFL \DIFaddbeginFL %
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[height=1em]{fig}}\DIFaddFL{ }\DIFaddendFL %
here.}
\end{figure}'

define section-hyperref "$graphicx
\usepackage{hyperref}" \
  '\tableofcontents
\section{Title \includegraphics[height=1em]{fig} end}' \
  '\tableofcontents
\section{Title \includegraphics[height=1em]{fig} end}' \
  '\tableofcontents
\section{Title \DIFdelbegin %DIFDELCMD < \includegraphics[height=1em]{fig} %%%
\DIFdelend \DIFaddbegin %
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[height=1em]{fig}}\DIFaddFL{ }\DIFaddend %
end}'

define table-cell "$graphicx" \
  '\begin{tabular}{lp{2cm}}
a & \includegraphics[height=1em]{fig} \\
b & c \\
\end{tabular}' \
  '\begin{tabular}{lp{2cm}}
a & \includegraphics[height=1em]{fig} \\
b & c \\
\end{tabular}' \
  '\begin{tabular}{lp{2cm}}
a & \DIFdelbegin %DIFDELCMD < \includegraphics[height=1em]{fig} %%%
\DIFdelend \DIFaddbegin %
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[height=1em]{fig}}\DIFaddFL{ }\DIFaddend %
\\
b & c \\
\end{tabular}'

define tikz-node "$graphicx
\usepackage{tikz}" \
  '\tikz \node[draw] {\includegraphics[width=1cm]{fig}};' \
  '\tikz \node[draw] {\includegraphics[width=1cm]{fig}};' \
  '\tikz \node[draw] {\DIFdelbegin %DIFDELCMD < \includegraphics[width=1cm]{fig}%%%
\DIFdelend \DIFaddbegin %
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[width=1cm]{fig}}\DIFaddend %
};'

define subfloat "$graphicx
\usepackage{subfig}" \
  '\begin{figure}[h]
\subfloat[Part]{\includegraphics[width=2cm]{fig}}
\end{figure}' \
  '\begin{figure}[h]
\subfloat[Part]{\includegraphics[width=2cm]{fig}}
\end{figure}' \
  '\begin{figure}[h]
\subfloat[Part]{\DIFdelbeginFL %DIFDELCMD < \includegraphics[width=2cm]{fig}%%%
\DIFdelendFL \DIFaddbeginFL %
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[width=2cm]{fig}}\DIFaddendFL %
}
\end{figure}'

define adjustbox "$graphicx
\usepackage[export]{adjustbox}" \
  'A \includegraphics[max width=2cm,valign=c]{fig} B' \
  'A \includegraphics[max width=2cm,valign=c]{fig} B' \
  'A \DIFdelbegin %DIFDELCMD < \includegraphics[max width=2cm,valign=c]{fig} %%%
\DIFdelend \DIFaddbegin %
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[max width=2cm,valign=c]{fig}}\DIFaddFL{ }\DIFaddend %
B'

define graphicx-after "$graphicx" \
  'A \includegraphics[width=1cm]{fig} B' \
  'A \includegraphics[width=1cm]{fig} B' \
  'A \DIFdelbegin %DIFDELCMD < \includegraphics[width=1cm]{fig} %%%
\DIFdelend \DIFaddbegin %
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[width=1cm]{fig}}\DIFaddFL{ }\DIFaddend %
B' first

# Here the document defines its own \DIFaddFL without protection, as
# latexdiff's styles do. The extension keeps that definition.
define own-difaddfl "$graphicx
\usepackage{xcolor}
\newcommand\DIFaddFL[1]{{\color{blue}#1}}" \
  '\listoffigures
\tableofcontents
\section{Title \includegraphics[height=1em]{fig} end}
\begin{figure}[h]
\caption{See \includegraphics[height=1em]{fig} here.}
\end{figure}' \
  '\listoffigures
\tableofcontents
\section{Title \includegraphics[height=1em]{fig} end}
\begin{figure}[h]
\caption{See \includegraphics[height=1em]{fig} here.}
\end{figure}' \
  '\listoffigures
\tableofcontents
\section{Title \DIFdelbegin %DIFDELCMD < \includegraphics[height=1em]{fig} %%%
\DIFdelend \DIFaddbegin %
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[height=1em]{fig}}\DIFaddFL{ }\DIFaddend %
end}
\begin{figure}[h]
\caption{See \DIFdelbeginFL %DIFDELCMD < \includegraphics[height=1em]{fig} %%%
\DIFdelendFL \DIFaddbeginFL %
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[height=1em]{fig}}\DIFaddFL{ }\DIFaddendFL %
here.}
\end{figure}'

# In these cases the old image is shown next to the new one, as with
# --graphics-markup both.
define both-inline "$graphicx" \
  'Before \includegraphics[width=3cm]{fig} after.' \
  'Before \includegraphics[width=3cm]{fig} after.' \
  'Before \DIFdelbegin %DIFDELCMD < \includegraphics[width=3cm]{fig} %%%
\DIFdelend \DIFaddbegin %
\DIFgraphicsboth{\DIFgraphicsold{difftexr-graphics/old.png}}%DIFAUXCMD
\DIFaddFL{\includegraphics[width=3cm]{fig}}\DIFaddFL{ }\DIFaddend after.'

define both-figure "$graphicx" \
  '\begin{figure}[h]
\centering
\includegraphics[width=\linewidth]{fig}
\caption{A wide figure.}
\end{figure}' \
  '\begin{figure}[h]
\centering
\includegraphics[width=\linewidth]{fig}
\caption{A wide figure.}
\end{figure}' \
  '\begin{figure}[h]
\centering
\DIFdelbeginFL %DIFDELCMD < \includegraphics[width=\linewidth]{fig}
%DIFDELCMD < %%%
\DIFdelendFL \DIFaddbeginFL %
\DIFgraphicsboth{\DIFgraphicsold{difftexr-graphics/old.png}}%DIFAUXCMD
\DIFaddFL{\includegraphics[width=\linewidth]{fig}}\DIFaddFL{
}\DIFaddendFL \caption{A wide figure.}
\end{figure}'

define both-caption "$graphicx
\usepackage{hyperref}" \
  '\listoffigures
\begin{figure}[h]
\caption{See \includegraphics[height=1em]{fig} here.}
\end{figure}' \
  '\listoffigures
\begin{figure}[h]
\caption{See \includegraphics[height=1em]{fig} here.}
\end{figure}' \
  '\listoffigures
\begin{figure}[h]
\caption{See \DIFdelbeginFL %DIFDELCMD < \includegraphics[height=1em]{fig} %%%
\DIFdelendFL \DIFaddbeginFL %
\DIFgraphicsboth{\DIFgraphicsold{difftexr-graphics/old.png}}%DIFAUXCMD
\DIFaddFL{\includegraphics[height=1em]{fig}}\DIFaddFL{ }\DIFaddendFL here.}
\end{figure}'

define both-table-cell "$graphicx" \
  '\begin{tabular}{ll}
a & \includegraphics[height=1em]{fig} \\
\end{tabular}' \
  '\begin{tabular}{ll}
a & \includegraphics[height=1em]{fig} \\
\end{tabular}' \
  '\begin{tabular}{ll}
a & \DIFdelbegin %DIFDELCMD < \includegraphics[height=1em]{fig} %%%
\DIFdelend \DIFaddbegin %
\DIFgraphicsboth{\DIFgraphicsold{difftexr-graphics/old.png}}%DIFAUXCMD
\DIFaddFL{\includegraphics[height=1em]{fig}}\DIFaddFL{ }\DIFaddend \\
\end{tabular}'

define both-rotated "$graphicx" \
  'Before \includegraphics[width=2cm,angle=-90]{fig} after.' \
  'Before \includegraphics[width=2cm,angle=-90]{fig} after.' \
  'Before \DIFdelbegin %DIFDELCMD < \includegraphics[width=2cm,angle=-90]{fig} %%%
\DIFdelend \DIFaddbegin %
\DIFgraphicsboth{\DIFgraphicsold[angle=-90]{difftexr-graphics/old.png}}%DIFAUXCMD
\DIFaddFL{\includegraphics[width=2cm,angle=-90]{fig}}\DIFaddFL{ }\DIFaddend after.'

define both-pcolumn "$graphicx" \
  '\begin{tabular}{lp{2cm}}
a & \includegraphics[width=\linewidth]{fig}
\end{tabular}' \
  '\begin{tabular}{lp{2cm}}
a & \includegraphics[width=\linewidth]{fig}
\end{tabular}' \
  '\begin{tabular}{lp{2cm}}
a & \DIFdelbegin %DIFDELCMD < \includegraphics[width=\linewidth]{fig}
%DIFDELCMD < %%%
\DIFdelend \DIFaddbegin %
\DIFgraphicsboth{\DIFgraphicsold{difftexr-graphics/old.png}}%DIFAUXCMD
\DIFaddFL{\includegraphics[width=\linewidth]{fig}}\DIFaddFL{
}\DIFaddend \end{tabular}'

define both-section "$graphicx
\usepackage{hyperref}" \
  '\tableofcontents
\section{Title \includegraphics[height=1em]{fig} end}' \
  '\tableofcontents
\section{Title \includegraphics[height=1em]{fig} end}' \
  '\tableofcontents
\section{Title \DIFdelbegin %DIFDELCMD < \includegraphics[height=1em]{fig} %%%
\DIFdelend \DIFaddbegin %
\DIFgraphicsboth{\DIFgraphicsold{difftexr-graphics/old.png}}%DIFAUXCMD
\DIFaddFL{\includegraphics[height=1em]{fig}}\DIFaddFL{ }\DIFaddend end}'

# This image is too small for a frame.
define tiny "$graphicx" \
  'A \includegraphics[width=1pt,height=1pt]{fig} B' \
  'A \includegraphics[width=1pt,height=1pt]{fig} B' \
  'A \DIFdelbegin %DIFDELCMD < \includegraphics[width=1pt,height=1pt]{fig} %%%
\DIFdelend \DIFaddbegin %
\DIFgraphicsnext%DIFAUXCMD
\DIFaddFL{\includegraphics[width=1pt,height=1pt]{fig}}\DIFaddFL{ }\DIFaddend %
B'

# Runs all checks on case $1.
check() {
  local name=$1 dir="$work/$1" preamble placement style math out ext
  preamble=$(cat "$dir/preamble")
  placement=$(cat "$dir/placement")
  compile "$dir/old/main.tex" || fail "$name: the old version does not compile"
  compile "$dir/new/main.tex" || fail "$name: the new version does not compile"
  for math in whole fine; do
    for style in underline cfont; do
      out="$dir/new/diff-$style-$math.tex"
      ext=$(cat "$work/extension-$style-$math.tex")
      document "$out" "$preamble" "$(cat "$dir/output-body")" "$ext" "$placement"
      compile "$out" || fail "$name: output in $style style, $math math, does not compile"
      check_revisions "$name ($style style, $math math)" "$dir/old/main.tex" \
        "$dir/new/main.tex" "$out" true whole
    done
  done
}

# Checks that the frame does not change the size of an image, for each
# style, with several kinds of image. Each one that keeps its size writes
# a line to the log, and the script counts them.
check_size() {
  local style dir="$work/size" images_body option
  local -a options=('width=3cm' 'scale=2' 'width=2cm,angle=30'
    'width=2cm,trim=2 2 4 4,clip' 'width=\linewidth' 'width=2cm,height=1cm')
  mkdir -p "$dir"
  cp "$images/new.png" "$dir/fig.png"
  images_body='\newsavebox\bare\newsavebox\framed'
  for option in "${options[@]}"; do
    images_body+="
\\sbox\\bare{\\includegraphics[$option]{fig}}
\\sbox\\framed{\\DIFgraphicsnew{\\includegraphics[$option]{fig}}}
\\ifdim\\wd\\bare=\\wd\\framed \\ifdim\\ht\\bare=\\ht\\framed \\ifdim\\dp\\bare=\\dp\\framed
  \\typeout{DIFSIZE same}\\fi\\fi\\fi"
  done
  images_body+='
\sbox\bare{\includegraphics*[width=2cm]{fig}}
\sbox\framed{\DIFgraphicsnew{\includegraphics*[width=2cm]{fig}}}
\ifdim\wd\bare=\wd\framed \ifdim\ht\bare=\ht\framed \ifdim\dp\bare=\dp\framed
  \typeout{DIFSIZE same}\fi\fi\fi'
  for style in underline cfont; do
    document "$dir/size-$style.tex" "$graphicx" "$images_body" \
      "$(cat "$work/extension-$style-whole.tex")"
    if ! compile "$dir/size-$style.tex"; then
      fail "size ($style style): does not compile"
      continue
    fi
    local same
    same=$(grep -c '^DIFSIZE same' "$dir/size-$style.log" || true)
    ((same == ${#options[@]} + 1)) \
      || fail "size ($style style): the frame changes the size of $((${#options[@]} + 1 - same)) image(s)"
  done
}

# Checks the limit for a frame: boxes with a width or a total height of 2pt
# or less get none, and a box just above it gets one.
check_guards() {
  local style dir="$work/guards" small big
  mkdir -p "$dir"
  small='\DIFgraphicsnew{\rule{0pt}{0pt}} \DIFgraphicsnew{\rule{1pt}{1cm}}
\DIFgraphicsnew{\rule{2pt}{1cm}} \DIFgraphicsnew{\rule{1cm}{2pt}}
\DIFgraphicsnew{\rule[-1pt]{1cm}{1pt}}'
  big='\DIFgraphicsnew{\rule{2.01pt}{1cm}}'
  for style in underline cfont; do
    document "$dir/small-$style.tex" '\pagestyle{empty}' "$small" \
      "$(cat "$work/extension-$style-whole.tex")"
    document "$dir/big-$style.tex" '\pagestyle{empty}' "$big" \
      "$(cat "$work/extension-$style-whole.tex")"
    if ! compile "$dir/small-$style.tex" || ! compile "$dir/big-$style.tex"; then
      fail "guards ($style style): do not compile"
      continue
    fi
    pdftoppm -r 150 -singlefile "$dir/small-$style.pdf" "$dir/small-$style"
    pdftoppm -r 150 -singlefile "$dir/big-$style.pdf" "$dir/big-$style"
    local small_blue big_blue
    if ! small_blue=$(perl "$scripts/check-frame.pl" --count-blue "$dir/small-$style.ppm") \
      || ! big_blue=$(perl "$scripts/check-frame.pl" --count-blue "$dir/big-$style.ppm") \
      || [[ ! $small_blue =~ ^[0-9]+$ || ! $big_blue =~ ^[0-9]+$ ]]; then
      fail "guards ($style style): the pages cannot be read"
      continue
    fi
    ((small_blue == 0)) || fail "guards ($style style): a box of 2pt or less has a frame"
    ((big_blue > 0)) || fail "guards ($style style): a box just over 2pt has no frame"
  done
}

# Renders the output of the inline-text case and checks that the blue frame
# runs along every edge of the grey image, no further out, and that the
# image is where it is in the new version.
check_frame() {
  local style dir="$work/inline-text/new"
  pdftoppm -r 150 -singlefile "$dir/main.pdf" "$dir/bare"
  for style in underline cfont; do
    pdftoppm -r 150 -singlefile "$dir/diff-$style-whole.pdf" "$dir/framed-$style"
    perl "$scripts/check-frame.pl" "$dir/bare.ppm" "$dir/framed-$style.ppm" \
      || fail "frame ($style style): not visible on the edge of the image"
  done
}

# Renders the output of the both-inline case and checks that it shows the
# old image in red and the new one in blue.
check_both() {
  local style dir="$work/both-inline/new" red blue
  for style in underline cfont; do
    pdftoppm -r 150 -singlefile "$dir/diff-$style-whole.pdf" "$dir/both-$style"
    if ! red=$(perl "$scripts/check-frame.pl" --count-red "$dir/both-$style.ppm") \
      || ! blue=$(perl "$scripts/check-frame.pl" --count-blue "$dir/both-$style.ppm") \
      || [[ ! $red =~ ^[0-9]+$ || ! $blue =~ ^[0-9]+$ ]]; then
      fail "both ($style style): the page cannot be read"
      continue
    fi
    ((red > 100)) || fail "both ($style style): the old image is not crossed out in red"
    ((blue > 100)) || fail "both ($style style): the new image has no blue frame"
  done
}

for math in whole fine; do
  for style in underline cfont; do
    extension "$style" "$math" > "$work/extension-$style-$math.tex"
  done
done

max_jobs=${JOBS:-${NIX_BUILD_CORES:-0}}
((max_jobs > 0)) || max_jobs=$(nproc)
for name in "${cases[@]}"; do
  while (($(jobs -rp | wc -l) >= max_jobs)); do
    wait -n || true
  done
  (
    failures=0
    check "$name" > "$work/$name.log" 2>&1
    echo "$failures" > "$work/$name.failures"
  ) &
done
wait
for name in "${cases[@]}"; do
  cat "$work/$name.log"
  if [[ -f "$work/$name.failures" ]]; then
    failures=$((failures + $(cat "$work/$name.failures")))
  else
    echo "FAIL $name: the checks stopped early"
    failures=$((failures + 1))
  fi
done
check_size
check_guards
check_frame
check_both

if ((failures > 0)); then
  echo "$failures check(s) failed"
  exit 1
fi
echo "graphics protocol passed (${#cases[@]} cases)"
