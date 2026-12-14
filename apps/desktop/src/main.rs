#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(not(any(feature = "servo", feature = "cef")))]
compile_error!("Enable an engine feature: `cef` (default) or `servo`");

/// Usage: `nitium [URL...]`. Each argument is opened in its own tab; without arguments
/// the previous session (or the home page) is opened.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    // CEF re-executes this binary for renderer/GPU/utility subprocesses.
    // This probe MUST run before Slint, winit, wgpu, or any thread pool starts.
    // When `--features servo` is explicitly enabled alongside default `cef`, Servo takes precedence.
    #[cfg(all(feature = "cef", not(feature = "servo")))]
    if let Some(exit_code) = nitium_webview_cef::try_run_subprocess()? {
        std::process::exit(exit_code);
    }

    let cli_args: Vec<String> = std::env::args().skip(1).collect();

    // If another Nitium instance is already running for this profile, hand the URLs off to
    // it so it opens a new window instead of colliding on the CEF profile lock.
    if nitium_desktop_shell::try_forward_to_running_instance(&cli_args) {
        return Ok(());
    }

    #[cfg(feature = "servo")]
    {
        nitium_desktop_shell::run(
            cli_args,
            Box::new(|config, on_event| {
                Ok(Box::new(nitium_webview_servo::ServoBrowser::new(
                    config, on_event,
                )?))
            }),
        )
    }

    #[cfg(all(feature = "cef", not(feature = "servo")))]
    {
        nitium_desktop_shell::run_with_wgpu(
            cli_args,
            nitium_webview_cef::wgpu_configuration(),
            Box::new(|config, on_event| {
                Ok(Box::new(nitium_webview_cef::CefBrowser::new(
                    config, on_event,
                )?))
            }),
        )
    }
}
