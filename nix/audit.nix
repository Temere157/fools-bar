# Checks dependencies against the RustSec advisory database, pinned as a flake
# input so the check runs offline.
{ inputs, ... }:
{
  perSystem =
    {
      pkgs,
      craneLib,
      commonArgs,
      ...
    }:
    {
      checks.audit = craneLib.cargoAudit (
        commonArgs
        // {
          inherit (inputs) advisory-db;
        }
      );

      make-shells.default.packages = [ pkgs.cargo-audit ];
    };
}
