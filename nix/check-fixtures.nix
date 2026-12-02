# Runs difftex on every fixture and compiles the result with pdflatex.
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
    touch $out
  ''
