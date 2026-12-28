{
  perSystem =
    {
      pkgs,
      craneLib,
      commonArgs,
      cargoArtifacts,
      sandboxEnv,
      ...
    }:
    {
      checks.nextest = craneLib.cargoNextest (
        commonArgs
        // {
          inherit cargoArtifacts;
          cargoNextestExtraArgs = "--no-tests=warn";
          # The model provider's HTTP client won't start without the system's CA certificates, which the sandbox lacks.
          SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
        }
        // sandboxEnv
      );

      make-shells.default.packages = [ pkgs.cargo-nextest ];
    };
}
