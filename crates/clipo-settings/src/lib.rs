//! The settings schema, its defaults, and its persistence.
//!
//! Split out of `src/settings.rs`, which keeps only what *acts* on a setting:
//! registering autostart, claiming a file association, verifying and installing
//! an update. Those differ per platform. The schema does not, and neither does
//! the logic around it — which is why it can be tested at all.
//!
//! # Where the files live
//!
//! Through `clipo_platform::paths`, not `dirs::data_local_dir()`. The original
//! call was correct on Windows and quietly wrong on Linux, where `dirs` maps
//! `data_local_dir` to `~/.local/share` — the *data* directory — while settings
//! belong in `~/.config`. On Windows both resolve to `%LOCALAPPDATA%\Clipo`, so
//! nothing moves there.

use std::path::{Path, PathBuf};

/// serde default for the opt-OUT boolean toggles (default ON).
const fn default_true() -> bool {
    true
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// 0 = system · 1 = light · 2 = dark.
    pub theme_mode: i32,
    // Bring-your-own-keys Cloudflare R2 upload (empty = disabled). The endpoint
    // is derived from the account id; region is always "auto" for R2.
    pub r2_account_id: String,
    pub r2_access_key_id: String,
    pub r2_secret_access_key: String,
    pub r2_bucket: String,
    pub r2_public_url: String,
    // Storage: where captures are saved (None → Pictures\Clipo) and their format.
    pub capture_folder: Option<String>,
    pub image_format: i32, // 0 PNG · 1 JPG
    // Upload provider: 0 Cloudflare R2 (account id → endpoint) · 1 generic S3
    // (explicit endpoint + region). Credentials below are shared by both.
    pub upload_provider: i32,
    pub s3_endpoint: String,
    pub s3_region: String,
    // Global-hotkey overrides keyed by action id (region/fullscreen/window/
    // record/menu). Absent → the action's default combo.
    pub shortcuts: std::collections::HashMap<String, String>,
    // General toggles. `copy_clipboard`, `autostart` and `open_with_images` are
    // opt-OUT (default ON); the rest opt-in.
    #[serde(default = "default_true")]
    pub autostart: bool,
    pub highlight_cursor: bool,    // draw click rings while recording (show_clicks)
    #[serde(default = "default_true")]
    pub open_with_images: bool,    // register the HKCU "Open with Clipo" association
    pub copy_clipboard: Option<bool>,
    // Tray-icon left-click action: "" → the all-in-one menu, which is the
    // default; otherwise "region" · "fullscreen" · "timer" · "record".
    // Right-click always opens the tray menu.
    pub tray_left_click: String,
    // Remembered window state (no UI option): the history/editor windows reopen
    // maximized or windowed as they were last left. Default false = windowed.
    pub history_maximized: bool,
    pub editor_maximized: bool,
    /// Physical desktop coordinates of the Windows floating toolbar.
    pub quick_access_position: Option<(i32, i32)>,
    // UI language (ISO-639-1: en/pt/es/fr/de/it/ja/ko/zh/ru/hi/ar). "" → en.
    pub language: String,
    // Show the zoom loupe during region selection (opt-OUT: None = on).
    pub magnifier: Option<bool>,
    // Recording options. `capture_audio` is opt-OUT (None = on).
    pub capture_audio: Option<bool>,
    pub capture_mic: bool,
    pub record_cursor: Option<bool>, // draw the mouse cursor into the video (opt-OUT)
    pub recording_fps: i32,        // 0/30 → 30 · 60 → 60
    pub recording_countdown: bool, // 3-2-1 before recording starts
    pub timer_seconds: i32,        // self-timer countdown (0 → default 3)
    pub dismiss_seconds: i32,      // post-capture panel auto-dismiss (0 → default 7)
    // Force the software H.264 encoder for recording. Auto-enabled when the GPU's
    // hardware encoder faults natively and crashes the process (see
    // encoder_sentinel_path); also user-toggleable for compatibility.
    pub software_encoder: bool,
}

impl Settings {
    /// Auto-copy every capture to the clipboard (defaults on when unset).
    #[must_use]
    pub fn copy_enabled(&self) -> bool {
        self.copy_clipboard.unwrap_or(true)
    }
    /// System-audio loopback capture (defaults on when unset).
    #[must_use]
    pub fn audio_enabled(&self) -> bool {
        self.capture_audio.unwrap_or(true)
    }
    /// Record the mouse cursor into the video (defaults on when unset).
    #[must_use]
    pub fn record_cursor_enabled(&self) -> bool {
        self.record_cursor.unwrap_or(true)
    }
    /// Show the region-selection magnifier loupe (defaults on when unset).
    #[must_use]
    pub fn magnifier_enabled(&self) -> bool {
        self.magnifier.unwrap_or(true)
    }
    /// Self-timer countdown length in seconds (defaults to 3 when unset).
    #[must_use]
    pub const fn timer_secs(&self) -> i32 {
        if self.timer_seconds <= 0 {
            3
        } else {
            self.timer_seconds
        }
    }
    /// Post-capture panel auto-dismiss in seconds (defaults to 5 when unset).
    ///
    /// The conversion is guarded by the branch above it — anything reaching it
    /// is positive — so this widens rather than reinterprets. Written with
    /// `unsigned_abs` instead of an `as` so that stays true if the guard is
    /// ever moved or removed.
    #[must_use]
    pub const fn dismiss_secs(&self) -> u64 {
        if self.dismiss_seconds <= 0 {
            5
        } else {
            self.dismiss_seconds.unsigned_abs() as u64
        }
    }
    /// Recording frame rate (30 default, 60 opt-in).
    #[must_use]
    pub const fn fps(&self) -> u32 {
        if self.recording_fps == 60 {
            60
        } else {
            30
        }
    }
    /// True once every field the active provider needs is filled.
    #[must_use]
    pub fn upload_ready(&self) -> bool {
        let creds_set = ![
            &self.r2_access_key_id,
            &self.r2_secret_access_key,
            &self.r2_bucket,
            &self.r2_public_url,
        ]
        .iter()
        .any(|f| f.is_empty());
        let loc_set = if self.upload_provider == 1 {
            !self.s3_endpoint.is_empty() && !self.s3_region.is_empty()
        } else {
            !self.r2_account_id.is_empty()
        };
        creds_set && loc_set
    }
}

/// Resolve the upload endpoint + region for the active provider.
#[must_use]
pub fn upload_location(s: &Settings) -> (String, String) {
    if s.upload_provider == 1 {
        (s.s3_endpoint.clone(), s.s3_region.clone())
    } else {
        (
            format!("https://{}.r2.cloudflarestorage.com", s.r2_account_id),
            "auto".to_string(),
        )
    }
}

/// Tray left-click actions, in the order the Settings dropdown lists them.
///
/// One table, read from both ends by [`tray_action`] and [`tray_action_index`].
/// It used to be two inline `match`es pointing opposite ways, which is the kind
/// of pair that desyncs without a symptom: the dropdown would name one action
/// and the click would perform another, and nothing fails.
///
/// Index 0 is the all-in-one menu because that is the default — an unset or
/// unrecognised value resolves to it — and a default listed third reads like
/// one choice among five rather than the one you get.
pub const TRAY_ACTIONS: [&str; 5] = ["menu", "region", "fullscreen", "timer", "record"];

/// The stored action for a dropdown index. Out of range → the default.
#[must_use]
pub fn tray_action(index: i32) -> &'static str {
    usize::try_from(index)
        .ok()
        .and_then(|i| TRAY_ACTIONS.get(i))
        .copied()
        .unwrap_or(TRAY_ACTIONS[0])
}

/// The dropdown index for a stored action. Unknown (incl. "") → the default.
#[must_use]
pub fn tray_action_index(action: &str) -> i32 {
    TRAY_ACTIONS
        .iter()
        .position(|&a| a == action)
        .and_then(|i| i32::try_from(i).ok())
        .unwrap_or(0)
}

// ─────── global hotkeys ───────

/// Action ids (index = row order in the Shortcuts tab) and their default combos.
// UI languages (ISO-639-1), in the same order as the Settings dropdown labels.
pub const LANGS: [&str; 12] = [
    "en", "pt", "es", "fr", "de", "it", "ja", "ko", "zh", "ru", "hi", "ar",
];


/// (major, minor, patch) from a semver-ish string, ignoring pre-release/build.
#[must_use]
pub fn parse_semver(v: &str) -> (u32, u32, u32) {
    let mut it = v.trim().trim_start_matches('v').split(['.', '-', '+']);
    let mut next = || it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (next(), next(), next())
}


/// path→public-URL cache (`%LOCALAPPDATA%\Clipo\uploads.json`) so re-uploading
/// the same file (e.g. again from history) just returns its known URL.
fn uploads_cache_path() -> PathBuf {
    settings_path().with_file_name("uploads.json")
}

/// Keyed by destination + path: changing the bucket/public URL misses the cache.
fn cache_key(public_url: &str, path: &Path) -> String {
    format!("{public_url}|{}", path.display())
}

/// The object key and content type a capture is uploaded under: its file name,
/// and the media type its extension implies.
///
/// Shared because both shells need exactly this pair before they can sign a
/// request, and a key derived twice is a key that can differ — the signature
/// covers it, so the two sides disagreeing is a 403 with nothing to read.
/// `None` when the path has no usable file name.
#[must_use]
pub fn upload_key(path: &Path) -> Option<(String, &'static str)> {
    let key = path.file_name().and_then(|n| n.to_str())?.to_owned();
    let ext = path.extension().and_then(std::ffi::OsStr::to_str).unwrap_or_default();
    let content_type = if ext.eq_ignore_ascii_case("mp4") {
        "video/mp4"
    } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
        "image/jpeg"
    } else if ext.eq_ignore_ascii_case("gif") {
        "image/gif"
    } else {
        "image/png"
    };
    Some((key, content_type))
}

#[must_use]
pub fn cached_upload_url(public_url: &str, path: &Path) -> Option<String> {
    let body = std::fs::read_to_string(uploads_cache_path()).ok()?;
    let map: std::collections::HashMap<String, String> = serde_json::from_str(&body).ok()?;
    map.get(&cache_key(public_url, path)).cloned()
}

pub fn remember_upload_url(public_url: &str, path: &Path, url: &str) {
    let p = uploads_cache_path();
    let mut map: std::collections::HashMap<String, String> = std::fs::read_to_string(&p)
        .ok()
        .and_then(|b| serde_json::from_str(&b).ok())
        .unwrap_or_default();
    map.insert(cache_key(public_url, path), url.to_string());
    if let Ok(json) = serde_json::to_string_pretty(&map)
        && let Err(e) = std::fs::write(&p, json) {
            tracing::warn!(error = %e, "write upload cache");
        }
}

/// A fast "already uploaded under the current bucket?" check — loads settings +
/// the cache once, then tests paths in memory. Always false when upload is unset.
pub fn uploaded_lookup() -> impl Fn(&Path) -> bool {
    let public = load_settings().r2_public_url;
    let cache: std::collections::HashMap<String, String> = std::fs::read_to_string(uploads_cache_path())
        .ok()
        .and_then(|b| serde_json::from_str(&b).ok())
        .unwrap_or_default();
    move |path: &Path| !public.is_empty() && cache.contains_key(&cache_key(&public, path))
}

/// Whether `path` has already been uploaded under the current bucket.
#[must_use]
pub fn is_uploaded(path: &Path) -> bool {
    uploaded_lookup()(path)
}

#[must_use]
pub fn settings_path() -> PathBuf {
    let dir = clipo_platform::paths::config();
    let _ = std::fs::create_dir_all(&dir);
    dir.join("settings.json")
}

/// Marker that a hardware-encoded recording is in flight. The recorder writes it
/// before touching the GPU's H.264 encoder and clears it on a clean finish; a
/// native encoder fault kills the process before the clear runs, so if this file
/// survives a launch the previous recording crashed — and we fall back to the
/// software encoder (the Chromium GPU-crash → software-fallback pattern).
#[must_use]
pub fn encoder_sentinel_path() -> PathBuf {
    settings_path().with_file_name("encoder-hw.inflight")
}


/// The as-shipped defaults — the exact state a fresh install starts in.
/// Deserializing an empty object applies every `#[serde(default)]` (the opt-OUT
/// toggles like `autostart`), which the *derived* `Settings::default()` does
/// NOT. Always use this — never `Settings::default()` — when "restore defaults"
/// must land on the same state as a clean install.
#[must_use]
pub fn default_settings() -> Settings {
    serde_json::from_str("{}").expect("default settings")
}

pub fn load_settings() -> Settings {
    std::fs::read_to_string(settings_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        // No file (fresh install) → the as-shipped defaults.
        .unwrap_or_else(default_settings)
}

pub fn save_settings(s: &Settings) {
    if let Ok(json) = serde_json::to_string_pretty(s)
        && let Err(e) = std::fs::write(settings_path(), json) {
            tracing::warn!(error = %e, "write settings");
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_install_has_the_opt_out_toggles_on() {
        // `default_settings` deserialises an empty object so every
        // `#[serde(default)]` fires. The *derived* Default does not, which is
        // the trap this function exists to avoid: "restore defaults" would
        // silently turn off autostart, clipboard copy and the magnifier.
        let fresh = default_settings();
        assert!(fresh.autostart);
        assert!(fresh.open_with_images);
        assert!(fresh.copy_enabled());
        assert!(fresh.audio_enabled());
        assert!(fresh.magnifier_enabled());
        assert!(fresh.record_cursor_enabled());
    }

    #[test]
    fn the_derived_default_is_not_the_shipped_default() {
        // Stated as a test because the difference is invisible at a call site
        // and swapping one for the other is a one-character mistake.
        assert!(default_settings().autostart);
        assert!(!Settings::default().autostart);
    }

    #[test]
    fn unset_numbers_fall_back_rather_than_being_zero() {
        let fresh = default_settings();
        assert_eq!(fresh.fps(), 30);
        assert_eq!(fresh.timer_secs(), 3);
        assert_eq!(fresh.dismiss_secs(), 5);
    }

    #[test]
    fn fps_is_thirty_unless_it_is_exactly_sixty() {
        for (given, want) in [(0, 30), (30, 30), (45, 30), (60, 60), (144, 30)] {
            let s = Settings { recording_fps: given, ..Default::default() };
            assert_eq!(s.fps(), want, "recording_fps = {given}");
        }
    }

    #[test]
    fn the_json_is_camel_case_and_round_trips() {
        let s = Settings {
            tray_left_click: "menu".into(),
            language: "pt".into(),
            recording_fps: 60,
            ..Default::default()
        };
        let json = serde_json::to_string(&s).expect("serialise");
        assert!(json.contains("\"trayLeftClick\":\"menu\""), "{json}");
        let back: Settings = serde_json::from_str(&json).expect("deserialise");
        assert_eq!(back.language, "pt");
        assert_eq!(back.fps(), 60);
    }

    #[test]
    fn an_unknown_field_does_not_discard_the_file() {
        // A settings.json written by a newer build must not reset someone's
        // preferences just because it mentions something this build has never
        // heard of.
        let s: Settings = serde_json::from_str(r#"{"language":"de","somethingNew":42}"#)
            .expect("unknown fields are ignored");
        assert_eq!(s.language, "de");
    }

    #[test]
    fn upload_is_only_ready_once_every_field_the_provider_needs_is_set() {
        let mut s = default_settings();
        assert!(!s.upload_ready(), "nothing configured");

        s.r2_access_key_id = "AK".into();
        s.r2_secret_access_key = "secret".into();
        s.r2_bucket = "shots".into();
        s.r2_public_url = "https://cdn.example.com".into();
        // R2 still needs the account id, which is what builds the endpoint.
        assert!(!s.upload_ready(), "R2 without an account id");
        s.r2_account_id = "abc123".into();
        assert!(s.upload_ready());

        // Generic S3 ignores the account id and needs endpoint + region instead.
        s.upload_provider = 1;
        s.r2_account_id.clear();
        assert!(!s.upload_ready(), "S3 without an endpoint");
        s.s3_endpoint = "https://s3.example.com".into();
        s.s3_region = "eu-west-1".into();
        assert!(s.upload_ready());
    }

    #[test]
    fn the_endpoint_is_derived_for_r2_and_taken_verbatim_for_s3() {
        let mut s = default_settings();
        s.r2_account_id = "abc123".into();
        let (endpoint, region) = upload_location(&s);
        assert_eq!(endpoint, "https://abc123.r2.cloudflarestorage.com");
        assert_eq!(region, "auto", "R2 has exactly one region");

        s.upload_provider = 1;
        s.s3_endpoint = "https://s3.example.com".into();
        s.s3_region = "eu-west-1".into();
        assert_eq!(
            upload_location(&s),
            ("https://s3.example.com".into(), "eu-west-1".into())
        );
    }

    #[test]
    fn semver_compares_by_number_and_not_by_text() {
        assert_eq!(parse_semver("1.2.3"), (1, 2, 3));
        assert_eq!(parse_semver("v1.2.3"), (1, 2, 3));
        assert_eq!(parse_semver("1.2.3-beta.1+build"), (1, 2, 3));
        assert_eq!(parse_semver("2.0"), (2, 0, 0));
        assert_eq!(parse_semver("not a version"), (0, 0, 0));
        // The case that decides whether an update is offered at all, and the
        // one a string comparison gets wrong.
        assert!(parse_semver("1.10.0") > parse_semver("1.9.0"));
        assert!(parse_semver("1.0.1") > parse_semver("1.0.0"));
    }

    #[test]
    fn the_language_table_matches_the_dropdown_it_indexes() {
        assert_eq!(LANGS.len(), 12);
        assert_eq!(LANGS[0], "en", "the first entry is the fallback");
        let unique: std::collections::HashSet<_> = LANGS.iter().collect();
        assert_eq!(unique.len(), LANGS.len(), "a duplicate would shift the dropdown");
    }

    #[test]
    fn the_files_sit_beside_each_other_under_the_config_directory() {
        let settings = settings_path();
        assert_eq!(settings.file_name().unwrap(), "settings.json");
        // The sentinel and the upload cache are addressed relative to it, so a
        // change to one must move all three together.
        assert_eq!(settings.parent(), encoder_sentinel_path().parent());
        assert_eq!(settings.parent(), Some(clipo_platform::paths::config().as_path()));
    }
}
