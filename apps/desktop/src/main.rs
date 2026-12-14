#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(all(feature = "servo", feature = "cef"))]
compile_error!("Enable only one engine feature at a time: `servo` or `cef`");

#[cfg(not(any(feature = "servo", feature = "cef")))]
compile_error!("Enable an engine feature: `servo` (default) or `cef`");

/// Usage: `nitium [URL...]`. Each argument is opened in its own tab; without arguments
/// the previous session (or the home page) is opened.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    // CEF re-executes this binary for renderer/GPU/utility subprocesses.
    // This probe MUST run before Slint, winit, wgpu, or any thread pool starts.
    #[cfg(feature = "cef")]
    if let Some(exit_code) = nitium_webview_cef::try_run_subprocess()? {
        std::process::exit(exit_code);
    }

    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    nitium_desktop_shell::run(
        cli_args,
        Box::new(|config, on_event| {
            #[cfg(feature = "cef")]
            {
                Ok(Box::new(nitium_webview_cef::CefBrowser::new(config, on_event)?))
            }
            #[cfg(feature = "servo")]
            {
                Ok(Box::new(nitium_webview::ServoBrowser::new(config, on_event)?))
            }
        }),
    )
}
