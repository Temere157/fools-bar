# Documentation and code comments link to the code with lynk, which checks
# that every link still points at something.
{ inputs, ... }:
{
  perSystem =
    { pkgs, system, ... }:
    let
      lynk = inputs.lynk.packages.${system}.default;
    in
    {
      checks.lynk = pkgs.runCommand "lynk" { nativeBuildInputs = [ lynk ]; } ''
        lynk --root ${inputs.self} lint
        touch $out
      '';

      make-shells.default.packages = [ lynk ];
    };
}
