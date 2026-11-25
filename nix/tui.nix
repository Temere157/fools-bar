# The TUI client, `fools-bar`; also the default package and app.
{
  perSystem =
    {
      config,
      lib,
      buildCrate,
      ...
    }:
    {
      packages = {
        tui = buildCrate "fools-bar-tui";
        default = config.packages.tui;
      };

      apps = {
        tui = {
          type = "app";
          program = lib.getExe' config.packages.tui "fools-bar";
        };
        default = config.apps.tui;
      };

      checks.tui = config.packages.tui;
    };
}
