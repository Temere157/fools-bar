{
  description = "fools-bar";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-parts = {
      url = "github:hercules-ci/flake-parts";
      inputs.nixpkgs-lib.follows = "nixpkgs";
    };
    make-shell.url = "github:nicknovitski/make-shell";
    crane.url = "github:ipetkov/crane";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    treefmt-nix = {
      url = "github:numtide/treefmt-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # Not following nixpkgs or rust-overlay keeps the build identical to the one lynk's binary cache holds.
    lynk.url = "github:vE5li/lynk";
    # A Markdown formatter that puts each sentence on its own line.
    mdslw = {
      url = "github:razziel89/mdslw/0.18.0";
      flake = false;
    };
    advisory-db = {
      url = "github:rustsec/advisory-db";
      flake = false;
    };
  };

  nixConfig = {
    extra-substituters = [
      "https://fools-bar.cachix.org"
      "https://lynk.cachix.org"
    ];
    extra-trusted-public-keys = [
      "fools-bar.cachix.org-1:I/8lZC7UNwMB8XOpAekkCt1TnZZ6AN1kLf7t28obGsw="
      "lynk.cachix.org-1:V3B7U9dBI5tqI+ort0xxOpa7kfxQK+g1t3r7VxYLrh8="
    ];
  };

  outputs =
    inputs:
    inputs.flake-parts.lib.mkFlake { inherit inputs; } {
      systems = [ "x86_64-linux" ];

      imports = [
        inputs.make-shell.flakeModules.default
        ./nix/rust.nix
        ./nix/server.nix
        ./nix/tui.nix
        ./nix/web.nix
        ./nix/nextest.nix
        ./nix/audit.nix
        ./nix/deny.nix
        ./nix/formatting.nix
        ./nix/lynk.nix
        ./nix/mdslw.nix
      ];
    };
}
