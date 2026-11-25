{ inputs, ... }:
{
  imports = [ inputs.make-shell.flakeModules.default ];

  perSystem =
    {
      config,
      pkgs,
      toolchain,
      ...
    }:
    {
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
}
