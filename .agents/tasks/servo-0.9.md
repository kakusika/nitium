## Context
Upgrade Servo 0.7.0 -> 0.9.0 (released 2026-12-10). The user asked (2026-12-12) to adopt better Servo APIs
wherever they exist, with no regard for backward compatibility. This is phase 1 of three:

1. Servo engine layer (this file).
2. origiri follow-up: replace hand-rolled Slint parts with origiri widgets, or rewrite them on ground tokens
   (`Tokens.on(Ground.x).y`). Separate task file, started after this one.
3. UI for new engine features (favicon, status text, tooltip, fullscreen, crash page, file/colour pickers ->
   see `page-controls.md`, Ctrl+wheel zoom -> see `zoom-and-input-polish.md`), built on origiri widgets.

**Research results (2026-12-12, sources fetched into the session scratchpad)**
- servo 0.9 public API is source-compatible with nitium: added `EmbedderControl::Tooltip`, `ImeEvent::Commit`,
  `RenderingContext::adapter()` (default `None`), `FilePicker::select_directory`, geolocation delegate,
  `NetworkManager::{set_online_state, store_http_cache_to_disk}`. `MouseButtonEvent` / `TouchEvent` gained
  fields but nitium builds them with `::new`.
- wgpu 29 -> 30 (matches Slint `unstable-wgpu-30`); surfman 0.14; `icu_capi = "=2.1.2"` still (keep parley patch).
- Features: 0.9 `default` = aws-lc-rs, bundled, clipboard, default_tooling (devtools), js_jit, multiprocess,
  harfrust. Web features (webgl, subtlecrypto, ...) were never in `default`, so nitium has had no WebGL.
- aws-lc: servo-net makes it optional in 0.9; servo-script no longer uses it (subtlecrypto = RustCrypto).
  nitium's own `rustls` dependency keeps default features, which also enables `aws_lc_rs` -> fix that too.
- `notify_scroll_event` is a programmatic scroll: pages never get DOM `wheel` events. Use
  `InputEvent::Wheel(WheelEvent::new(delta, point, modifiers))`. `WheelDelta`: positive y scrolls up (same as
  Slint), `DeltaPixel` is in device pixels.
- `ImeEvent::Commit(text)` = `InsertText` into the focused editing host without composition events. Use it for
  text committed outside a composition; keep `Composition(End)` for a commit that ends a composition.
- devtools server starts only if pref `devtools_server_enabled` (default false) at Servo init; connections go
  through `ServoDelegate::request_devtools_connection`.
- `dom_geolocation_enabled` defaults to false; geoclue backend on Linux.

**Decisions (user, 2026-12-12)**
- Drop aws-lc-sys. Keep devtools (off by default, setting + per-connection approval, restart to apply).
- Enable: subtlecrypto, webgl, brotli-compression-stream, geolocation, media-gstreamer (+ nix GStreamer).
  Disable: webgpu, webxr, gamepad, bluetooth.
- media-gstreamer only for the desktop app (servo excludes it on Android anyway; avoid gstreamer crates there).

**Working rules**
- Do not compile the Servo workspace here; the user runs `just check` / `just run`.
  `cargo test -p nitium-core` and dependency resolution (`cargo update`, `cargo tree`) are fine.
- Commits only after the user approves the message; no trailers.

# Servo 0.9

## Steps
- [x] Cargo: `servo = { version = "0.9", default-features = false, features = [...] }`; nitium-webview feature
      `media-gstreamer` enabled by apps/desktop only; `rustls` with `default-features = false`
- [x] Update Cargo.lock (`cargo update -p servo`), confirm `cargo tree -i aws-lc-sys` is empty
- [x] nix: GStreamer (base, good, bad, libav) in dev shell and package, plugin path env; fix stale
      `cargo -p nitium` in `nix/pkgs/nitium.nix` (package is `nitium-desktop`)
- [x] Wheel: `WheelEvent` instead of `notify_scroll_event`; Slint callback in physical pixels with modifiers
- [x] IME: `nitium-core::ime` gets an action for commit-without-composition -> `ImeEvent::Commit`; tests
- [x] WebGL: implement `RenderingContext::adapter()` on nitium's rendering contexts
- [x] Preferences + devtools: `EngineConfig` (replaces the 7-argument factory) carries `remote_debugging`
      (new `Settings` field); `Preferences { devtools_server_enabled, dom_geolocation_enabled: true }`;
      `EngineDelegate` (servo::ServoDelegate) asks via a `DialogOwner::Browser` dialog; per-tab delegate
      renamed `TabDelegate`. Settings toggle + port display come with the phase 3 UI (restart to apply).
- [x] Geolocation: `request_permission` -> `PermissionFeature::Geolocation` already has dialog text; the default
      `GeolocationDelegate` uses geoclue on Linux, so only the pref was needed
- [x] GStreamer media: `Servo::initialize_gl_accelerated_media` is EXPERIMENTAL and optional (GL-accelerated
      video only); not used
- [x] `check-fast`: bindgen 0.73.2 (skia-bindings) failed on syn 3.0.6; fixed by `cargo update -p syn@3.0.6`
      (-> 3.0.10). `cargo check -p nitium-settings -p nitium-core -p nitium-shell` passes.
      The app shells still fail ("Unknown property color in Icon"): origiri-build at the locked 43324e7
      resolves `@origiri` through `DEP_ORIGIRI_UI_DIR` (git checkout) but `@origiri-icons` through the
      relative fallback `../../../origiri-frameworks/...` = the sibling local working copy (newer Icon API).
      Pre-existing; fixed upstream by origiri 4793fff, so it goes away with the origiri update (phase 2).
- [x] `cargo check -p nitium-webview` passes (Servo 0.9, no warnings, 2026-12-12).
- [ ] User verification: `just run` after phase 2 (video, WebGL page, wheel on a map, IME)
