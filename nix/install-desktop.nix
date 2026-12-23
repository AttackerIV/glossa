{
  lib,
  wl-clipboard,
  runtimeLibs,
}:
''
  install -Dm644 ${../assets/io.github.attackeriv.glossa.svg} \
    $out/share/icons/hicolor/scalable/apps/io.github.attackeriv.glossa.svg

  mkdir -p $out/share/applications
  cat > $out/share/applications/io.github.attackeriv.glossa.desktop <<EOF
  [Desktop Entry]
  Type=Application
  Name=Glossa
  Comment=Minimal English-Chinese translator built for reading
  Exec=$out/bin/glossa
  Icon=io.github.attackeriv.glossa
  Terminal=false
  Categories=Utility;Office;
  StartupWMClass=io.github.attackeriv.glossa
  EOF

  wrapProgram $out/bin/glossa \
    --prefix PATH : ${lib.makeBinPath [ wl-clipboard ]} \
    --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath runtimeLibs}
''
