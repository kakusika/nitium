#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(app: slint::android::AndroidApp) {
    let _base = app
        .internal_data_path()
        .expect("the app has private storage");
    slint::android::init(app).expect("initialize the Android backend");

    let cli_args = Vec::new();
    if let Err(e) = nitium_android_shell::run(
        cli_args,
        Box::new(|config, on_event| {
            Ok(Box::new(nitium_webview_servo::ServoBrowser::new(config, on_event)?))
        }),
    ) {
        eprintln!("nitium-android: error running app: {e}");
    }
}
