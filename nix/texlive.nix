# A small TeX Live with the packages that the test fixtures use, plus
# latexdiff and latexrevise for comparing results.
{ texliveSmall }:

texliveSmall.withPackages (
  ps: with ps; [
    biblatex
    booktabs
    cancel
    cleveref
    enumitem
    latexdiff
    listings
    mathtools
    natbib
    physics
    siunitx
    ulem
    xcolor
  ]
)
