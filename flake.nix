{
  description = "Fast, structure-aware diff for LaTeX documents";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];

      # Calls `f` with the package set of each supported system.
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAllSystems (pkgs: rec {
        difftexr = pkgs.callPackage ./nix/package.nix { };
        default = difftexr;
      });

      checks = forAllSystems (
        pkgs:
        let
          difftexr = self.packages.${pkgs.stdenv.hostPlatform.system}.difftexr;
        in
        {
          inherit difftexr;
          fixtures = pkgs.callPackage ./nix/check-fixtures.nix { inherit difftexr; };
        }
      );

      # `nix run .#bench` measures how long difftexr and pdflatex take with
      # each feature (see scripts/bench.sh).
      apps = forAllSystems (pkgs: {
        bench = {
          type = "app";
          program = pkgs.lib.getExe (
            pkgs.callPackage ./nix/bench.nix {
              difftexr = self.packages.${pkgs.stdenv.hostPlatform.system}.difftexr;
              commit = self.shortRev or self.dirtyShortRev or "unknown";
            }
          );
        };
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.difftexr ];
          packages = [
            pkgs.cargo-insta
            pkgs.clippy
            # epstopdf and xdvipdfmx convert EPS images with Ghostscript.
            pkgs.ghostscript
            pkgs.nixfmt
            pkgs.poppler-utils
            pkgs.rust-analyzer
            pkgs.rustfmt
            pkgs.tectonic
            (pkgs.callPackage ./nix/texlive.nix { })
          ];
        };
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt);
    };
}
