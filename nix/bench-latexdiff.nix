{
  bash,
  coreutils,
  gnused,
  gawk,
  git,
  jq,
  callPackage,
  difftexr,
  writeShellApplication,
  commit ? "unknown",
}:

writeShellApplication {
  name = "difftexr-bench-latexdiff";
  runtimeInputs = [
    bash
    coreutils
    gnused
    gawk
    git
    jq
    difftexr
    (callPackage ./texlive.nix { })
    (callPackage ./latexdiff-fast.nix { })
  ];
  text = ''
    export BENCH_COMMIT=''${BENCH_COMMIT:-${commit}}
    export BENCH_LATEXDIFF_VERSION=${
      builtins.replaceStrings [ "\n" ] [ "" ] (builtins.readFile ./latexdiff-version)
    }
    export BENCH_FAST_PACKAGE=${./latexdiff-fast.nix}
    export BENCH_FLAKE_LOCK=${../flake.lock}
    export BENCH_INPUTS=${../scripts/bench-inputs.sh}
    export BENCH_IMAGES=${../tests/graphics-protocol}
    exec bash ${../scripts/bench-latexdiff.sh} "$@"
  '';
}
