{
  lib,
  craneLib,
  stdenv,
  fetchurl,
  runCommand,
  bzip2,

  #= Dependencies
  pkg-config,
  fontconfig,
  freetype,
  wayland,
  libxkbcommon,
  libGL,
  libgbm,
  mesa,
  vulkan-loader,
  llvmPackages,
  python3,
  glib,
  gst_all_1,
  libnice,
  makeWrapper,
  dbus,

  #= CEF Runtime Libraries
  alsa-lib,
  at-spi2-atk,
  at-spi2-core,
  atk,
  cairo,
  cups,
  expat,
  libpulseaudio,
  nspr,
  nss,
  pango,
  systemdLibs,
  libx11,
  libxcomposite,
  libxdamage,
  libxext,
  libxfixes,
  libxrandr,
  libxcb,
}:
let
  src = ../..;
  system = stdenv.hostPlatform.system;

  # Prebuilt Skia binaries for `skia-bindings 0.157.0` so the crate builds offline inside the Nix sandbox.
  skiaBinariesBySystem = {
    x86_64-linux = fetchurl {
      url = "https://github.com/rust-skia/skia-binaries/releases/download/0.157.0/skia-binaries-30669978c3f39a73e8a7-x86_64-unknown-linux-gnu-ganesh-gl-jpegd-jpege-pdf-vulkan.tar.gz";
      hash = "sha256-bj28Ad1yXTFZhRPySj60zdFh6vdTDTVYOfREfwH5T7w=";
    };
  };
  skiaBinaries =
    skiaBinariesBySystem.${system}
      or (throw "Unsupported system for prebuilt skia-binaries: ${system}");

  # Prebuilt CEF minimal distribution matching `cef-dll-sys 156.7.0+156.0.31`,
  # laid out in the directory structure expected by `download-cef` / `CEF_PATH`.
  cefArchiveBySystem = {
    x86_64-linux = {
      name = "cef_binary_156.0.31+ge603d97+chromium-156.0.8078.100_linux64_minimal.tar.bz2";
      url = "https://cef-builds.spotifycdn.com/cef_binary_156.0.31%2Bge603d97%2Bchromium-156.0.8078.100_linux64_minimal.tar.bz2";
      sha1 = "0adb813face4ca098f17210fe471b172c2bc1950";
      hash = "sha256-psNFLEfzRPnxJccd/J2JZRSbrHyN8eI//YBEKijOG2I=";
    };
  };
  cefMeta =
    cefArchiveBySystem.${system} or (throw "Unsupported system for CEF distribution: ${system}");
  cefArchive = fetchurl {
    inherit (cefMeta) url hash;
  };
  cefDist =
    runCommand "cef-dist-156.0.31-${system}"
      {
        nativeBuildInputs = [ bzip2 ];
      }
      ''
        mkdir -p unpack "$out"
        tar -xjf ${cefArchive} -C unpack
        root="$(echo unpack/cef_binary_*)"

        cp -a "$root/Release/." "$out/"
        cp -a "$root/Resources/." "$out/"
        cp -a "$root/CMakeLists.txt" "$root/cmake" "$root/include" "$root/libcef_dll" "$root/CREDITS.html" "$out/"

        cat > "$out/archive.json" <<'EOF'
        {
          "type": "minimal",
          "name": "${cefMeta.name}",
          "sha1": "${cefMeta.sha1}"
        }
        EOF
      '';

  # Servo's `media-gstreamer` backend: the libraries it links and the plugins it loads
  # at runtime (Servo's own plugin list: core, base, good, bad, libav, nice).
  gstreamerLibraries = with gst_all_1; [
    gstreamer
    gst-plugins-base
    gst-plugins-bad
  ];
  gstreamerPlugins = with gst_all_1; [
    gstreamer
    gst-plugins-base
    gst-plugins-good
    gst-plugins-bad
    gst-libav
    libnice
  ];

  # Shared libraries dynamically loaded by CEF (`libcef.so`) on Linux.
  cefRuntimeLibraries = [
    alsa-lib
    at-spi2-atk
    at-spi2-core
    atk
    cairo
    cups
    expat
    libpulseaudio
    nspr
    nss
    pango
    systemdLibs
    libx11
    libxcomposite
    libxdamage
    libxext
    libxfixes
    libxrandr
    libxcb
  ];

  runtimeLibraries =
    [
      wayland
      libxkbcommon
      fontconfig
      freetype
      mesa
      libGL
      libgbm
      vulkan-loader
      stdenv.cc.cc.lib
      glib
      dbus
    ]
    ++ gstreamerLibraries
    ++ cefRuntimeLibraries;

  commonArgs = {
    inherit src;
    pname = "nitium";
    version = "0.1.0";

    cargoExtraArgs = "-p nitium-desktop";

    SKIA_BINARIES_URL = "file://${skiaBinaries}";
    CEF_PATH = "${cefDist}";

    nativeBuildInputs = [
      pkg-config
      llvmPackages.libclang
      python3
      makeWrapper
    ];

    buildInputs = [
      fontconfig
      freetype
      wayland
      libxkbcommon
      libGL
      libgbm
      mesa
      vulkan-loader
      stdenv.cc.cc.lib
      glib
      # Alarm sound playback (`rodio` -> `cpal` -> ALSA).
      alsa-lib
    ]
    ++ gstreamerLibraries;
  };
  cargoArtifacts = craneLib.buildDepsOnly commonArgs;
in
craneLib.buildPackage (
  commonArgs
  // {
    inherit cargoArtifacts;
    doCheck = false;

    # CEF expects its runtime libraries, PAK/ICU resources, and `locales/` next to the
    # executable (which CEF also re-executes for renderer/GPU/utility subprocesses).
    postInstall = ''
      mkdir -p "$out/libexec/nitium/locales"
      mv "$out/bin/nitium" "$out/libexec/nitium/nitium"

      for item in ${cefDist}/*; do
        if [ -f "$item" ]; then
          ln -s "$item" "$out/libexec/nitium/$(basename "$item")"
        fi
      done
      for item in ${cefDist}/locales/*; do
        if [ -f "$item" ]; then
          ln -s "$item" "$out/libexec/nitium/locales/$(basename "$item")"
        fi
      done

      makeWrapper "$out/libexec/nitium/nitium" "$out/bin/nitium" \
        --prefix GST_PLUGIN_SYSTEM_PATH_1_0 : ${lib.makeSearchPathOutput "lib" "lib/gstreamer-1.0" gstreamerPlugins} \
        --prefix LD_LIBRARY_PATH : "$out/libexec/nitium:${lib.makeLibraryPath runtimeLibraries}"
    '';

    meta = {
      description = "Web browser powered by Servo and Slint";
      mainProgram = "nitium";
      license = lib.licenses.mit;
    };
  }
)
