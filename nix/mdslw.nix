# Builds mdslw, the Markdown formatter that puts each sentence on its own
# line, and adds it to treefmt. Its options live in .mdslw.toml so editors
# running mdslw directly format the same way.
{ inputs, ... }:
{
  perSystem =
    {
      pkgs,
      lib,
      craneLib,
      ...
    }:
    let
      # mdslw's build script downloads the Unicode CLDR sentence-break
      # suppressions for each language it supports, which the sandbox doesn't
      # allow, so they're fetched here and the script reads them from disk.
      cldrVersion = "49.0.0";
      suppressions = {
        de = "sha256-UWftkf5EoXMUNqJQStQQMeTBHPkJEb475VEdHY65RpY=";
        en = "sha256-L/kf4d4lmEiYWPcsgVZwbO3o8Xg5qgqrgHA0G7R9xbg=";
        es = "sha256-4nJ/M/PV1JaP2yQdUUgngEcti6k4LbQwJzldO5noO4Y=";
        fr = "sha256-+8IRov9qlmNsaWEdJpYqPMzHZi89rlYc2eNb1eq7QhM=";
        it = "sha256-p+ULlpB00qLEhIv2ccSXK48cu9LvfvVRv0vzUzsJg8Y=";
      };
      cldrSegments = pkgs.linkFarm "cldr-segments-${cldrVersion}" (
        lib.mapAttrsToList (lang: hash: {
          name = "${lang}/suppressions.json";
          path = pkgs.fetchurl {
            url = "https://raw.githubusercontent.com/unicode-org/cldr-json/${cldrVersion}/cldr-json/cldr-segments-full/segments/${lang}/suppressions.json";
            inherit hash;
          };
        }) suppressions
      );

      src = pkgs.runCommand "mdslw-source" { } ''
        cp -r ${inputs.mdslw} $out
        chmod -R u+w $out
        substituteInPlace $out/build.rs \
          --replace-fail \
            'https://raw.githubusercontent.com/unicode-org/cldr-json/main/cldr-json/cldr-segments-full/segments' \
            '${cldrSegments}' \
          --replace-fail 'reqwest::blocking::get(' 'fs::File::open(' \
          --replace-fail '.json::<Value>()' '; let data = serde_json::from_reader::<_, Value>(data)'
      '';

      mdslw = craneLib.buildPackage {
        inherit src;
        strictDeps = true;
        doCheck = false;
        meta.mainProgram = "mdslw";
      };
    in
    {
      packages.mdslw = mdslw;

      treefmt.settings.formatter.mdslw = {
        command = lib.getExe mdslw;
        includes = [ "*.md" ];
      };

      make-shells.default.packages = [ mdslw ];
    };
}
