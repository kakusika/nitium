#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

use nitium_webview::ServoBrowser;

/// Usage: `nitium [URL...]`. Each argument is opened in its own tab; without arguments
/// the previous session (or the home page) is opened.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    nitium_desktop_shell::run(
        cli_args,
        Box::new(|config, on_event| Ok(Box::new(ServoBrowser::new(config, on_event)?))),
    )
}
