{
  lib,
  rustPlatform,
  pkg-config,
  gtk4,
  glib,
  wrapGAppsHook4,
  openssl,
}:

let
  desktopEntry = builtins.toFile "han.translator.desktop" ''
    [Desktop Entry]
    Type=Application
    Name=Translator
    Comment=Translate selected text
    Exec=translator-gtk
    Icon=han.translator
    Terminal=false
    Categories=Utility;Office;
    StartupWMClass=han.translator
  '';
in
rustPlatform.buildRustPackage {
  pname = "translator-gtk";
  version = "0.1.0";

  src = ./.;

  cargoLock = {
    lockFile = ./Cargo.lock;
  };

  nativeBuildInputs = [
    pkg-config
    wrapGAppsHook4
  ];

  buildInputs = [
    gtk4
    glib
    openssl
  ];

  postInstall = ''
    install -Dm644 ${desktopEntry} \
      $out/share/applications/han.translator.desktop
    install -Dm644 ${./assets/han.translator.svg} \
      $out/share/icons/hicolor/scalable/apps/han.translator.svg
  '';

  meta = with lib; {
    description = "Translation tool with GTK4 interface";
    homepage = "https://github.com/ryan4yin/nix-config";
    license = licenses.mit;
    maintainers = [ ];
    mainProgram = "translator-gtk";
  };
}
