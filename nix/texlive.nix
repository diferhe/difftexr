# A small TeX Live with the packages that the test fixtures use, plus
# latexdiff and latexrevise for comparing results.
{ texliveSmall }:

texliveSmall.withPackages (
  ps: with ps; [
    booktabs
    enumitem
    latexdiff
    listings
    ulem
    xcolor
  ]
)
