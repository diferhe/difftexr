# Turns the results of the benchmark into the job summary, the comment for a
# pull request, the page and the history of the Pages site (see
# scripts/bench-report.sh). It needs only jq, so CI can render the page
# without building difftexr or TeX Live.
{
  bash,
  coreutils,
  gnused,
  jq,
  writeShellApplication,
}:

writeShellApplication {
  name = "difftexr-bench-report";
  runtimeInputs = [
    bash
    coreutils
    gnused
    jq
  ];
  text = ''
    export BENCH_TEMPLATE=${../scripts/bench-report.html}
    exec bash ${../scripts/bench-report.sh} "$@"
  '';
}
