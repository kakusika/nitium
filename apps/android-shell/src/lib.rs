//! Android Slint UI shell for Nitium.

use slint::ComponentHandle;

pub use nitium_shell::{
    BrowserApp, BrowserEvent, BrowserHost, ControlId, DeviceRect, DialogKind, DialogOwner,
    EngineConfig, EngineFactory, ImeAction, MenuEntry, PageDialog, PageMenu, PageSelect,
    SelectChoice, TabId, WebEngine,
};

slint::include_modules!();

impl nitium_shell::ShellWindow for AppWindow {
    fn invoke_focus_address(&self) {
        AppWindow::invoke_focus_address(self);
    }
    fn invoke_focus_content(&self) {
        AppWindow::invoke_focus_content(self);
    }
    fn invoke_show_dialog(&self) {
        AppWindow::invoke_show_dialog(self);
    }
    fn invoke_show_color_picker(&self) {
        AppWindow::invoke_show_color_picker(self);
    }
    fn invoke_focus_find(&self) {
        AppWindow::invoke_focus_find(self);
    }
}

/// Runs the Nitium Android application with the provided [`EngineFactory`].
pub fn run(
    cli_args: Vec<String>,
    engine_factory: EngineFactory,
) -> Result<(), Box<dyn std::error::Error>> {
    let app = AppWindow::new()?;
    let browser = nitium_shell::attach_window(&app, cli_args, engine_factory, |host, weak| {
        // The origiri-mobile widgets have their own palette: give them the browser's theme.
        host.on_theme_applied(move |theme, _is_dark| {
            if let Some(a) = weak.upgrade() {
                origiri_mobile::push_mobile_color_tokens!(
                    a.global::<ThemeColors>(),
                    a.global::<Theme>(),
                    theme.colors,
                    nitium_shell::theme::color
                );
            }
        })
    });

    let run_result = app.run();
    browser.save_all();
    run_result?;
    Ok(())
}
