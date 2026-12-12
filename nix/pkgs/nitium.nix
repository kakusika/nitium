{
  lib,
  craneLib,
  stdenv,

  #= Dependencies
  pkg-config,
  fontconfig,
  freetype,
  wayland,
  libxkbcommon,
  libGL,
  mesa,
  vulkan-loader,
  llvmPackages,
  python3,
  glib,
  gst_all_1,
  libnice,
  makeWrapper,
  dbus,
}:
let
  src = ../..;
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
  commonArgs = {
    inherit src;
    pname = "nitium";
    version = "0.1.0";

    cargoExtraArgs = "-p nitium-desktop";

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
      mesa
      vulkan-loader
      stdenv.cc.cc.lib
      glib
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

    postInstall = ''
      wrapProgram $out/bin/nitium \
        --prefix GST_PLUGIN_SYSTEM_PATH_1_0 : ${lib.makeSearchPathOutput "lib" "lib/gstreamer-1.0" gstreamerPlugins} \
        --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath [ dbus ]}
    '';

    meta = {
      description = "Web browser powered by Servo and Slint";
      mainProgram = "nitium";
      license = lib.licenses.mit;
    };
  }
)
