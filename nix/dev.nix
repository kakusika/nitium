{
  lib,
  pkgs,
  mkShell,
  fenix,
  tools,
  ...
}:
let
  rustToolchain = fenix.combine [
    (fenix.stable.withComponents [
      "cargo"
      "clippy"
      "rustc"
      "rust-src"
      "rustfmt"
      "rust-analyzer"
    ])
    fenix.targets.aarch64-linux-android.stable.rust-std
    fenix.targets.x86_64-linux-android.stable.rust-std
    fenix.targets.x86_64-pc-windows-msvc.stable.rust-std
  ];
  androidSdk = pkgs.androidenv.composeAndroidPackages {
    platformVersions = [ "34" ];
    buildToolsVersions = [ "34.0.0" ];
    includeNDK = true;
    abiVersions = [ "x86_64" ];
    includeEmulator = true;
    includeSystemImages = true;
    systemImageTypes = [ "google_apis" ];
  };
  androidHome = "${androidSdk.androidsdk}/libexec/android-sdk";
  # Servo's `media-gstreamer` backend: the libraries it links and the plugins it loads
  # at runtime (Servo's own plugin list: core, base, good, bad, libav, nice).
  gstreamerLibraries = with pkgs.gst_all_1; [
    gstreamer
    gst-plugins-base
    gst-plugins-bad
  ];
  gstreamerPlugins = with pkgs.gst_all_1; [
    gstreamer
    gst-plugins-base
    gst-plugins-good
    gst-plugins-bad
    gst-libav
    pkgs.libnice
  ];
  # Shared libraries dynamically loaded by CEF (`libcef.so`) on Linux.
  cefRuntimeLibraries = with pkgs; [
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
in
mkShell {
  hardeningDisable = [ "fortify" ];
  buildInputs = with pkgs; [
    #= Develop
    tools
    deno
    #== Slint
    slint-lsp
    slint-viewer
    #== Build
    pkg-config
    cmake
    llvmPackages.libclang
    llvmPackages.lld
    llvmPackages.llvm
    python3
    uv
    #== Rust
    rustToolchain
    cargo-edit
    cargo-outdated
    cargo-nextest
    cargo-xwin
    wasm-bindgen-cli

    #== Android
    androidSdk.androidsdk
    jdk17
    gradle
    cargo-ndk

    #= Runtime
    wayland
    libxkbcommon
    fontconfig
    freetype
    stdenv.cc.cc.lib # Skia's prebuilt binary links against libstdc++
    #== Graphics
    libGL
    libgbm
    mesa
    vulkan-loader
    vulkan-validation-layers
    vulkan-tools
    #== Media
    glib
    alsa-lib # Alarm sound playback (`rodio` -> `cpal` -> ALSA)
  ]
  ++ gstreamerPlugins;

  ANDROID_HOME = androidHome;
  ANDROID_NDK_ROOT = "${androidHome}/ndk-bundle";
  JAVA_HOME = pkgs.jdk17.home;

  LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
  BINDGEN_EXTRA_CLANG_ARGS =
    "-isystem ${pkgs.stdenv.cc.cc}/include/c++/${pkgs.stdenv.cc.cc.version} "
    + "-isystem ${pkgs.stdenv.cc.cc}/include/c++/${pkgs.stdenv.cc.cc.version}/${pkgs.stdenv.hostPlatform.config} "
    + "-isystem ${pkgs.stdenv.cc.libc.dev}/include";

  PKG_CONFIG_PATH = lib.makeSearchPathOutput "dev" "lib/pkgconfig" (
    [
      pkgs.fontconfig
      pkgs.freetype
      pkgs.wayland
      pkgs.libxkbcommon
      pkgs.glib
      pkgs.libgbm
      pkgs.libglvnd
      pkgs.alsa-lib
    ]
    ++ gstreamerLibraries
  );

  GST_PLUGIN_SYSTEM_PATH_1_0 = lib.makeSearchPathOutput "lib" "lib/gstreamer-1.0" gstreamerPlugins;

  LD_LIBRARY_PATH =
    lib.makeLibraryPath (
      [
        pkgs.wayland
        pkgs.libxkbcommon
        pkgs.fontconfig
        pkgs.freetype
        pkgs.mesa
        pkgs.libGL
        pkgs.libgbm
        pkgs.vulkan-loader
        pkgs.stdenv.cc.cc.lib
        pkgs.glib
        # rfd's file dialogs dlopen libdbus to talk to the XDG Desktop Portal.
        pkgs.dbus
      ]
      ++ gstreamerLibraries
      ++ cefRuntimeLibraries
    )
    + ":/run/opengl-driver/lib";

  shellHook = ''
    export CARGO_APK_RELEASE_KEYSTORE="$HOME/.android/debug.keystore"
    export CARGO_APK_RELEASE_KEYSTORE_PASSWORD=android
    export ANDROID_AVD_HOME="$HOME/.android/avd"
    export ANDROID_BUILD_TOOLS_VERSION="34.0.0"
    export CEF_PATH="''${CEF_PATH:-$PWD/.cache/cef}"
    for _cef_dir in "$CEF_PATH" "$CEF_PATH"/*/cef_linux_*; do
      if [ -f "$_cef_dir/libcef.so" ]; then
        export LD_LIBRARY_PATH="$_cef_dir:$LD_LIBRARY_PATH"
        break
      fi
    done

    echo "🧪 Rust Nitium"
  '';
}
