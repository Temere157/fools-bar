{ inputs, ... }:
{
  imports = [ inputs.treefmt-nix.flakeModule ];

  perSystem =
    { toolchain, ... }:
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
    };
}
