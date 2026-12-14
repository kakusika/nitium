//! Lazily initialized OS clipboard handle shared across CEF UI callbacks and responders.

use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone, Default)]
pub(crate) struct SharedClipboard(Rc<RefCell<Option<arboard::Clipboard>>>);

impl SharedClipboard {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn with_clipboard<R>(&self, f: impl FnOnce(&mut arboard::Clipboard) -> R) -> Option<R> {
        let mut guard = self.0.borrow_mut();
        if guard.is_none() {
            match arboard::Clipboard::new() {
                Ok(cb) => *guard = Some(cb),
                Err(err) => {
                    eprintln!("nitium-webview-cef: failed to open clipboard: {err}");
                    return None;
                }
            }
        }
        guard.as_mut().map(f)
    }

    pub(crate) fn read(&self) -> Option<String> {
        self.with_clipboard(|cb| match cb.get_text() {
            Ok(text) => Some(text),
            Err(arboard::Error::ContentNotAvailable) => None,
            Err(err) => {
                eprintln!("nitium-webview-cef: clipboard read failed: {err}");
                None
            }
        })
        .flatten()
    }

    pub(crate) fn write(&self, text: &str) {
        self.with_clipboard(|cb| {
            if let Err(err) = cb.set_text(text.to_owned()) {
                eprintln!("nitium-webview-cef: clipboard write failed: {err}");
            }
        });
    }
}
