{
  description = "Leansail: a Rust host and Lean backend for the Lean language server";

  inputs = {
    leankeel = {
      url = "github:conao3/rust-leankeel";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.leanfran.follows = "leanfran";
    };
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    flake-parts.url = "github:hercules-ci/flake-parts";
    treefmt-nix.url = "github:numtide/treefmt-nix";
    leanfran.url = "github:conao3/lean-leanfran";
    leanfran.inputs.nixpkgs.follows = "nixpkgs";
    touchstone.url = "github:conao3/rust-lsp-touchstone";
    touchstone.inputs.nixpkgs.follows = "nixpkgs";
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    inputs:
    inputs.flake-parts.lib.mkFlake { inherit inputs; } {
      imports = [ inputs.treefmt-nix.flakeModule ];
      systems = [
        "x86_64-linux"
        "aarch64-darwin"
      ];
      perSystem =
        { pkgs, system, ... }:
        let
          inherit ((pkgs.lib.importTOML ./Cargo.toml).package) version;
          backend = pkgs.stdenv.mkDerivation {
            pname = "leansail-backend";
            inherit version;
            src = pkgs.lib.fileset.toSource {
              root = ./native;
              fileset = pkgs.lib.fileset.unions [
                (pkgs.lib.fileset.fileFilter (file: file.hasExt "lean") ./native)
                ./native/lakefile.toml
                ./native/lake-manifest.json
                ./native/lean-toolchain
              ];
            };
            nativeBuildInputs = [ pkgs.lean4 ];
            buildPhase = ''
              lake build
            '';
            installPhase = ''
              install -Dm755 .lake/build/bin/leansail-backend $out/bin/leansail-backend
              mkdir -p $out/src
              ln -s ${pkgs.lean4}/src/lean $out/src/lean
            '';
          };
          craneLib = inputs.crane.mkLib pkgs;
          hostArgs = {
            pname = "leansail";
            inherit version;
            src = pkgs.lib.fileset.toSource {
              root = ./.;
              fileset = pkgs.lib.fileset.unions [
                ./Cargo.toml
                ./Cargo.lock
                ./build.rs
                ./leanfran.manifest.json
                ./.leanfran/rust/cache
                ./src
              ];
            };
            strictDeps = true;
          };
          host = craneLib.buildPackage (
            hostArgs
            // {
              cargoArtifacts = craneLib.buildDepsOnly hostArgs;
              nativeBuildInputs = [ pkgs.makeWrapper ];
              postInstall = ''
                wrapProgram $out/bin/leansail \
                  --set LEANSAIL_BACKEND ${backend}/bin/leansail-backend \
                  --set LEAN_SYSROOT ${pkgs.lean4}
              '';
              meta = {
                mainProgram = "leansail";
                license = pkgs.lib.licenses.asl20;
                platforms = pkgs.lib.platforms.unix;
              };
            }
          );
        in
        {
          packages.default = host;
          packages.backend = backend;
          devShells.default = pkgs.mkShell {
            packages = [
              (inputs.leankeel.packages.${system}.default.overrideAttrs { doCheck = false; })
              pkgs.cargo
              pkgs.rustc
              pkgs.rustfmt
              pkgs.clippy
              pkgs.gcc
              pkgs.lean4
              pkgs.gnumake
              (pkgs.python3.withPackages (python: [ python.matplotlib ]))
              pkgs.ruff
              pkgs.emacs-nox
              pkgs.neovim
              inputs.leanfran.packages.${system}.leanfran
              (inputs.leanfran.packages.${system}.cargo-leanfran.overrideAttrs { doCheck = false; })
              (inputs.touchstone.packages.${system}.default.overrideAttrs { doCheck = false; })
            ]
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.procps ];
            LEANFRAN_CLI = "${inputs.leanfran.packages.${system}.leanfran}/bin/leanfran";
            LEAN_SYSROOT = "${pkgs.lean4}";
          };
          treefmt.programs.nixfmt.enable = true;
          treefmt.programs.rustfmt.enable = true;
          treefmt.programs.stylua.enable = true;
        };
    };
}
