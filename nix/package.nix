{
  git,
  lib,
  makeWrapper,
  rustPlatform,
}:

let
  manifest = (lib.importTOML ../Cargo.toml).package;
in
rustPlatform.buildRustPackage {
  pname = manifest.name;
  inherit (manifest) version;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../src
      ../tests
    ];
  };

  cargoLock.lockFile = ../Cargo.lock;

  nativeBuildInputs = [ makeWrapper ];

  # The command-line tests build small git repositories.
  nativeCheckInputs = [ git ];

  # `--git` runs git. A git that the user has on their PATH comes first.
  # Under the name difftexr-texpresso, difftexr works as a drop-in
  # replacement for texpresso in editors.
  postInstall = ''
    wrapProgram $out/bin/difftexr --suffix PATH : ${lib.makeBinPath [ git ]}
    ln -s difftexr $out/bin/difftexr-texpresso
  '';

  meta = {
    inherit (manifest) description;
    homepage = manifest.repository;
    license = lib.licenses.gpl3Plus;
    mainProgram = "difftexr";
  };
}
