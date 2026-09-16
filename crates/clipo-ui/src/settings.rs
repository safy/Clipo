//! The Settings window's platform-free half.
//!
//! Most of what that window does is one shape: read `settings.json`, change a
//! field, write it back. That is the same decision on every system, and it was
//! sixteen copies of it living in the Windows shell — where the Linux one could
//! not reach them without writing its own sixteen.
//!
//! What is *not* here is anything that acts outside the file: autostart, the
//! file association, the folder picker, the upload test, the theme. Those differ by
//! platform and stay with the shell that owns them.

use std::path::Path;

use clipo_settings::{
    load_settings, save_settings, tray_action, tray_action_index, Settings, LANGS,
};

use slint::ComponentHandle as _;

use crate::SettingsWindow;

/// Push every persisted value into the window's controls.
///
/// `capture_dir` is passed in rather than read here because the folder is the
/// one setting whose default is the platform's (Pictures\Clipo, ~/Pictures/Clipo
/// or whatever XDG says).
pub fn populate_settings(sw: &SettingsWindow, capture_dir: &Path) {
    let s = load_settings();
    sw.set_autostart(s.autostart);
    sw.set_tray_left_click(tray_action_index(&s.tray_left_click));
    sw.set_language_idx(language_index(&s.language));
    sw.set_highlight_cursor(s.highlight_cursor);
    sw.set_rec_cursor(s.record_cursor_enabled());
    sw.set_magnifier(s.magnifier_enabled());
    sw.set_open_with_images(s.open_with_images);
    sw.set_copy_clipboard(s.copy_enabled());
    sw.set_rec_audio(s.audio_enabled());
    sw.set_rec_mic(s.capture_mic);
    sw.set_rec_fps_idx(i32::from(s.fps() == 60));
    sw.set_timer_idx(match s.timer_secs() {
        5 => 1,
        10 => 2,
        _ => 0,
    });
    sw.set_dismiss_idx(match s.dismiss_secs() {
        3 => 0,
        10 => 2,
        _ => 1,
    });
    sw.set_rec_countdown(s.recording_countdown);
    sw.set_rec_software(s.software_encoder);
    sw.set_capture_folder(capture_dir.to_string_lossy().to_string().into());
    sw.set_image_format(s.image_format);
    sw.set_upload_provider(s.upload_provider);
    sw.set_upload_configured(s.upload_ready());
    sw.set_upload_status(0);
    sw.set_s3_endpoint(s.s3_endpoint.into());
    sw.set_s3_region(s.s3_region.into());
    sw.set_r2_account_id(s.r2_account_id.into());
    sw.set_r2_access_key(s.r2_access_key_id.into());
    sw.set_r2_secret(s.r2_secret_access_key.into());
    sw.set_r2_bucket(s.r2_bucket.into());
    sw.set_r2_public_url(s.r2_public_url.into());
}

/// The index of a stored language code in the dropdown. Unknown (incl. "") → en.
#[must_use]
pub fn language_index(code: &str) -> i32 {
    LANGS
        .iter()
        .position(|&c| c == code)
        .and_then(|i| i32::try_from(i).ok())
        .unwrap_or(0)
}

/// Install every callback whose whole effect is a changed field in
/// `settings.json`.
///
/// The shell installs the rest — the ones that act on the system — and the
/// split is deliberate: a control that only persists a value belongs to no
/// platform, and having it twice is how the two ends up disagreeing about what
/// a timer of "1" means.
pub fn wire_persisted_settings(sw: &SettingsWindow) {
    /// Read, change, write. Every callback below is this with a different line
    /// in the middle.
    fn update(change: impl FnOnce(&mut Settings)) {
        let mut s = load_settings();
        change(&mut s);
        save_settings(&s);
    }

    sw.on_toggle_highlight_cursor(|on| update(|s| s.highlight_cursor = on));
    sw.on_toggle_record_cursor(|on| update(|s| s.record_cursor = Some(on)));
    sw.on_toggle_copy_clipboard(|on| update(|s| s.copy_clipboard = Some(on)));
    sw.on_toggle_magnifier(|on| update(|s| s.magnifier = Some(on)));
    sw.on_toggle_rec_audio(|on| update(|s| s.capture_audio = Some(on)));
    sw.on_toggle_rec_mic(|on| update(|s| s.capture_mic = on));
    sw.on_toggle_rec_software(|on| update(|s| s.software_encoder = on));
    sw.on_toggle_rec_countdown(|on| update(|s| s.recording_countdown = on));
    sw.on_image_format_changed(|fmt| update(|s| s.image_format = fmt));
    sw.on_provider_changed(|p| update(|s| s.upload_provider = p));
    sw.on_set_tray_left_click(|i| update(|s| s.tray_left_click = tray_action(i).to_string()));
    sw.on_set_rec_fps(|i| update(|s| s.recording_fps = if i == 1 { 60 } else { 30 }));
    sw.on_set_timer(|i| {
        update(|s| {
            s.timer_seconds = match i {
                1 => 5,
                2 => 10,
                _ => 3,
            };
        });
    });
    sw.on_set_dismiss(|i| {
        update(|s| {
            s.dismiss_seconds = match i {
                0 => 3,
                2 => 10,
                _ => 5,
            };
        });
    });
    sw.on_set_language(|i| {
        let code = LANGS
            .get(usize::try_from(i).unwrap_or(0))
            .copied()
            .unwrap_or("en");
        update(|s| s.language = code.to_string());
        // Switch the bundled translation live; open @tr strings re-render.
        if let Err(e) = slint::select_bundled_translation(code) {
            tracing::warn!(lang = %code, error = %e, "select_bundled_translation");
        }
    });
    sw.on_disconnect_upload({
        let w = sw.as_weak();
        move || {
            let Some(sw) = w.upgrade() else { return };
            update(|s| {
                s.r2_account_id.clear();
                s.r2_access_key_id.clear();
                s.r2_secret_access_key.clear();
                s.r2_bucket.clear();
                s.r2_public_url.clear();
                s.s3_endpoint.clear();
                s.s3_region.clear();
            });
            sw.set_r2_account_id(String::new().into());
            sw.set_r2_access_key(String::new().into());
            sw.set_r2_secret(String::new().into());
            sw.set_r2_bucket(String::new().into());
            sw.set_r2_public_url(String::new().into());
            sw.set_s3_endpoint(String::new().into());
            sw.set_s3_region(String::new().into());
            sw.set_upload_configured(false);
            sw.set_upload_status(5); // disconnected
        }
    });
}

/// Read the upload fields out of the window, trimmed, and persist them.
///
/// Trimming matters rather than being tidy: SigV4 signs the exact key string,
/// so a space dragged in by a paste is a signature the server will not agree
/// with, and the error it answers with says nothing about whitespace. Returns
/// the saved settings so the caller can test the connection with them.
#[must_use]
pub fn apply_upload_fields(sw: &SettingsWindow) -> Settings {
    let mut s = load_settings();
    s.upload_provider = sw.get_upload_provider();
    s.s3_endpoint = sw.get_s3_endpoint().trim().to_string();
    s.s3_region = sw.get_s3_region().trim().to_string();
    s.r2_account_id = sw.get_r2_account_id().trim().to_string();
    s.r2_access_key_id = sw.get_r2_access_key().trim().to_string();
    s.r2_secret_access_key = sw.get_r2_secret().trim().to_string();
    s.r2_bucket = sw.get_r2_bucket().trim().to_string();
    s.r2_public_url = sw.get_r2_public_url().trim().to_string();
    save_settings(&s);

    // Reflect the cleaned values back so the fields stop showing the whitespace.
    sw.set_s3_endpoint(s.s3_endpoint.clone().into());
    sw.set_s3_region(s.s3_region.clone().into());
    sw.set_r2_account_id(s.r2_account_id.clone().into());
    sw.set_r2_access_key(s.r2_access_key_id.clone().into());
    sw.set_r2_secret(s.r2_secret_access_key.clone().into());
    sw.set_r2_bucket(s.r2_bucket.clone().into());
    sw.set_r2_public_url(s.r2_public_url.clone().into());
    sw.set_upload_configured(s.upload_ready());
    s
}
