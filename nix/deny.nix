# Dependency bans, licenses and sources, configured in deny.toml. Advisories
# are left to cargo-audit (see audit.nix), which works offline.
{
  perSystem =
    {
      pkgs,
      craneLib,
      commonArgs,
      ...
    }:
    {
      checks.deny = craneLib.cargoDeny commonArgs;

      make-shells.default.packages = [ pkgs.cargo-deny ];
    };
}
