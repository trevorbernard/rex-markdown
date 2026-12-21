{
  pkgs,
  fonts,
  rustPlatform ? pkgs.rustPlatform,
}:
let
  cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
  fs = pkgs.lib.fileset;
in
rustPlatform.buildRustPackage {
  pname = cargoToml.package.name;
  version = cargoToml.package.version;
  src = fs.toSource {
    root = ./.;
    fileset = fs.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
      ./examples/sample.md
    ];
  };
  cargoLock.lockFile = ./Cargo.lock;
  # Baked in as the default font directory; REX_MARKDOWN_FONTS overrides at runtime.
  REX_MARKDOWN_FONTS = fonts;
  # See termcopy: keeps the toolchain out of the runtime closure.
  preBuild = ''
    export RUSTFLAGS="''${RUSTFLAGS:-} --remap-path-prefix $(rustc --print sysroot)=/rust-toolchain"
  '';
  postInstall = ''
    ln -s $out/bin/rex-markdown $out/bin/rmd
    mkdir -p $out/share/rex-markdown
    cp -r ${./claude} $out/share/rex-markdown/claude
    cp ${./rex/markdown.lua} $out/share/rex-markdown/markdown.lua
  '';
  meta = {
    description = cargoToml.package.description;
    license = pkgs.lib.licenses.mit;
    mainProgram = "rex-markdown";
  };
}
