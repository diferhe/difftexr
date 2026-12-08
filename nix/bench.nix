# Measures how long difftexr and pdflatex take with each feature of the
# command line (see scripts/bench.sh). Run it with `nix run .#bench`, and
# pass the options of the script after `--`, as in
# `nix run .#bench -- -o bench.md`.
{
  bash,
  callPackage,
  coreutils,
  difftexr,
  gawk,
  git,
  writeShellApplication,
  commit ? "unknown",
}:

writeShellApplication {
  name = "difftexr-bench";
  runtimeInputs = [
    bash
    coreutils
    difftexr
    gawk
    git
    (callPackage ./texlive.nix { })
  ];
  text = ''
    export BENCH_COMMIT=''${BENCH_COMMIT:-${commit}}
    exec bash ${../scripts/bench.sh} -i ${../tests/graphics-protocol} "$@"
  '';
}
