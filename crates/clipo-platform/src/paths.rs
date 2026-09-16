//! Where things live.
//!
//! Windows keeps one folder per app under `%LOCALAPPDATA%` and puts everything
//! in it. Linux splits by *purpose*: configuration, cached data you can delete,
//! and user documents each have their own root, and the split is a convention
//! users rely on — a backup tool that skips the cache is only correct if the
//! cache is where it should be.
//!
//! That difference is a real trap here rather than a formality. The Windows
//! code reaches for `data_local_dir()` for `settings.json`, which is right
//! there and wrong on Linux: `dirs` maps it to `~/.local/share`, the *data*
//! directory. Settings belong in `~/.config`. Getting this wrong does not fail
//! — it just quietly scatters files where nobody looks for them.

use std::path::PathBuf;

/// Folder captures are saved to by default.
///
/// The user can override it, so this is only the fallback — but the fallback
/// is what almost everyone gets.
#[must_use]
pub fn captures() -> PathBuf {
    dirs::picture_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("Clipo")
}

/// Settings and anything else that is precious and small.
///
/// `%LOCALAPPDATA%\Clipo` on Windows, `~/.config/clipo` on Linux. Losing this
/// loses the user's preferences, so it is never the cache directory.
#[must_use]
pub fn config() -> PathBuf {
    #[cfg(windows)]
    let base = dirs::data_local_dir();
    #[cfg(not(windows))]
    let base = dirs::config_dir();
    base.unwrap_or_else(std::env::temp_dir).join(APP_DIR)
}

/// Thumbnails and anything else that can be regenerated.
///
/// `~/.cache/clipo` on Linux, where a cleaner is allowed to delete it — which
/// is why nothing irreplaceable goes here. On Windows it shares the config
/// folder, matching where the app already puts its thumbs.
#[must_use]
pub fn cache() -> PathBuf {
    #[cfg(windows)]
    let base = dirs::data_local_dir();
    #[cfg(not(windows))]
    let base = dirs::cache_dir();
    base.unwrap_or_else(std::env::temp_dir).join(APP_DIR)
}

/// Lowercase on Linux, where directory names under a dotfile root are
/// conventionally lowercase; capitalised on Windows, where `%LOCALAPPDATA%`
/// entries are vendor- or product-named.
#[cfg(windows)]
const APP_DIR: &str = "Clipo";
#[cfg(not(windows))]
const APP_DIR: &str = "clipo";

/// A capture filename: `clipo-<unix-millis>.<ext>`.
///
/// Milliseconds rather than a formatted date because it sorts correctly as
/// text, never collides within a session, and carries no locale.
#[must_use]
pub fn capture_name(ext: &str) -> String {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("clipo-{ms}.{ext}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_and_cache_are_the_same_on_windows_and_split_on_linux() {
        // The whole point of the module: Windows keeps one folder, Linux does
        // not, and a shared implementation would silently pick one convention.
        if cfg!(windows) {
            assert_eq!(config(), cache());
        } else {
            assert_ne!(config(), cache());
        }
    }

    #[test]
    fn config_is_not_the_data_directory_on_linux() {
        // The specific bug this module exists to prevent: settings.json landing
        // in ~/.local/share because data_local_dir() was the obvious call.
        if let Some(data) = dirs::data_local_dir().filter(|_| !cfg!(windows)) {
            assert!(
                !config().starts_with(&data),
                "settings must not live under the data directory: {}",
                config().display()
            );
        }
    }

    #[test]
    fn every_path_ends_in_an_app_folder() {
        for path in [captures(), config(), cache()] {
            let last = path.file_name().and_then(|s| s.to_str()).unwrap_or_default();
            assert!(
                last.eq_ignore_ascii_case("clipo"),
                "{} should end in an app folder",
                path.display()
            );
        }
    }

    #[test]
    fn capture_names_sort_chronologically_and_do_not_collide() {
        let a = capture_name("png");
        std::thread::sleep(std::time::Duration::from_millis(2));
        let b = capture_name("png");
        assert!(a.starts_with("clipo-"), "{a}");
        // The extension is ours, not user input, so the exact bytes are the
        // thing under test — not a case-insensitive match on a filename.
        assert!(std::path::Path::new(&a).extension().is_some_and(|e| e == "png"), "{a}");
        assert_ne!(a, b);
        // Text ordering must match time ordering, which is why this is millis
        // and not a formatted date.
        assert!(a < b, "{a} should sort before {b}");
    }
}
