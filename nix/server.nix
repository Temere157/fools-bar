# The service, `fools-bar-server`, serving the web UI's bundle, with the systemd units that run it.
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
        nativeBuildInputs = [ pkgs.makeWrapper ];
        meta.mainProgram = "fools-bar-server";
        postBuild = ''
          wrapProgram $out/bin/fools-bar-server \
            --set-default FOOLS_BAR_WEB_ROOT ${config.packages.web}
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
