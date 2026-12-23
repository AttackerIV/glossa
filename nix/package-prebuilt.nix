{
  lib,
  stdenv,
  fetchurl,
  autoPatchelfHook,
  makeWrapper,
  wayland,
  libxkbcommon,
  fontconfig,
  wl-clipboard,
  sourcesFile ? ./sources.json,
}:

let
  sources = builtins.fromJSON (builtins.readFile sourcesFile);
  system = stdenv.hostPlatform.system;
  platform =
    sources.platforms.${system}
      or (throw "glossa prebuilt binary is not available for system: ${system}");
  runtimeLibs = [
    wayland
    libxkbcommon
    fontconfig.lib
  ];
in
stdenv.mkDerivation {
  pname = "glossa";
  version = sources.version;

  src = fetchurl {
    url = platform.url;
    hash = platform.hash;
  };

  sourceRoot = ".";

  nativeBuildInputs = [
    autoPatchelfHook
    makeWrapper
  ];

  buildInputs = [
    stdenv.cc.cc.lib
  ];

  runtimeDependencies = runtimeLibs;

  installPhase = ''
    runHook preInstall

    install -Dm755 glossa $out/bin/glossa
    ${import ./install-desktop.nix {
      inherit lib wl-clipboard runtimeLibs;
    }}

    runHook postInstall
  '';

  meta = {
    description = "A marginal gloss for reading: zero-config English-Chinese lookup and translation";
    homepage = "https://github.com/AttackerIV/glossa";
    license = lib.licenses.mit;
    mainProgram = "glossa";
    platforms = builtins.attrNames sources.platforms;
  };
}
