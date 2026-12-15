# Measures how long difftexr and pdflatex take with each feature of the
# command line (see scripts/bench.sh). Run it with `nix run .#bench`, and
# pass the options of the script after `--`, as in
# `nix run .#bench -- -o bench.md`.
{
  bash,
  gnugrep,
  gnused,
  bench-report,
  callPackage,
  coreutils,
  difftexr,
  gawk,
  git,
  jq,
  lib,
  writeShellApplication,
  commit ? "unknown",
}:

writeShellApplication {
  name = "difftexr-bench";
  runtimeInputs = [
    bash
    gnugrep
    gnused
    coreutils
    difftexr
    gawk
    git
    jq
    (callPackage ./texlive.nix { })
  ];
  text = ''
    export BENCH_COMMIT=''${BENCH_COMMIT:-${commit}}
    export BENCH_INPUTS=${../scripts/bench-inputs.sh}
    export BENCH_LATEXDIFF_SCRIPT=${../scripts/bench-latexdiff.sh}
    export BENCH_LATEXDIFF_VERSION=${
      builtins.replaceStrings [ "\n" ] [ "" ] (builtins.readFile ./latexdiff-version)
    }
    export BENCH_FAST_PACKAGE=${./latexdiff-fast.nix}
    export BENCH_FLAKE_LOCK=${../flake.lock}
    export BENCH_REPORT=${lib.getExe bench-report}
    exec bash ${../scripts/bench.sh} -i ${../tests/graphics-protocol} "$@"
  '';
}
