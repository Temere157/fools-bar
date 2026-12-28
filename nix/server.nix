# The service, `fools-bar-server`, serving the web UI's bundle, with the systemd units that run it, and the base environment of its sandboxes.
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
      # Sandboxes are made with bubblewrap, which needs no privileges and no daemon.
      bwrap = "${pkgs.bubblewrap}/bin/bwrap";
    in
    {
      # The tools on the path of every sandbox, before any repository adds its own.
      packages.sandbox = pkgs.buildEnv {
        name = "fools-bar-sandbox";
        paths = with pkgs; [
          bashInteractive
          coreutils
          diffutils
          file
          findutils
          gawk
          git
          gnugrep
          gnused
          gnutar
          gzip
          less
          patch
          util-linux
          which
          xz
        ];
      };

      packages.server = pkgs.symlinkJoin {
        name = "fools-bar-server";
        paths = [ unwrapped ];
        nativeBuildInputs = [ pkgs.makeWrapper ];
        meta.mainProgram = "fools-bar-server";
        postBuild = ''
          wrapProgram $out/bin/fools-bar-server \
            --set-default FOOLS_BAR_WEB_ROOT ${config.packages.web} \
            --set-default FOOLS_BAR_BWRAP ${bwrap} \
            --set-default FOOLS_BAR_SANDBOX_ENVIRONMENT ${config.packages.sandbox}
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

      # The feature tests and a server run from the devshell make sandboxes the way the package's does.
      _module.args.sandboxEnv = {
        FOOLS_BAR_BWRAP = bwrap;
        FOOLS_BAR_SANDBOX_ENVIRONMENT = "${config.packages.sandbox}";
      };
      make-shells.default.env = config._module.args.sandboxEnv;
    };
}
