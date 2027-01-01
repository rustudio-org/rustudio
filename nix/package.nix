{
  lib,
  rustPlatform,
  pkg-config,
  makeBinaryWrapper,
  alsa-lib,
  udev,
  fontconfig,
  libGL,
  libopus,
  libvpx,
  libx11,
  libxcb,
  libxcursor,
  libxi,
  libxkbcommon,
  libxrandr,
  vulkan-loader,
  wayland,
  xdg-utils,
  zstd,
}:

let
  # Opened with dlopen, so the linker doesn't record them.
  runtimeLibs = [
    libGL
    libopus
    libvpx
    libx11
    libxcb
    libxcursor
    libxi
    libxkbcommon
    libxrandr
    vulkan-loader
    wayland
  ];
in
rustPlatform.buildRustPackage {
  pname = "rustudio";
  version = (lib.importTOML ../Cargo.toml).workspace.package.version;

  # Without nix/ and .github/, so that editing those doesn't rebuild the app.
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.difference ../. (lib.fileset.unions [
      ../nix
      ../.github
    ]);
  };

  cargoLock.lockFile = ../Cargo.lock;
  cargoBuildFlags = [ "--bin=rustudio" ];

  nativeBuildInputs = [
    pkg-config
    makeBinaryWrapper
  ];
  buildInputs = [
    alsa-lib
    udev
    zstd
  ];

  # The suite needs a GPU, real time and the network; CI runs it.
  doCheck = false;

  # The app looks for its data in ../share/rustudio next to its own folder.
  postInstall = ''
    mkdir -p $out/share/rustudio
    cp -r plugins api-dump.json $out/share/rustudio/
    install -Dm644 assets/linux/rustudio.desktop -t $out/share/applications
    install -Dm644 assets/icons/rustudio.svg -t $out/share/icons/hicolor/scalable/apps
    for size in 16 24 32 48 64 128 256 512; do
      install -Dm644 assets/icons/rustudio-$size.png \
        $out/share/icons/hicolor/''${size}x$size/apps/rustudio.png
    done
  '';

  # An rpath rather than LD_LIBRARY_PATH, which programs started by rustudio
  # (the browser, for sign-in) would inherit. Updates come from Nix: the store
  # is read-only, so the in-app updater can't replace the binary.
  postFixup = ''
    patchelf --add-rpath ${lib.makeLibraryPath runtimeLibs} $out/bin/rustudio
    wrapProgram $out/bin/rustudio \
      --set-default RUSTUDIO_NO_UPDATE_CHECK 1 \
      --suffix PATH : ${lib.makeBinPath [ fontconfig xdg-utils ]}
  '';

  meta = {
    description = "Native Roblox Studio for Linux, written in Rust";
    homepage = "https://github.com/rustudio-org/rustudio";
    license = lib.licenses.gpl3Only;
    mainProgram = "rustudio";
    platforms = [ "x86_64-linux" "aarch64-linux" ];
  };
}
