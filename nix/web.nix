# The web UI, `fools-bar-web`, compiled to WebAssembly and bundled with its page for the server to serve.
{
  perSystem =
    {
      config,
      pkgs,
      lib,
      craneLib,
      commonArgs,
      ...
    }:
    let
      wasmArgs = commonArgs // {
        pname = "fools-bar-web";
        CARGO_BUILD_TARGET = "wasm32-unknown-unknown";
        cargoExtraArgs = "--locked --package fools-bar-web";
        # Only the UI itself builds for the browser; its tests run natively.
        cargoCheckExtraArgs = "";
        doCheck = false;
      };
    in
    {
      packages.web = craneLib.buildPackage (
        wasmArgs
        // {
          cargoArtifacts = craneLib.buildDepsOnly wasmArgs;
          # Must be the version the crate pins wasm-bindgen to.
          nativeBuildInputs = [
            pkgs.wasm-bindgen-cli_0_2_130
            pkgs.librsvg
          ];
          installPhaseCommand = ''
            mkdir -p $out
            wasm-bindgen --target web --no-typescript --out-dir $out \
              target/wasm32-unknown-unknown/release/fools-bar-web.wasm
            cp crates/web/static/* $out/
            # The app icons are the logo shrunk onto a solid background, small enough to survive a launcher's mask cutting it to a circle; phones show a transparent icon on black.
            # This wraps the logo's contents, its first and last lines being the opening and closing of its root element.
            sed -e '1s|.*|<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" fill="#f4f1ea"/><g transform="translate(12.8 12.8) scale(0.6)">|' \
              -e '$s|</svg>|</g></svg>|' crates/web/static/logo.svg > icon.svg
            for size in 180 192 512; do
              rsvg-convert --width $size --height $size icon.svg --output $out/icon-$size.png
            done
          '';
        }
      );

      checks.web = config.packages.web;

      checks.browser =
        pkgs.runCommand "fools-bar-browser-test"
          {
            nativeBuildInputs = [
              config.packages.server
              pkgs.systemd
              (pkgs.python3.withPackages (ps: [ ps.selenium ]))
            ];
            CHROMIUM = lib.getExe pkgs.chromium;
            CHROMEDRIVER = lib.getExe pkgs.chromedriver;
            FONTCONFIG_FILE = pkgs.makeFontsConf { fontDirectories = [ pkgs.dejavu_fonts ]; };
          }
          ''
            export HOME=$TMPDIR
            python3 ${./browser-test.py}
            touch $out
          '';
    };
}
