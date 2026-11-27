# Builds mdslw, the Markdown formatter that puts each sentence on its own line, and adds it to treefmt.
# It formats the Markdown files, and through comment-fmt the comments in every other language too.
# Its options live in .mdslw.toml so editors running mdslw directly format the same way.
{ inputs, ... }:
{
  perSystem =
    {
      pkgs,
      lib,
      craneLib,
      buildCrate,
      ...
    }:
    let
      # mdslw's build script downloads the Unicode CLDR sentence-break suppressions for each language it supports, which the sandbox doesn't allow, so they're fetched here and the script reads them from disk.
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

      commentFmt = (buildCrate "fools-bar-comment-fmt").overrideAttrs (old: {
        nativeBuildInputs = old.nativeBuildInputs or [ ] ++ [ pkgs.makeWrapper ];
        postInstall = old.postInstall or "" + ''
          wrapProgram $out/bin/comment-fmt --set-default MDSLW ${lib.getExe mdslw}
        '';
        meta.mainProgram = "comment-fmt";
      });
    in
    {
      packages = {
        inherit mdslw;
        comment-fmt = commentFmt;
      };

      treefmt.settings.formatter = {
        mdslw = {
          command = lib.getExe mdslw;
          includes = [ "*.md" ];
        };
        # Runs before the languages' own formatters, which then tidy what it wrote.
        comment-fmt = {
          command = lib.getExe commentFmt;
          includes = [
            "*.bash"
            "*.nix"
            "*.rs"
            "*.sh"
            "*.toml"
            "*.yaml"
            "*.yml"
            ".envrc"
            ".gitignore"
          ];
          priority = -1;
        };
      };

      make-shells.default.packages = [ mdslw ];
    };
}
