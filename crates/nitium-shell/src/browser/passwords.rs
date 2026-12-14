//! Built-in Bitwarden / Vaultwarden password manager controller for [`BrowserApp`].

use std::rc::Rc;
use std::sync::Arc;

use nitium_passwords::{
    PasswordError, PasswordVault, TwoFactorProvider, VaultStatus, build_autofill_script,
};
use slint::{Global, ModelRc, SharedString, VecModel};

use crate::{PasswordItem, PasswordsLogic};

use super::BrowserApp;

impl BrowserApp {
    pub(super) fn init_passwords_ui(&self) {
        let Some(pw_ui) = self.passwords_ui() else {
            return;
        };
        let vault = self.vault.lock().unwrap_or_else(|e| e.into_inner());
        let page_url = self
            .current_page_url
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        refresh_passwords_ui(&pw_ui, &vault, &page_url);
    }

    pub(super) fn refresh_passwords_for_url(&self, url: &str) {
        {
            let mut slot = self
                .current_page_url
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if *slot != url {
                *slot = url.to_string();
            }
        }
        let Some(pw_ui) = self.passwords_ui() else {
            return;
        };
        if let Ok(vault) = self.vault.try_lock() {
            refresh_passwords_ui(&pw_ui, &vault, url);
        }
    }

    pub(super) fn toggle_passwords_popover(&self) {
        let Some(pw_ui) = self.passwords_ui() else {
            return;
        };
        let open = !pw_ui.get_popover_open();
        pw_ui.set_popover_open(open);
        if open {
            pw_ui.set_error_message(SharedString::default());
            pw_ui.set_notice_message(SharedString::default());
            if let Ok(vault) = self.vault.try_lock() {
                let page_url = self
                    .current_page_url
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                refresh_passwords_ui(&pw_ui, &vault, &page_url);
            }
        }
    }

    pub(super) fn passwords_login(&self, server_url: &str, email: &str, master_password: &str) {
        let Some(pw_ui) = self.passwords_ui() else {
            return;
        };
        if pw_ui.get_busy() {
            return;
        }
        pw_ui.set_busy(true);
        pw_ui.set_error_message(SharedString::default());
        pw_ui.set_notice_message(SharedString::default());

        let vault = Arc::clone(&self.vault);
        let page_url = Arc::clone(&self.current_page_url);
        let weak_ui = pw_ui.as_weak();
        let server = server_url.to_string();
        let email = email.to_string();
        let password = master_password.to_string();

        std::thread::spawn(move || {
            let outcome = {
                let mut guard = vault.lock().unwrap_or_else(|e| e.into_inner());
                guard.login(&server, &email, &password)
            };
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak_ui.upgrade() else {
                    return;
                };
                ui.set_busy(false);
                ui.set_master_password(SharedString::default());
                match outcome {
                    Ok(count) => {
                        ui.set_notice_message(format!("Synced {count} logins").into());
                        let guard = vault.lock().unwrap_or_else(|e| e.into_inner());
                        let url = page_url.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        refresh_passwords_ui(&ui, &guard, &url);
                    }
                    Err(PasswordError::TwoFactorRequired { providers }) => {
                        let chosen = providers
                            .first()
                            .copied()
                            .unwrap_or(TwoFactorProvider::Authenticator);
                        ui.set_two_factor_provider(chosen.code() as i32);
                        ui.set_two_factor_label(chosen.label().into());
                        ui.set_two_factor_code(SharedString::default());
                        ui.set_status("needs-2fa".into());
                    }
                    Err(err) => {
                        ui.set_error_message(err.to_string().into());
                    }
                }
            });
        });
    }

    pub(super) fn passwords_submit_two_factor(&self, provider_code: i32, code: &str) {
        let Some(pw_ui) = self.passwords_ui() else {
            return;
        };
        if pw_ui.get_busy() {
            return;
        }
        pw_ui.set_busy(true);
        pw_ui.set_error_message(SharedString::default());

        let vault = Arc::clone(&self.vault);
        let page_url = Arc::clone(&self.current_page_url);
        let weak_ui = pw_ui.as_weak();
        let provider = TwoFactorProvider::from_code(provider_code.max(0) as u32);
        let code = code.to_string();

        std::thread::spawn(move || {
            let outcome = {
                let mut guard = vault.lock().unwrap_or_else(|e| e.into_inner());
                guard.submit_two_factor(provider, &code)
            };
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak_ui.upgrade() else {
                    return;
                };
                ui.set_busy(false);
                ui.set_two_factor_code(SharedString::default());
                match outcome {
                    Ok(count) => {
                        ui.set_notice_message(format!("Synced {count} logins").into());
                        let guard = vault.lock().unwrap_or_else(|e| e.into_inner());
                        let url = page_url.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        refresh_passwords_ui(&ui, &guard, &url);
                    }
                    Err(err) => {
                        ui.set_error_message(err.to_string().into());
                    }
                }
            });
        });
    }

    pub(super) fn passwords_cancel_two_factor(&self) {
        let Some(pw_ui) = self.passwords_ui() else {
            return;
        };
        {
            let mut guard = self.vault.lock().unwrap_or_else(|e| e.into_inner());
            guard.lock();
        }
        pw_ui.set_two_factor_code(SharedString::default());
        pw_ui.set_error_message(SharedString::default());
        let guard = self.vault.lock().unwrap_or_else(|e| e.into_inner());
        let url = self
            .current_page_url
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        refresh_passwords_ui(&pw_ui, &guard, &url);
    }

    pub(super) fn passwords_unlock(&self, master_password: &str) {
        let Some(pw_ui) = self.passwords_ui() else {
            return;
        };
        if pw_ui.get_busy() {
            return;
        }
        pw_ui.set_busy(true);
        pw_ui.set_error_message(SharedString::default());
        pw_ui.set_notice_message(SharedString::default());

        let vault = Arc::clone(&self.vault);
        let page_url = Arc::clone(&self.current_page_url);
        let weak_ui = pw_ui.as_weak();
        let password = master_password.to_string();

        std::thread::spawn(move || {
            let outcome = {
                let mut guard = vault.lock().unwrap_or_else(|e| e.into_inner());
                guard.unlock(&password)
            };
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak_ui.upgrade() else {
                    return;
                };
                ui.set_busy(false);
                ui.set_master_password(SharedString::default());
                match outcome {
                    Ok(_) => {
                        let guard = vault.lock().unwrap_or_else(|e| e.into_inner());
                        let url = page_url.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        refresh_passwords_ui(&ui, &guard, &url);
                    }
                    Err(err) => {
                        ui.set_error_message(err.to_string().into());
                    }
                }
            });
        });
    }

    pub(super) fn passwords_sync(&self) {
        let Some(pw_ui) = self.passwords_ui() else {
            return;
        };
        if pw_ui.get_busy() {
            return;
        }
        pw_ui.set_busy(true);
        pw_ui.set_error_message(SharedString::default());

        let vault = Arc::clone(&self.vault);
        let page_url = Arc::clone(&self.current_page_url);
        let weak_ui = pw_ui.as_weak();

        std::thread::spawn(move || {
            let outcome = {
                let mut guard = vault.lock().unwrap_or_else(|e| e.into_inner());
                guard.sync()
            };
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak_ui.upgrade() else {
                    return;
                };
                ui.set_busy(false);
                match outcome {
                    Ok(count) => {
                        ui.set_notice_message(format!("Synced {count} logins").into());
                        let guard = vault.lock().unwrap_or_else(|e| e.into_inner());
                        let url = page_url.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        refresh_passwords_ui(&ui, &guard, &url);
                    }
                    Err(err) => {
                        ui.set_error_message(err.to_string().into());
                    }
                }
            });
        });
    }

    pub(super) fn passwords_lock(&self) {
        let Some(pw_ui) = self.passwords_ui() else {
            return;
        };
        let mut guard = self.vault.lock().unwrap_or_else(|e| e.into_inner());
        guard.lock();
        pw_ui.set_search_query(SharedString::default());
        pw_ui.set_notice_message(SharedString::default());
        pw_ui.set_error_message(SharedString::default());
        let url = self
            .current_page_url
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        refresh_passwords_ui(&pw_ui, &guard, &url);
    }

    pub(super) fn passwords_logout(&self) {
        let Some(pw_ui) = self.passwords_ui() else {
            return;
        };
        let mut guard = self.vault.lock().unwrap_or_else(|e| e.into_inner());
        guard.logout();
        pw_ui.set_search_query(SharedString::default());
        pw_ui.set_master_password(SharedString::default());
        pw_ui.set_notice_message(SharedString::default());
        pw_ui.set_error_message(SharedString::default());
        let url = self
            .current_page_url
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        refresh_passwords_ui(&pw_ui, &guard, &url);
    }

    pub(super) fn passwords_search(&self, query: &str) {
        let Some(pw_ui) = self.passwords_ui() else {
            return;
        };
        pw_ui.set_search_query(query.into());
        if let Ok(guard) = self.vault.try_lock() {
            let url = self
                .current_page_url
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            refresh_passwords_ui(&pw_ui, &guard, &url);
        }
    }

    pub(super) fn passwords_autofill(&self, id: &str) {
        let creds = {
            let guard = self.vault.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .get_login(id)
                .map(|item| (item.username.clone(), item.password.clone()))
        };
        let Some((username, password)) = creds else {
            return;
        };
        let script = build_autofill_script(&username, &password);
        if let Some(engine) = self.engine.borrow().as_ref() {
            engine.evaluate_script(&script, Box::new(|_| {}));
        }
        if let Some(pw_ui) = self.passwords_ui() {
            pw_ui.set_popover_open(false);
        }
    }

    pub(super) fn passwords_copy_username(&self, id: &str) {
        let val = {
            let guard = self.vault.lock().unwrap_or_else(|e| e.into_inner());
            guard.get_login(id).map(|item| item.username.clone())
        };
        if let Some(text) = val {
            self.host.copy_text(&text);
            if let Some(pw_ui) = self.passwords_ui() {
                pw_ui.set_notice_message("Username copied".into());
            }
        }
    }

    pub(super) fn passwords_copy_password(&self, id: &str) {
        let val = {
            let guard = self.vault.lock().unwrap_or_else(|e| e.into_inner());
            guard.get_login(id).map(|item| item.password.clone())
        };
        if let Some(text) = val {
            self.host.copy_text(&text);
            if let Some(pw_ui) = self.passwords_ui() {
                pw_ui.set_notice_message("Password copied".into());
            }
        }
    }

    pub(super) fn passwords_copy_totp(&self, id: &str) {
        let code = {
            let guard = self.vault.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .get_login(id)
                .and_then(|item| item.current_totp().map(|t| t.code))
        };
        if let Some(text) = code {
            self.host.copy_text(&text);
            if let Some(pw_ui) = self.passwords_ui() {
                pw_ui.set_notice_message(format!("TOTP {text} copied").into());
            }
        }
    }
}

fn refresh_passwords_ui(ui: &PasswordsLogic<'_>, vault: &PasswordVault, page_url: &str) {
    match vault.status() {
        VaultStatus::LoggedOut => {
            ui.set_status("logged-out".into());
            ui.set_match_count(0);
            ui.set_items(ModelRc::from(Rc::new(VecModel::<PasswordItem>::default())));
        }
        VaultStatus::Locked { server_url, email } => {
            ui.set_status("locked".into());
            ui.set_server_url(server_url.into());
            ui.set_email(email.into());
            ui.set_match_count(0);
            ui.set_items(ModelRc::from(Rc::new(VecModel::<PasswordItem>::default())));
        }
        VaultStatus::Unlocked {
            server_url, email, ..
        } => {
            ui.set_status("unlocked".into());
            ui.set_server_url(server_url.into());
            ui.set_email(email.into());

            let matched = vault.matching_logins(page_url);
            ui.set_match_count(matched.len() as i32);

            let query = ui.get_search_query().to_string();
            let rows: Vec<PasswordItem> = if query.trim().is_empty() {
                // Show site matches first, then up to 40 remaining items for quick browsing.
                let mut out = Vec::new();
                for item in &matched {
                    out.push(to_password_row(item, true));
                }
                let matched_ids: std::collections::HashSet<&str> =
                    matched.iter().map(|i| i.id.as_str()).collect();
                for item in vault.search_logins("").into_iter().take(60) {
                    if !matched_ids.contains(item.id.as_str()) {
                        out.push(to_password_row(item, false));
                    }
                }
                out
            } else {
                vault
                    .search_logins(&query)
                    .into_iter()
                    .take(60)
                    .map(|item| to_password_row(item, item.matches_url(page_url)))
                    .collect()
            };

            ui.set_items(ModelRc::from(Rc::new(VecModel::from(rows))));
        }
    }
}

fn to_password_row(item: &nitium_passwords::LoginItem, matched_site: bool) -> PasswordItem {
    let totp = item.current_totp();
    PasswordItem {
        id: item.id.clone().into(),
        name: item.name.clone().into(),
        username: item.username.clone().into(),
        has_totp: item.totp_secret.is_some(),
        totp_code: totp.map(|t| t.code).unwrap_or_default().into(),
        matched_site,
    }
}
