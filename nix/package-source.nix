{
  lib,
  rustPlatform,
  makeWrapper,
  wayland,
  libxkbcommon,
  fontconfig,
  wl-clipboard,
  outputHashes ? { },
}:

let
  cargoToml = builtins.fromTOML (builtins.readFile ../Cargo.toml);
  runtimeLibs = [
    wayland
    libxkbcommon
    fontconfig.lib
  ];
  src = lib.fileset.toSource {
    root = ./..;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../build.rs
      ../src
      ../assets
    ];
  };
in
rustPlatform.buildRustPackage {
  pname = "glossa";
  version = cargoToml.package.version;

  inherit src;

  cargoLock = {
    lockFile = ../Cargo.lock;
    inherit outputHashes;
  };

  nativeBuildInputs = [
    makeWrapper
  ];

  # Tests are pure offline unit tests; network integration tests are #[ignore].
  doCheck = true;

  postInstall = import ./install-desktop.nix {
    inherit lib wl-clipboard runtimeLibs;
  };

  meta = {
    description = "A marginal gloss for reading: zero-config English-Chinese lookup and translation";
    homepage = "https://github.com/AttackerIV/glossa";
    license = lib.licenses.mit;
    mainProgram = "glossa";
    platforms = lib.platforms.linux;
  };
}
