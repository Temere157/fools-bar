{ inputs, ... }:
{
  perSystem =
    {
      config,
      craneLib,
      commonArgs,
      cargoArtifacts,
      ...
    }:
    {
      checks = {
        inherit (config.packages) server tui;

        clippy = craneLib.cargoClippy (
          commonArgs
          // {
            inherit cargoArtifacts;
            cargoClippyExtraArgs = "--all-targets -- --deny warnings";
          }
        );

        doc = craneLib.cargoDoc (
          commonArgs
          // {
            inherit cargoArtifacts;
            RUSTDOCFLAGS = "--deny warnings";
          }
        );

        nextest = craneLib.cargoNextest (
          commonArgs
          // {
            inherit cargoArtifacts;
            cargoNextestExtraArgs = "--no-tests=warn";
          }
        );

        audit = craneLib.cargoAudit (
          commonArgs
          // {
            inherit (inputs) advisory-db;
          }
        );

        deny = craneLib.cargoDeny commonArgs;
      };
    };
}
