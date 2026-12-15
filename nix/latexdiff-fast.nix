# Upstream builds this variant by inlining Algorithm-Diff-Fast.
# It uses Unix diff instead of the Perl implementation of Algorithm::Diff.
{
  lib,
  stdenvNoCC,
  fetchFromGitHub,
  perl,
  diffutils,
  makeWrapper,
}:

stdenvNoCC.mkDerivation {
  pname = "latexdiff-fast";
  version = lib.trim (builtins.readFile ./latexdiff-version);
  src = fetchFromGitHub {
    owner = "ftilmann";
    repo = "latexdiff";
    rev = "57d0ec532c41eb73645804d7f67667336da8bd01";
    hash = "sha256-A2XVsyCfBaUOvqQP3+S/owJLP0fV8hOdDU82mnfH/tc=";
  };
  nativeBuildInputs = [ makeWrapper ];
  buildPhase = ''
    runHook preBuild
    mkdir dist
    make dist/latexdiff-fast
    runHook postBuild
  '';
  installPhase = ''
    runHook preInstall
    install -Dm755 dist/latexdiff-fast "$out/bin/latexdiff-fast"
    patchShebangs "$out/bin/latexdiff-fast"
    wrapProgram "$out/bin/latexdiff-fast" --prefix PATH : ${lib.makeBinPath [ diffutils ]}
    runHook postInstall
  '';
  buildInputs = [ perl ];
  doInstallCheck = true;
  installCheckPhase = ''
    "$out/bin/latexdiff-fast" --version
    "$out/bin/latexdiff-fast" -t UNDERLINE example-draft.tex example-rev.tex > example-fast.tex
    test -s example-fast.tex
  '';
  meta = {
    description = "Upstream latexdiff variant that uses Unix diff";
    homepage = "https://github.com/ftilmann/latexdiff";
    license = lib.licenses.gpl3Plus;
    platforms = lib.platforms.unix;
    mainProgram = "latexdiff-fast";
  };
}
