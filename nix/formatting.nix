{ inputs, ... }:
{
  imports = [ inputs.treefmt-nix.flakeModule ];

  perSystem =
    { config, toolchain, ... }:
    {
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

      make-shells.default.packages = [ config.treefmt.build.wrapper ];
    };
}
