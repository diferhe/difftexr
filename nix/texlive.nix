# A small TeX Live with the packages and document classes that the test
# fixtures use, plus latexdiff and latexrevise for comparing results.
{ texliveSmall }:

texliveSmall.withPackages (
  ps: with ps; [
    # Packages
    adjustbox # It needs collectbox, which is listed below.
    biblatex
    booktabs
    cancel
    cleveref
    collectbox
    enumitem
    latexdiff
    listings
    mathtools
    natbib
    physics
    preprint # authblk
    siunitx
    ulem
    xcolor

    # Fonts and packages that the classes below need
    comment
    environ
    fontaxes
    helvetic
    hyperxmp
    ifmtarg
    inconsolata
    libertine
    ncctools
    newtx
    totpages
    xstring
    zref

    # Document classes, for the front matter fixtures
    acmart
    amscls
    elsarticle
    ieeetran
    koma-script
    llncs
    memoir
    revtex
  ]
)
