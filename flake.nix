{
  description = "A marginal gloss for reading: zero-config English-Chinese lookup and translation";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  };

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forEachSystem = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      sources = builtins.fromJSON (builtins.readFile ./nix/sources.json);
      cpuiOutputHashes = {
        "cpui-0.4.3" = "sha256-DYmKu5luDCa6SJ2aPNStrY68skG7UdfMwsvJURrTaac=";
      };
    in
    {
      packages = forEachSystem (
        pkgs:
        let
          system = pkgs.stdenv.hostPlatform.system;
          platformSrc = sources.platforms.${system} or { hash = ""; };
          hasPrebuilt = (platformSrc.hash or "") != "";
          fromSource = pkgs.callPackage ./nix/package-source.nix {
            outputHashes = cpuiOutputHashes;
          };
          prebuilt = pkgs.callPackage ./nix/package-prebuilt.nix { };
        in
        {
          from-source = fromSource;
          default = if hasPrebuilt then prebuilt else fromSource;
        }
        // pkgs.lib.optionalAttrs hasPrebuilt {
          inherit prebuilt;
        }
      );

      devShells = forEachSystem (
        pkgs:
        let
          runtimeLibs = [
            pkgs.wayland
            pkgs.libxkbcommon
            pkgs.fontconfig.lib
          ];
        in
        {
          default = pkgs.mkShell {
            packages = [
              pkgs.rustc
              pkgs.cargo
              pkgs.rustfmt
              pkgs.clippy
              pkgs.wl-clipboard
            ];

            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;

            shellHook = ''
              if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
                git config --local core.hooksPath .githooks
              fi
            '';
          };
        }
      );

      checks = forEachSystem (pkgs: {
        from-source = self.packages.${pkgs.stdenv.hostPlatform.system}.from-source;
      });

      overlays.default = final: prev: {
        glossa = self.packages.${prev.stdenv.hostPlatform.system}.default;
      };

      homeManagerModules.default = import ./nix/hm-module.nix self;
    };
}
