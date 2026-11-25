{
  perSystem =
    {
      config,
      lib,
      craneLib,
      commonArgs,
      cargoArtifacts,
      ...
    }:
    let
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
    };
}
