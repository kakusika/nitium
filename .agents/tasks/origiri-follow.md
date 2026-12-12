## Context
Phase 2 of the Servo/origiri follow-up (phase 1: `servo-0.9.md`, committed as `feat(webview): upgrade servo to
0.9 ...`). Follow origiri to the pushed `origin/main` (84598bf, 2026-12-12; the local origiri working copy has
unpushed commits: never use it, read sources with `git -C ../origiri-frameworks show 84598bf:<path>`).

User directive (2026-12-12): every hand-rolled Slint part is replaced by the origiri widget that serves the same
role; a part with no origiri counterpart is rewritten on ground tokens. No backward compatibility.

**origiri at 84598bf, what matters**
- Tokens: `Tokens.on(Ground.background|surface|raised).<border|border-hover|divider|hover|pressed|selected|
  text-secondary|text-disabled|accent-soft|accent-strong|destructive-soft|...>`; `window-background` (root
  window), `layer` (in-window card/pane), `surface`, `surface-raised`; `control-height`, `target-min`,
  `corner-radius-large`, `mark-size`. Old `*-on-raised` / `*-on-surface` / `hover` / `accent-soft` are gone.
- Layers: paint (`ButtonFace`, `FieldFace`, `Wash`, `Raised`, `Card`, `TabLabel`, `Separator`, `Track`),
  behavior (`Pressable`, `Navigable`, ...), assembly (`PressableFace`, `PressableWash`, `NavigableFrame`),
  widgets (`IconButton` (borderless, `size`, `ground`), `ActionButton` (`emphasis`), `TextField`,
  `SearchField` (`key-pressed`), `ToolBar`, `Bar*`, `TabBar` (content switcher, not browser tabs),
  `ToggleGroup`, `CheckBox`, `ToggleSwitch`, `Section`, `PropertyRow`, `ColorSwatchRow`, `ProgressBar`
  (`indeterminate`), `ModalDialog` / `ConfirmDialog` / `PromptDialog` (PopupWindow: `.show()`, Escape ->
  `cancelled`), `ThemedMenu` (PopupWindow, `MenuItemEntry { kind: item|separator|submenu, ... }`, no heading
  or indent)).
- `Icon` from `@origiri-icons` tints with `colorize` (no `color`).
- origiri-build resolves `@origiri` / `@origiri-icons` from the same checkout (fixes the phase-1 icon mismatch).

**Lock pitfall**: bindgen 0.73.2 (skia-bindings' build dep) declares `syn >=2, <4` but does not build with
syn 3. Any `cargo update` may re-resolve it to syn 3; then edit Cargo.lock so its `syn` entry is `syn 2.0.119`
(the committed lock had that).

**Working rules**
- Light `cargo check` of the shells (no Servo) is fine; Servo builds only when the user allows it.
- Commits only after the user approves the message; no trailers.

# origiri follow-up

## Steps
- [x] `cargo update -p origiri` -> 84598bf
- [x] Rust glue (`nitium-shell/src/theme.rs`) and `nitium-shell/ui` compile against the new tokens
- [x] Desktop `app.slint` rewritten (compiles): tabs = `Wash` + `TabLabel` + close `IconButton` + accent
      underline; `ToolBar` + `SearchField` address; `FindBar inherits ToolBar`; `ProgressBar` loading line on the
      toolbar's bottom edge; `PageDialog inherits ModalDialog`; menu and suggestions = `Raised` + `Wash` rows
      (TouchArea rows: must not take focus); settings / bookmarks / history are pages over the web page
      (`BrowserPage`, `Section`, `ToggleGroup`, `ColorSwatchRow`, `ToggleSwitch`, `LinkRow inherits PressableWash`).
      Menu stays on `MenuRow` (ThemedMenu's `MenuItemEntry` cannot express `<select>` headings / indent).
- [x] Contract: `focus-dialog` -> `show-dialog` (Rust opens the popup on a zero timer after each answer);
      `save-settings()` takes no arguments (Rust reads `settings-*`); `settings-remote-debugging`; `Ground`
      exported from `@nitium_shell`; webview placeholder / IME chip on tokens (`Raised`)
- [x] Android: minimal mechanical fix only (tokens -> `Tokens.on(Ground.x)`, Icon `colorize`, `show-dialog`,
      `save-settings()`), so the workspace compiles. Behavior and look unchanged.
- [x] `check-fast` passes; tests: core 85, settings 6, shell 2
- [x] Android full migration, option B (user, 2026-12-12: origiri-mobile is not stable yet): mobile widgets where
      they exist (`TopBar`, `Card`, `Section`, `SegmentedControl`, `SelectableRow` + long-press `ActionSheet`,
      `PillButton`, mobile `ScrollView`, `ActionSheet`/`ActionRow`), the rest on mobile tokens (`MobileField`,
      loading bar, page dialog, popup menu). No desktop `Tokens` left in the android UI.
- [x] Theme: `theme::resolve_theme` + `theme::push_to_tokens`; `BrowserHost::on_theme_applied` hook; the android
      shell pushes every applied theme into origiri-mobile (`push_mobile_color_tokens!`, exports `Theme` /
      `ThemeColors` from its app.slint)
- [x] nix dev shell: GStreamer + glib also on `LD_LIBRARY_PATH` (release binary failed on libgstplay-1.0.so.0)
- [ ] User verification: `just run` (also covers the pending checks of `servo-0.9.md`)
