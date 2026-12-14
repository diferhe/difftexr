#!/usr/bin/env bash
# Both benchmarks use these documents, cases and comparison commands.
# Callers set work, paragraphs and images before generating the documents.
# shellcheck disable=SC2034,SC2154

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
    printf '%s\n' "Paragraph $i starts with ordinary words, and this $word sentence refers to Section~\\ref{sec:results} before it ends."
    if ((i % 5 == 0)); then
      printf '%s\n' "\\begin{equation} x_{$i} = a + $term \\end{equation}"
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


# The suite changes when the generator, cases or image contents change.
# File names from the Nix store are excluded so local and CI keys agree.
bench_suite() {
  { printf '%s\n' "$paragraphs"; cat "${BENCH_INPUTS:-$here/bench-inputs.sh}" "$images/old.png" "$images/new.png"; } |
    sha256sum | cut -c1-16
}

# Both benchmarks compare the same working tree with its last commit.
prepare_documents() {
  write_version old
  write_version new
  mkdir -p "$work/repo"
  cp "$work/old/"* "$work/repo/"
  git -C "$work/repo" init -q
  git -C "$work/repo" add -A
  git -C "$work/repo" -c user.name=bench -c user.email=bench@localhost commit -qm old
  cp "$work/new/"* "$work/repo/"
}
