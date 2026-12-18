{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11-small";
    rust-overlay.url = "github:oxalica/rust-overlay";
    rust-overlay.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs =
    {
      nixpkgs,
      rust-overlay,
      ...
    }:
    let
      supportedSystems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forEachSupportedSystem =
        f:
        nixpkgs.lib.genAttrs supportedSystems (
          system:
          let
            pkgs = import nixpkgs {
              inherit system;
              overlays = [ rust-overlay.overlays.default ];
            };
          in
          f {
            inherit pkgs;
            rust = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
            fonts = pkgs.callPackage ./nix/fonts.nix { };
          }
        );
    in
    {
      formatter = forEachSupportedSystem ({ pkgs, ... }: pkgs.nixfmt);

      packages = forEachSupportedSystem (
        { pkgs, rust, fonts }:
        let
          rustPlatform = pkgs.makeRustPlatform {
            cargo = rust;
            rustc = rust;
          };
        in
        {
          default = pkgs.callPackage ./default.nix { inherit rustPlatform fonts; };
          inherit fonts;
        }
      );

      devShells = forEachSupportedSystem (
        { pkgs, rust, fonts }:
        {
          default = pkgs.mkShell {
            REX_MARKDOWN_FONTS = fonts;
            nativeBuildInputs = [
              rust
              pkgs.cargo-nextest
              pkgs.just
            ];
          };
        }
      );
    };
}
