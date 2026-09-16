//! User settings: JSON persistence, upload/update helpers, autostart and the
//! "open images with Clipo" file association.
use crate::{copy_text, upload};
use std::path::Path;

// The schema, its defaults and its persistence moved to clipo-settings, which
// builds on any OS and carries the tests. What is left here is what *acts* on a
// setting — autostart, the file association, the signed self-update — and those
// are Win32 to the core. Re-exported wholesale so `settings::…` call sites
// throughout the app are untouched by the move.
pub use clipo_settings::*;


// ─────── update check + self-update ───────

/// The release feed: a small JSON manifest published with each GitHub release.
/// Schema: `{ version, platforms: { "windows-x86_64": { url, signature } } }`,
/// where `signature` is the raw minisign `.minisig` text for the new `clipo.exe`.
pub const UPDATE_FEED: &str = "https://github.com/0hgawa/Clipo/releases/latest/download/latest.json";

/// minisign public key (the base64 key line) the downloaded `clipo.exe` must be
/// signed with. The matching secret key (`.keys/clipo.key`) signs it at release
/// time (see installer/build.ps1). A tampered or unsigned download is rejected
/// before it ever replaces the running binary.
const UPDATE_PUBKEY: &str = "RWQVALBm0h7qFoqFzRiHilRh0PZodqrBZKlPcF6SJg/nTuhSStmOIMzP";

/// A newer release: version, the new `clipo.exe` URL, and its minisign
/// signature — all that's needed to download, verify and swap it in.
#[derive(Clone)]
pub struct UpdateInfo {
    pub version: String,
    url: String,
    signature: String,
}

/// Check the release feed; `Some(UpdateInfo)` when a newer build is published.
/// Blocking — call from a worker thread.
pub fn check_update_blocking() -> Result<Option<UpdateInfo>, String> {
    let body = upload::get(UPDATE_FEED).map_err(|e| e.to_string())?;
    let json: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let version = json.get("version").and_then(|v| v.as_str()).ok_or("no version in feed")?;
    if parse_semver(version) <= parse_semver(env!("CARGO_PKG_VERSION")) {
        return Ok(None);
    }
    let plat = json.pointer("/platforms/windows-x86_64").ok_or("no windows-x86_64 in feed")?;
    let url = plat.get("url").and_then(|v| v.as_str()).ok_or("no url in feed")?;
    let signature = plat.get("signature").and_then(|v| v.as_str()).ok_or("no signature in feed")?;
    Ok(Some(UpdateInfo {
        version: version.to_owned(),
        url: url.to_owned(),
        signature: signature.to_owned(),
    }))
}

/// Download the new `clipo.exe`, verify its minisign signature against the
/// embedded public key, and swap it in for the running executable in place (the
/// per-user install dir is writable without elevation). The caller then
/// relaunches and exits so the new image takes over. Only the app binary is
/// fetched — the ffmpeg sidecar and shortcuts the first-run installer placed are
/// left untouched. Blocking — call from a worker thread.
pub fn download_and_apply_update(info: &UpdateInfo) -> Result<(), String> {
    let bytes = upload::download(&info.url).map_err(|e| e.to_string())?;
    verify_signature(&bytes, &info.signature)?;
    let staged = std::env::temp_dir().join("clipo-update.exe");
    std::fs::write(&staged, &bytes).map_err(|e| format!("write update: {e}"))?;
    self_replace::self_replace(&staged).map_err(|e| format!("replace executable: {e}"))?;
    let _ = std::fs::remove_file(&staged);
    Ok(())
}

/// Reject a download whose minisign signature doesn't match the embedded key.
fn verify_signature(bytes: &[u8], signature: &str) -> Result<(), String> {
    use minisign_verify::{PublicKey, Signature};
    let pk = PublicKey::from_base64(UPDATE_PUBKEY).map_err(|e| format!("public key: {e}"))?;
    let sig = Signature::decode(signature).map_err(|e| format!("signature: {e}"))?;
    pk.verify(bytes, &sig, false)
        .map_err(|_| "signature does not match — refusing to install the download".to_owned())
}


/// Re-copy the cached public URL for `path` (no network). Returns false if the
/// capture hasn't been uploaded under the current bucket.
pub fn copy_uploaded_link(path: &Path) -> bool {
    let s = load_settings();
    cached_upload_url(&s.r2_public_url, path).is_some_and(|url| {
        copy_text(&url);
        true
    })
}

/// Upload `path` to the user's R2 bucket (blocking; call off the UI thread).
/// On success copies the public URL to the clipboard and returns it. A cache
/// hit skips the network entirely.
pub fn upload_capture_blocking(s: &Settings, path: &Path) -> Result<String, String> {
    if let Some(url) = cached_upload_url(&s.r2_public_url, path) {
        copy_text(&url);
        return Ok(url);
    }
    let (endpoint, region) = upload_location(s);
    let key = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("invalid capture path")?
        .to_owned();
    let ext = path
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or_default();
    let content_type = if ext.eq_ignore_ascii_case("mp4") {
        "video/mp4"
    } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
        "image/jpeg"
    } else if ext.eq_ignore_ascii_case("gif") {
        "image/gif"
    } else {
        "image/png"
    };
    let bytes = std::fs::read(path).map_err(|e| format!("read: {e}"))?;
    let target = upload::S3Target {
        endpoint: &endpoint,
        region: &region,
        access_key_id: &s.r2_access_key_id,
        secret_access_key: &s.r2_secret_access_key,
        bucket: &s.r2_bucket,
        public_url: &s.r2_public_url,
    };
    let url = upload::upload(&target, &bytes, &key, content_type).map_err(|e| e.to_string())?;
    copy_text(&url);
    remember_upload_url(&s.r2_public_url, path, &url);
    Ok(url)
}

/// Validate the upload config by PUTting a tiny marker object — surfaces the
/// exact provider error (NoSuchBucket, AccessDenied, …). Blocking.
pub fn test_upload_blocking(s: &Settings) -> Result<(), String> {
    let (endpoint, region) = upload_location(s);
    let target = upload::S3Target {
        endpoint: &endpoint,
        region: &region,
        access_key_id: &s.r2_access_key_id,
        secret_access_key: &s.r2_secret_access_key,
        bucket: &s.r2_bucket,
        public_url: &s.r2_public_url,
    };
    upload::upload(&target, b"clipo connection test", "clipo-connection-test.txt", "text/plain")
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Register/unregister "Clipo" under HKCU…\Run so it launches at login.
pub fn set_autostart(enabled: bool) {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE};
    let hkcu = winreg::RegKey::predef(HKEY_CURRENT_USER);
    let Ok(run) = hkcu.open_subkey_with_flags(
        r"Software\Microsoft\Windows\CurrentVersion\Run",
        KEY_SET_VALUE | KEY_QUERY_VALUE,
    ) else {
        return;
    };
    if enabled {
        if let Ok(exe) = std::env::current_exe() {
            // `--startup` marks the login launch so `main()` stays silent in the
            // tray instead of popping the capture menu (a bare launch does).
            if let Err(e) = run.set_value("Clipo", &format!("\"{}\" --startup", exe.display())) {
                tracing::warn!(error = %e, "enable autostart");
            }
        }
    } else if let Err(e) = run.delete_value("Clipo") {
        tracing::warn!(error = %e, "disable autostart");
    }
}

/// The per-user switch behind Settings → Accessibility → Keyboard → "Use the
/// Print screen key to open Snipping Tool". It is not a hotkey registration —
/// the shell acts on the key above hotkey dispatch — so an app cannot win it by
/// registering first, only by turning this off.
const SNIPPING_KEY: &str = r"Control Panel\Keyboard";
const SNIPPING_VALUE: &str = "PrintScreenKeyForSnippingEnabled";

/// Whether Windows will swallow Print Screen before any hotkey sees it.
///
/// Absent means *on*: measured on 24H2 (build 26100), where the value does not
/// exist and Print Screen still opens the Snipping Tool. So the test is `!= 0`
/// rather than `== 1`, and a missing key or value reads as taken.
#[must_use]
pub fn print_screen_taken_by_windows() -> bool {
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(SNIPPING_KEY)
        .and_then(|k| k.get_value::<u32, _>(SNIPPING_VALUE))
        .ok()
        .is_none_or(|v| v != 0)
}

/// Hand Print Screen back to whoever registers it as a hotkey. HKCU, no admin,
/// and the user can flip it back in the same Windows page it came from.
pub fn release_print_screen() {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
    let hkcu = winreg::RegKey::predef(HKEY_CURRENT_USER);
    if let Err(e) = hkcu
        .open_subkey_with_flags(SNIPPING_KEY, KEY_SET_VALUE)
        .and_then(|k| k.set_value(SNIPPING_VALUE, &0u32))
    {
        tracing::warn!(error = %e, "release Print Screen");
    }
}

/// Image extensions Clipo offers to open. Per-user (HKCU), reversible, no admin.
pub const ASSOC_EXTS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "bmp"];
pub const ASSOC_PROGID: &str = "Clipo.Image";

/// Add/remove the HKCU "Open with Clipo" association (a ProgID + OpenWithProgids
/// entries). Doesn't hijack the system default — Clipo just appears in "Open with".
pub fn set_image_association(enabled: bool) {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
    let hkcu = winreg::RegKey::predef(HKEY_CURRENT_USER);
    if enabled {
        let Ok(exe) = std::env::current_exe() else { return };
        let exe = exe.display().to_string();
        if let Ok((k, _)) = hkcu.create_subkey(format!(r"Software\Classes\{ASSOC_PROGID}")) {
            let _ = k.set_value("", &"Clipo Image");
        }
        if let Ok((k, _)) = hkcu.create_subkey(format!(r"Software\Classes\{ASSOC_PROGID}\DefaultIcon")) {
            // Document-style image icon embedded as resource id 2 (see app.rc).
            let _ = k.set_value("", &format!("\"{exe}\",-2"));
        }
        if let Ok((k, _)) = hkcu.create_subkey(format!(r"Software\Classes\{ASSOC_PROGID}\shell\open\command")) {
            let _ = k.set_value("", &format!("\"{exe}\" \"%1\""));
        }
        for ext in ASSOC_EXTS {
            if let Ok((k, _)) = hkcu.create_subkey(format!(r"Software\Classes\.{ext}\OpenWithProgids")) {
                let _ = k.set_value(ASSOC_PROGID, &"");
            }
        }
    } else {
        for ext in ASSOC_EXTS {
            if let Ok(k) = hkcu.open_subkey_with_flags(format!(r"Software\Classes\.{ext}\OpenWithProgids"), KEY_SET_VALUE) {
                let _ = k.delete_value(ASSOC_PROGID);
            }
        }
        let _ = hkcu.delete_subkey_all(format!(r"Software\Classes\{ASSOC_PROGID}"));
    }
    // Tell Explorer the associations changed so the "Open with" entry appears /
    // disappears immediately instead of after the shell next re-reads.
    // SAFETY: SHCNE_ASSOCCHANGED carries no item pointers (both are None).
    unsafe {
        windows::Win32::UI::Shell::SHChangeNotify(
            windows::Win32::UI::Shell::SHCNE_ASSOCCHANGED,
            windows::Win32::UI::Shell::SHCNF_IDLIST,
            None,
            None,
        );
    }
}

