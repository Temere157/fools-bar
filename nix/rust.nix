# Nightly toolchain and crane setup, shared with the other modules through module arguments, plus the checks and devshell tooling that come with the toolchain itself (clippy, rustdoc).
{ inputs, ... }:
{
  perSystem =
    {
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
          # The web UI runs in the browser.
          targets = [ "wasm32-unknown-unknown" ];
        }
      );

      craneLib = (inputs.crane.mkLib pkgs).overrideToolchain (_: toolchain);

      commonArgs = {
        src = lib.fileset.toSource {
          root = ../.;
          fileset = lib.fileset.unions [
            (craneLib.fileset.commonCargoSources ../.)
            ../deny.toml
            ../crates/web/static
            # The UI tests' snapshots.
            (lib.fileset.fileFilter (file: file.hasExt "snap") ../crates)
          ];
        };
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
      _module.args = {
        pkgs = import inputs.nixpkgs {
          inherit system;
          overlays = [ (import inputs.rust-overlay) ];
        };
        inherit
          toolchain
          craneLib
          commonArgs
          cargoArtifacts
          buildCrate
          ;
      };

      checks = {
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
      };

      make-shells.default = {
        inputsFrom = [ cargoArtifacts ];
        packages = [ toolchain ];
      };
    };
}
