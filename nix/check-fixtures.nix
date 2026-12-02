# Runs difftex on every fixture and compiles the result with pdflatex, then
# checks that SyncTeX leads from the result back to the original files.
{
  callPackage,
  difftex,
  runCommand,
}:

let
  texlive = callPackage ./texlive.nix { };
in
runCommand "difftex-check-fixtures"
  {
    nativeBuildInputs = [
      difftex
      texlive
    ];
  }
  ''
    export HOME=$TMPDIR
    bash ${../scripts/check-fixtures.sh} ${../tests/fixtures}
    bash ${../scripts/check-synctex.sh}
    touch $out
  ''
