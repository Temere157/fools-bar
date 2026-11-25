# Nightly toolchain and the crane setup shared by packages, checks and the
# devshell, passed to other perSystem modules as module arguments.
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
        }
      );

      craneLib = (inputs.crane.mkLib pkgs).overrideToolchain (_: toolchain);

      commonArgs = {
        src = lib.fileset.toSource {
          root = ../.;
          fileset = lib.fileset.unions [
            (craneLib.fileset.commonCargoSources ../.)
            ../deny.toml
          ];
        };
        pname = "fools-bar";
        strictDeps = true;
      };
    in
    {
      _module.args = {
        pkgs = import inputs.nixpkgs {
          inherit system;
          overlays = [ (import inputs.rust-overlay) ];
        };
        inherit toolchain craneLib commonArgs;
        cargoArtifacts = craneLib.buildDepsOnly commonArgs;
      };
    };
}
