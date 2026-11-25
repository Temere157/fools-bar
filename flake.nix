{
  description = "fools-bar";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-parts = {
      url = "github:hercules-ci/flake-parts";
      inputs.nixpkgs-lib.follows = "nixpkgs";
    };
    make-shell.url = "github:nicknovitski/make-shell";
    crane.url = "github:ipetkov/crane";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    treefmt-nix = {
      url = "github:numtide/treefmt-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    advisory-db = {
      url = "github:rustsec/advisory-db";
      flake = false;
    };
  };

  outputs =
    inputs:
    inputs.flake-parts.lib.mkFlake { inherit inputs; } {
      systems = [ "x86_64-linux" ];

      imports = [
        inputs.make-shell.flakeModules.default
        inputs.treefmt-nix.flakeModule
      ];

      perSystem =
        {
          config,
          pkgs,
          lib,
          system,
          ...
        }:
        let
          toolchain = pkgs.rust-bin.selectLatestNightlyWith (
            toolchain:
            toolchain.default.override {
              extensions = [
                "rust-src"
                "rust-analyzer"
              ];
            }
          );

          craneLib = (inputs.crane.mkLib pkgs).overrideToolchain (_: toolchain);

          src = lib.fileset.toSource {
            root = ./.;
            fileset = lib.fileset.unions [
              (craneLib.fileset.commonCargoSources ./.)
              ./deny.toml
            ];
          };

          commonArgs = {
            inherit src;
            pname = "fools-bar";
            strictDeps = true;
          };

          cargoArtifacts = craneLib.buildDepsOnly commonArgs;

          buildCrate =
            crate:
            craneLib.buildPackage (
              commonArgs
              // {
                inherit cargoArtifacts;
                pname = crate;
                cargoExtraArgs = "--locked --package ${crate}";
                doCheck = false;
              }
            );
        in
        {
          _module.args.pkgs = import inputs.nixpkgs {
            inherit system;
            overlays = [ (import inputs.rust-overlay) ];
          };

          packages = {
            server = buildCrate "fools-bar-server";
            tui = buildCrate "fools-bar-tui";
            default = config.packages.tui;
          };

          apps = {
            server = {
              type = "app";
              program = lib.getExe' config.packages.server "fools-bar-server";
            };
            tui = {
              type = "app";
              program = lib.getExe' config.packages.tui "fools-bar";
            };
            default = config.apps.tui;
          };

          checks = {
            inherit (config.packages) server tui;

            clippy = craneLib.cargoClippy (
              commonArgs
              // {
                inherit cargoArtifacts;
                cargoClippyExtraArgs = "--all-targets -- --deny warnings";
              }
            );

            doc = craneLib.cargoDoc (
              commonArgs
              // {
                inherit cargoArtifacts;
                RUSTDOCFLAGS = "--deny warnings";
              }
            );

            nextest = craneLib.cargoNextest (
              commonArgs
              // {
                inherit cargoArtifacts;
                cargoNextestExtraArgs = "--no-tests=warn";
              }
            );

            audit = craneLib.cargoAudit (
              commonArgs
              // {
                inherit (inputs) advisory-db;
              }
            );

            deny = craneLib.cargoDeny commonArgs;
          };

          treefmt = {
            projectRootFile = "flake.nix";
            programs = {
              nixfmt.enable = true;
              rustfmt = {
                enable = true;
                package = toolchain;
                edition = "2024";
              };
              taplo.enable = true;
              yamlfmt.enable = true;
            };
          };

          make-shells.default = {
            inputsFrom = [ config.packages.default ];
            packages = [
              toolchain
              config.treefmt.build.wrapper
              pkgs.cargo-audit
              pkgs.cargo-deny
              pkgs.cargo-nextest
            ];
          };
        };
    };
}
