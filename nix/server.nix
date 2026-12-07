# The service, `fools-bar-server`, with the systemd units that run it.
{
  perSystem =
    {
      config,
      pkgs,
      lib,
      buildCrate,
      ...
    }:
    let
      unwrapped = buildCrate "fools-bar-server";
    in
    {
      packages.server = pkgs.symlinkJoin {
        name = "fools-bar-server";
        paths = [ unwrapped ];
        meta.mainProgram = "fools-bar-server";
        postBuild = ''
          for scope in user system; do
            mkdir -p $out/lib/systemd/$scope
            for unit in ${../systemd}/$scope/*; do
              substitute $unit $out/lib/systemd/$scope/$(basename $unit) \
                --replace-quiet @server@ $out/bin/fools-bar-server
            done
          done
        '';
      };

      apps.server = {
        type = "app";
        program = lib.getExe config.packages.server;
      };

      checks.server = config.packages.server;
    };
}
