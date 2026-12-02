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
        difftex = pkgs.callPackage ./nix/package.nix { };
        default = difftex;
      });

      checks = forAllSystems (
        pkgs:
        let
          difftex = self.packages.${pkgs.stdenv.hostPlatform.system}.difftex;
        in
        {
          inherit difftex;
          fixtures = pkgs.callPackage ./nix/check-fixtures.nix { inherit difftex; };
        }
      );

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.difftex ];
          packages = [
            pkgs.cargo-insta
            pkgs.clippy
            pkgs.nixfmt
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
