//! The Settings window on Linux.
//!
//! Most of it is not here: `clipo_ui::wire_persisted_settings` installs every
//! control whose whole effect is a line in `settings.json`, and that is the same
//! code the Windows shell runs. What this module adds is the handful that act on
//! the system — the theme, autostart, the capture folder, the upload test — and
//! the four it turns off, because on a Linux desktop they are not Clipo's to
//! offer:
//!
//!   - the file association lives in the installed `.desktop` entry, and an app
//!     does not rewrite its own;
//!   - shortcuts are held by the portal and rebound in system settings;
//!   - updates belong to whatever installed the binary;
//!   - click rings would need the RemoteDesktop portal, which grants full input
//!     control — for drawing a circle.

use std::cell::RefCell;

use clipo_settings::{load_settings, save_settings};
use clipo_ui::SettingsWindow;
use slint::ComponentHandle;

thread_local! {
    static SETTINGS: RefCell<Option<SettingsWindow>> = const { RefCell::new(None) };
}

/// Build the Settings window and connect it. Call once, on the UI thread.
pub fn build() -> Result<(), slint::PlatformError> {
    let sw = SettingsWindow::new()?;

    sw.set_can_associate(false);
    sw.set_can_rebind_shortcuts(false);
    sw.set_can_update(false);
    sw.set_can_highlight_clicks(clipo_platform::Capabilities::current().click_highlight);

    clipo_ui::populate_settings(&sw, &crate::capture_dir(&load_settings()));
    clipo_ui::wire_persisted_settings(&sw);

    sw.on_theme_changed(|mode| {
        let mut s = load_settings();
        s.theme_mode = mode;
        save_settings(&s);
        apply_theme(mode);
    });
    sw.on_toggle_autostart(|on| {
        let mut s = load_settings();
        s.autostart = on;
        save_settings(&s);
        // Only from an installed copy: a login entry naming a build directory
        // works until the next `cargo clean` and then fails silently at every
        // login. The setting is still remembered, and takes effect once the
        // installed binary runs.
        if clipo_platform::autostart::running_installed() {
            if let Err(e) =
                clipo_platform::autostart::set_autostart(on, &clipo_platform::autostart::installed_exec())
            {
                tracing::warn!(error = %e, "set autostart");
            }
        } else {
            tracing::info!("not running from the installed path; autostart saved but not applied");
        }
    });
    sw.on_pick_folder({
        let w = sw.as_weak();
        move || {
            // The portal's file chooser, through rfd — no toolkit, and it is the
            // dialog the rest of the desktop uses.
            let Some(dir) = rfd::FileDialog::new().pick_folder() else { return };
            let path = dir.to_string_lossy().to_string();
            let mut s = load_settings();
            s.capture_folder = Some(path.clone());
            save_settings(&s);
            if let Some(sw) = w.upgrade() {
                sw.set_capture_folder(path.into());
            }
        }
    });
    sw.on_reset_folder({
        let w = sw.as_weak();
        move || {
            let mut s = load_settings();
            s.capture_folder = None;
            save_settings(&s);
            if let Some(sw) = w.upgrade() {
                sw.set_capture_folder(
                    crate::capture_dir(&load_settings()).to_string_lossy().to_string().into(),
                );
            }
        }
    });
    sw.on_apply_upload({
        let w = sw.as_weak();
        move || {
            let Some(sw) = w.upgrade() else { return };
            let s = clipo_ui::apply_upload_fields(&sw);
            if !s.upload_ready() {
                sw.set_upload_status(6); // fields incomplete
                return;
            }
            sw.set_upload_status(7); // testing
            let wk = sw.as_weak();
            std::thread::spawn(move || {
                let result = test_upload(&s);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(sw) = wk.upgrade() else { return };
                    match result {
                        // Success closes the modal; the Storage row already shows
                        // the connected state.
                        Ok(()) => sw.set_upload_editing(false),
                        Err(e) => {
                            sw.set_upload_detail(e.into());
                            sw.set_upload_status(8); // test failed
                        }
                    }
                });
            });
        }
    });
    sw.on_reset_all(|| {
        save_settings(&clipo_settings::default_settings());
        SETTINGS.with(|cell| {
            if let Some(sw) = cell.borrow().as_ref() {
                clipo_ui::populate_settings(sw, &crate::capture_dir(&load_settings()));
            }
        });
        apply_theme(0);
    });

    apply_theme(load_settings().theme_mode);
    SETTINGS.with(|c| *c.borrow_mut() = Some(sw));
    Ok(())
}

/// Show the Settings window.
pub fn show() {
    SETTINGS.with(|cell| {
        if let Some(Err(e)) = cell.borrow().as_ref().map(SettingsWindow::show) {
            tracing::error!(error = %e, "show settings");
        }
    });
}

/// Apply a theme mode (0 system · 1 light · 2 dark) to every window.
///
/// The desktop's own preference answers mode 0, over the same bus the tray and
/// the notifications use.
fn apply_theme(mode: i32) {
    let dark = match mode {
        1 => false,
        2 => true,
        _ => clipo_platform::prefers_dark(),
    };
    crate::windows::apply_theme(dark);
    SETTINGS.with(|cell| {
        if let Some(sw) = cell.borrow().as_ref() {
            sw.global::<clipo_ui::Theme<'_>>().set_dark(dark);
        }
    });
}

/// Validate the upload config by PUTting a tiny marker object — the provider's
/// own error (NoSuchBucket, AccessDenied, …) is what the modal shows.
fn test_upload(s: &clipo_settings::Settings) -> Result<(), String> {
    let (endpoint, region) = clipo_settings::upload_location(s);
    let target = clipo_net::S3Target {
        endpoint: &endpoint,
        region: &region,
        access_key_id: &s.r2_access_key_id,
        secret_access_key: &s.r2_secret_access_key,
        bucket: &s.r2_bucket,
        public_url: &s.r2_public_url,
    };
    clipo_net::upload(&target, b"clipo connection test", "clipo-connection-test.txt", "text/plain")
        .map(|_| ())
        .map_err(|e| e.to_string())
}
