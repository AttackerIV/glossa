{
  lib,
  wl-clipboard,
  runtimeLibs,
}:
''
  install -Dm644 ${../assets/io.github.attackeriv.glossa.svg} \
    $out/share/icons/hicolor/scalable/apps/io.github.attackeriv.glossa.svg

  mkdir -p $out/share/applications
  substitute ${../assets/io.github.attackeriv.glossa.desktop} \
    $out/share/applications/io.github.attackeriv.glossa.desktop \
    --replace-fail 'Exec=glossa' "Exec=$out/bin/glossa"

  wrapProgram $out/bin/glossa \
    --prefix PATH : ${lib.makeBinPath [ wl-clipboard ]} \
    --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath runtimeLibs}
''
