//! Desktop Slint UI shell for Nitium.

use std::path::PathBuf;

use slint::ComponentHandle;

pub use nitium_shell::{
    BrowserApp, BrowserEvent, ControlId, DeviceRect, DialogKind, DialogOwner, EngineConfig,
    EngineFactory, FileRequest, ImeAction, MenuEntry, PageDialog, PageMenu, PageSelect,
    SelectChoice, TabId, WebEngine,
};

slint::include_modules!();

/// Runs the Nitium desktop application with the provided [`EngineFactory`].
pub fn run(
    cli_args: Vec<String>,
    engine_factory: EngineFactory,
) -> Result<(), Box<dyn std::error::Error>> {
    let app = AppWindow::new()?;
    let weak = app.as_weak();
    let host = nitium_shell::BrowserHost::new(
        {
            let weak = weak.clone();
            move || weak.upgrade().map_or(1.0, |a| a.window().scale_factor())
        },
        {
            let weak = weak.clone();
            move || {
                if let Some(a) = weak.upgrade() {
                    a.window().request_redraw();
                }
            }
        },
    )
    .on_pick_files({
        let weak = weak.clone();
        move |request, done| pick_files(weak.clone(), request, done)
    });
    let browser = BrowserApp::install(
        host,
        app.global::<nitium_shell::BrowserLogic>(),
        app.global::<nitium_shell::WebviewLogic>(),
        app.global::<nitium_shell::Tokens>(),
        cli_args,
        engine_factory,
    );

    {
        let weak = app.as_weak();
        let logic = app.global::<nitium_shell::BrowserLogic>();
        let w = weak.clone();
        logic.on_focus_address(move || {
            if let Some(app) = w.upgrade() {
                app.invoke_focus_address();
            }
        });
        let w = weak.clone();
        logic.on_focus_content(move || {
            if let Some(app) = w.upgrade() {
                app.invoke_focus_content();
            }
        });
        let w = weak.clone();
        logic.on_show_dialog(move || {
            if let Some(app) = w.upgrade() {
                app.invoke_show_dialog();
            }
        });
        let w = weak.clone();
        logic.on_show_color_picker(move || {
            if let Some(app) = w.upgrade() {
                app.invoke_show_color_picker();
            }
        });
        let w = weak.clone();
        logic.on_focus_find(move || {
            if let Some(app) = w.upgrade() {
                app.invoke_focus_find();
            }
        });
    }

    {
        let browser = browser.clone();
        let _ = app.window().set_rendering_notifier(move |rendering, api| {
            browser.on_rendering_notifier(&rendering, api);
        });
    }

    app.run()?;
    browser.save_all();
    Ok(())
}

/// Asks for files (or folders) with the desktop's own dialog, modal to the window, and
/// hands the chosen paths to `done` (none if the user cancelled).
fn pick_files(
    window: slint::Weak<AppWindow>,
    request: FileRequest,
    done: Box<dyn FnOnce(Vec<PathBuf>)>,
) {
    let mut dialog = rfd::AsyncFileDialog::new();
    if let Some(app) = window.upgrade() {
        dialog = dialog.set_parent(&app.window().window_handle());
    }
    if !request.extensions.is_empty() && !request.directories {
        dialog = dialog.add_filter("Accepted files", &request.extensions);
    }
    let chosen = async move {
        let handles = match (request.directories, request.multiple) {
            (true, true) => dialog.pick_folders().await,
            (true, false) => dialog.pick_folder().await.map(|handle| vec![handle]),
            (false, true) => dialog.pick_files().await,
            (false, false) => dialog.pick_file().await.map(|handle| vec![handle]),
        };
        let paths = handles
            .unwrap_or_default()
            .iter()
            .map(|handle| handle.path().to_path_buf())
            .collect();
        done(paths);
    };
    if let Err(err) = slint::spawn_local(chosen) {
        eprintln!("nitium: cannot open the file dialog: {err}");
    }
}
