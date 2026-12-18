//! Settings > Default app: add Instant Gallery to File Explorer's "Open with"
//! list (portable exe) and jump to Windows Settings > Default apps.
//!
//! `default-app-mode` on the Slint side: 0 = not registered, 1 = registered
//! (portable), 2 = installed from the Store (registered by its manifest).

use std::thread;

use crate::app::{post, App};

impl App {
    /// Push the current "Open with" state to the Settings page.
    pub fn refresh_default_app(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let mode = if self.platform.is_packaged() {
            2
        } else if std::env::current_exe().is_ok_and(|exe| self.platform.open_with_registered(&exe)) {
            1
        } else {
            0
        };
        ui.set_default_app_mode(mode);
    }

    pub fn open_with_add(&self) {
        let platform = self.platform;
        thread::spawn(move || {
            let result = std::env::current_exe()
                .map_err(anyhow::Error::from)
                .and_then(|exe| platform.register_open_with(&exe));
            post(move |app| {
                if let Err(e) = result {
                    app.show_error(format!("Couldn't add Instant Gallery to Open with: {e:#}"));
                }
                app.refresh_default_app();
            });
        });
    }

    pub fn open_with_remove(&self) {
        let platform = self.platform;
        thread::spawn(move || {
            platform.unregister_open_with();
            post(|app| app.refresh_default_app());
        });
    }

    pub fn choose_default_apps(&self) {
        let platform = self.platform;
        thread::spawn(move || {
            if let Err(e) = platform.open_default_apps_settings() {
                post(move |app| app.show_error(format!("Couldn't open Windows Settings: {e:#}")));
            }
        });
    }
}
