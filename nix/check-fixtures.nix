# Runs difftexr on every fixture and compiles the result with pdflatex,
# checks the TeX commands that frame changed images, and checks that SyncTeX
# leads from the result back to the original files. Ghostscript converts the
# EPS images of the fixtures.
{
  callPackage,
  difftexr,
  ghostscript,
  perl,
  poppler-utils,
  runCommand,
}:

let
  texlive = callPackage ./texlive.nix { };
in
runCommand "difftexr-check-fixtures"
  {
    nativeBuildInputs = [
      difftexr
      ghostscript
      perl
      poppler-utils
      texlive
    ];
  }
  ''
    export HOME=$TMPDIR
    bash ${../scripts}/check-fixtures.sh ${../tests/fixtures}
    bash ${../scripts}/check-graphics-protocol.sh ${../src/graphics.tex} ${../tests/graphics-protocol}
    bash ${../scripts}/check-synctex.sh
    touch $out
  ''
