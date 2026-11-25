# The service, `fools-bar-server`.
{
  perSystem =
    {
      config,
      lib,
      buildCrate,
      ...
    }:
    {
      packages.server = buildCrate "fools-bar-server";

      apps.server = {
        type = "app";
        program = lib.getExe' config.packages.server "fools-bar-server";
      };

      checks.server = config.packages.server;
    };
}
