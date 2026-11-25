{
  perSystem =
    {
      pkgs,
      craneLib,
      commonArgs,
      cargoArtifacts,
      ...
    }:
    {
      checks.nextest = craneLib.cargoNextest (
        commonArgs
        // {
          inherit cargoArtifacts;
          cargoNextestExtraArgs = "--no-tests=warn";
        }
      );

      make-shells.default.packages = [ pkgs.cargo-nextest ];
    };
}
