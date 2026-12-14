// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: MIT

use std::cell::Cell;
use std::rc::Rc;

use euclid::Scale;
use slint::language::{KeyEvent, PointerEvent, PointerScrollEvent};
use smol::channel;
use winit::dpi::PhysicalSize;

use servo::{
    CompositionEvent, CompositionState, DevicePoint, ImeEvent, InputEvent, JSValue, Preferences,
    ServoBuilder, Theme, WebViewBuilder,
};

use crate::{
    adapter::SlintServoAdapter,
    delegate::{EngineDelegate, TabDelegate},
    event::{BrowserEvent, EngineConfig, ImeAction, TabId},
    events_utils::{
        convert_slint_key_event_to_servo_input_event,
        convert_slint_pointer_event_to_servo_input_event,
        convert_slint_scroll_event_to_servo_input_event, parse_servo_url,
    },
    rendering_context::try_create_gpu_context,
    waker::Waker,
};

/// A multi-tab web browser powered by the Servo engine.
///
/// All tabs share one Servo instance and one rendering context. Exactly one tab is
/// *active* (visible and receiving input); input and navigation methods act on it.
pub struct ServoBrowser {
    adapter: Rc<SlintServoAdapter>,
    delegate: Rc<TabDelegate>,
    scale_factor: Cell<f32>,
    dark_mode: Cell<bool>,
}

impl ServoBrowser {
    /// Creates and initializes the browser engine. No tab is open yet; call [`Self::open_tab`].
    pub fn new(
        config: EngineConfig,
        on_event: impl Fn(BrowserEvent) + 'static,
    ) -> Result<Self, String> {
        let EngineConfig {
            device,
            queue,
            viewport_width,
            viewport_height,
            scale_factor,
            dark_mode,
            remote_debugging,
            ..
        } = config;
        let _ = rustls::crypto::ring::default_provider().install_default();

        let (waker_sender, waker_receiver) = channel::unbounded::<()>();

        let adapter = Rc::new(SlintServoAdapter::new(
            waker_sender,
            waker_receiver,
            device,
            queue,
            on_event,
        ));

        let physical_width = (viewport_width * scale_factor).max(1.0) as u32;
        let physical_height = (viewport_height * scale_factor).max(1.0) as u32;
        let physical_size = PhysicalSize::new(physical_width, physical_height);

        let rendering_adapter =
            try_create_gpu_context(adapter.wgpu_device(), adapter.wgpu_queue(), physical_size)
                .ok_or_else(|| "Failed to create GPU context".to_string())?;

        let preferences = Preferences {
            devtools_server_enabled: remote_debugging,
            // Pages still need the user's permission for each request.
            dom_geolocation_enabled: true,
            ..Preferences::default()
        };
        let waker = Waker::new(adapter.waker_sender());
        let servo = ServoBuilder::default()
            .preferences(preferences)
            .event_loop_waker(Box::new(waker))
            .build();
        servo.set_delegate(Rc::new(EngineDelegate::new(adapter.clone())));

        adapter.set_inner(servo, Rc::new(rendering_adapter));

        Self::spin_servo_event_loop(adapter.clone());

        Ok(Self {
            delegate: Rc::new(TabDelegate::new(adapter.clone())),
            adapter,
            scale_factor: Cell::new(scale_factor),
            dark_mode: Cell::new(dark_mode),
        })
    }

    // -- Tabs ---------------------------------------------------------------

    /// Opens a new tab loading `url`, an absolute URL (see `nitium_core::input::resolve`).
    /// The tab is activated when `activate` is true or when it is the only tab.
    pub fn open_tab(&self, url: &str, activate: bool) -> TabId {
        let rendering_context = self.adapter.rendering_adapter().get_rendering_context();
        let scale = Scale::new(self.scale_factor.get());
        let webview = {
            let servo = self.adapter.servo();
            WebViewBuilder::new(&servo, rendering_context)
                .url(parse_servo_url(url).into_url())
                .delegate(self.delegate.clone())
                .hidpi_scale_factor(scale)
                .build()
        };
        webview.notify_theme_change(self.theme());
        let should_activate = activate || self.adapter.active_tab().is_none();
        if !should_activate {
            webview.set_focused(false);
        }
        let tab = self.adapter.register_tab(webview);
        if should_activate {
            self.activate_tab(tab);
        }
        tab
    }

    /// Closes a tab. If it was the active tab no tab is active afterwards; the caller
    /// is expected to activate a successor.
    pub fn close_tab(&self, tab: TabId) {
        // Dropping the last handle destroys the page.
        drop(self.adapter.unregister_tab(tab));
    }

    /// Makes `tab` the visible tab that receives input.
    pub fn activate_tab(&self, tab: TabId) {
        let Some(next) = self.adapter.webview_of(tab) else {
            return;
        };
        if let Some(previous) = self.adapter.active_webview() {
            if previous.id() == next.id() {
                return;
            }
            previous.set_focused(false);
            previous.hide();
        }
        self.adapter.set_active_tab(Some(tab));
        next.show();
        next.set_focused(true);
    }

    pub fn active_tab(&self) -> Option<TabId> {
        self.adapter.active_tab()
    }

    // -- Navigation (active tab) --------------------------------------------

    pub fn load_url(&self, url: &str) {
        if let Some(webview) = self.adapter.active_webview() {
            webview.load(parse_servo_url(url).into_url());
        }
    }

    pub fn go_back(&self) {
        if let Some(webview) = self.adapter.active_webview() {
            webview.go_back(1);
        }
    }

    pub fn go_forward(&self) {
        if let Some(webview) = self.adapter.active_webview() {
            webview.go_forward(1);
        }
    }

    pub fn reload(&self) {
        if let Some(webview) = self.adapter.active_webview() {
            webview.reload();
        }
    }

    // -- Appearance ---------------------------------------------------------

    pub fn set_theme(&self, dark_mode: bool) {
        self.dark_mode.set(dark_mode);
        let theme = self.theme();
        for tab in self.adapter.tab_ids() {
            if let Some(webview) = self.adapter.webview_of(tab) {
                webview.notify_theme_change(theme);
            }
        }
    }

    /// Resizes the viewport. The size is in **physical** pixels.
    pub fn resize(&self, physical_width: f32, physical_height: f32, scale_factor: f32) {
        self.scale_factor.set(scale_factor);
        let physical_width = physical_width.max(1.0) as u32;
        let physical_height = physical_height.max(1.0) as u32;
        // All tabs share one rendering context, so resizing any one resizes them all.
        let mut resized = false;
        for tab in self.adapter.tab_ids() {
            if let Some(webview) = self.adapter.webview_of(tab) {
                webview.set_hidpi_scale_factor(Scale::new(scale_factor));
                if !resized {
                    webview.resize(PhysicalSize::new(physical_width, physical_height));
                    resized = true;
                }
            }
        }
    }

    // -- Input (active tab) -------------------------------------------------

    /// Sends a wheel event at `(x, y)` (physical pixels). The page receives it as a DOM
    /// `wheel` event, and the engine scrolls unless the page cancels it.
    pub fn handle_wheel(&self, event: &PointerScrollEvent, x: f32, y: f32) {
        let Some(webview) = self.adapter.active_webview() else {
            return;
        };
        let point = DevicePoint::new(x, y);
        let input_event = convert_slint_scroll_event_to_servo_input_event(
            event,
            point.into(),
            self.scale_factor.get(),
        );
        webview.notify_input_event(input_event);
    }

    pub fn handle_pointer(&self, event: &PointerEvent, x: f32, y: f32) {
        let Some(webview) = self.adapter.active_webview() else {
            return;
        };
        let point = DevicePoint::new(x, y);
        let input_event = convert_slint_pointer_event_to_servo_input_event(event, point.into());
        webview.notify_input_event(input_event);
    }

    pub fn handle_key_event(&self, event: &KeyEvent, is_pressed: bool) {
        let Some(webview) = self.adapter.active_webview() else {
            return;
        };
        let input_event = convert_slint_key_event_to_servo_input_event(event, is_pressed);
        webview.notify_input_event(input_event);
    }

    // -- Input method (active tab) ---------------------------------------------

    /// Delivers an input-method step to the page's focused text field.
    pub fn ime(&self, action: &ImeAction) {
        let Some(webview) = self.adapter.active_webview() else {
            return;
        };
        let composition = |state, data: &str| {
            ImeEvent::Composition(CompositionEvent {
                state,
                data: data.to_string(),
            })
        };
        let event = match action {
            ImeAction::Start => composition(CompositionState::Start, ""),
            ImeAction::Update(text) => composition(CompositionState::Update, text),
            ImeAction::End(text) => composition(CompositionState::End, text),
            ImeAction::Insert(text) => ImeEvent::Commit(text.clone()),
        };
        webview.notify_input_event(InputEvent::Ime(event));
    }

    // -- Zoom and scripting (active tab) -----------------------------------------

    /// Sets the page zoom (1.0 = 100%); the engine clamps it to a sane range.
    pub fn set_zoom(&self, zoom: f32) {
        if let Some(webview) = self.adapter.active_webview() {
            webview.set_page_zoom(zoom);
        }
    }

    pub fn zoom(&self) -> f32 {
        self.adapter
            .active_webview()
            .map_or(1.0, |webview| webview.page_zoom())
    }

    /// Runs `script` in the active tab. `on_result` receives the script's value if it is
    /// a string, and `None` if it is anything else or the script failed (or there is no tab).
    pub fn evaluate_script(&self, script: &str, on_result: impl FnOnce(Option<String>) + 'static) {
        let Some(webview) = self.adapter.active_webview() else {
            on_result(None);
            return;
        };
        webview.evaluate_javascript(script, move |result| {
            on_result(match result {
                Ok(JSValue::String(text)) => Some(text),
                _ => None,
            });
        });
    }

    fn theme(&self) -> Theme {
        if self.dark_mode.get() {
            Theme::Dark
        } else {
            Theme::Light
        }
    }

    fn spin_servo_event_loop(state: Rc<SlintServoAdapter>) {
        let state_weak = Rc::downgrade(&state);

        slint::spawn_local(async move {
            loop {
                let state = match state_weak.upgrade() {
                    Some(s) => s,
                    None => break,
                };

                let _ = state.waker_receiver().recv().await;
                state.servo().spin_event_loop();
            }
        })
        .expect("Failed to spawn servo event loop task");
    }

    /// Clears cookies, local/session storage, and network cache.
    pub fn clear_browsing_data(&self) {
        let servo = self.adapter.servo();
        servo.site_data_manager().clear_cookies(None);
        servo
            .site_data_manager()
            .clear_site_data(&[], servo::StorageType::all());
        servo.network_manager().clear_cache();
    }
}

impl nitium_webview::WebEngine for ServoBrowser {
    fn open_tab(&self, url: &str, activate: bool) -> TabId {
        Self::open_tab(self, url, activate)
    }

    fn close_tab(&self, tab: TabId) {
        Self::close_tab(self, tab)
    }

    fn activate_tab(&self, tab: TabId) {
        Self::activate_tab(self, tab)
    }

    fn load_url(&self, url: &str) {
        Self::load_url(self, url)
    }

    fn go_back(&self) {
        Self::go_back(self)
    }

    fn go_forward(&self) {
        Self::go_forward(self)
    }

    fn reload(&self) {
        Self::reload(self)
    }

    fn set_theme(&self, dark_mode: bool) {
        Self::set_theme(self, dark_mode)
    }

    fn resize(&self, physical_width: f32, physical_height: f32, scale_factor: f32) {
        Self::resize(self, physical_width, physical_height, scale_factor)
    }

    fn handle_wheel(&self, event: &PointerScrollEvent, x: f32, y: f32) {
        Self::handle_wheel(self, event, x, y)
    }

    fn handle_pointer(&self, event: &PointerEvent, x: f32, y: f32) {
        Self::handle_pointer(self, event, x, y)
    }

    fn handle_key_event(&self, event: &KeyEvent, is_pressed: bool) {
        Self::handle_key_event(self, event, is_pressed)
    }

    fn ime(&self, action: &ImeAction) {
        Self::ime(self, action)
    }

    fn set_zoom(&self, zoom: f32) {
        Self::set_zoom(self, zoom)
    }

    fn zoom(&self) -> f32 {
        Self::zoom(self)
    }

    fn evaluate_script(&self, script: &str, on_result: Box<dyn FnOnce(Option<String>)>) {
        Self::evaluate_script(self, script, on_result)
    }

    fn clear_browsing_data(&self) {
        Self::clear_browsing_data(self);
    }
}
