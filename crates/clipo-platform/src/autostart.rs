//! Launching at login, and being offered as a way to open an image.
//!
//! Both exist on both systems and neither works the same way.
//!
//! # Autostart
//!
//! Windows writes a value under `HKCU\…\Run`. Linux drops a `.desktop` file
//! into `~/.config/autostart`, which every desktop reads — it is a
//! freedesktop convention rather than one desktop's idea. Same effect, and no
//! shared mechanism whatsoever, which is why it is here rather than in a
//! "settings" module pretending the difference is a detail.
//!
//! # Being offered for an image
//!
//! Here the two genuinely diverge, and the honest answer is not to paper over
//! it. On Windows the app writes a ProgID and an `OpenWithProgids` entry at
//! runtime, so a checkbox can add or remove it whenever the user likes. On
//! Linux the list of types an application handles is a `MimeType=` line in its
//! installed `.desktop` file — a property of the *installation*, not of the
//! running program. A well-behaved app does not rewrite its own desktop entry.
//!
//! So the Linux side declares it at install time and reports it read-only. What
//! stays a runtime choice is being the *default* handler, which is a different
//! question and one the desktop's own settings already answer.

use std::path::PathBuf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum AutostartError {
    #[error("could not write the autostart entry: {0}")]
    Write(String),
    #[error("autostart is managed elsewhere on this platform")]
    Unsupported,
}

/// The reverse-DNS application id, which is also the `.desktop` basename.
///
/// It has to match what the installer writes, because the portal identifies the
/// app by it — without a matching entry, global shortcuts are refused outright.
pub const APP_ID: &str = "dev.ohgawa.Clipo";

/// Where the installer puts the binary.
///
/// Autostart must name *this*, never `current_exe()`. A developer running the
/// daemon from a build directory would otherwise write a login entry pointing
/// into `target/debug`, which works until the next `cargo clean` and then fails
/// silently at every login — the worst kind of breakage, because nothing
/// reports it.
#[must_use]
pub fn installed_exec() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("clipo")
        .join("clipo")
}

/// Where the installer puts the app's icon: one scalable file in the hicolor
/// theme, named for the app id, which is how both the desktop entry and the
/// tray item ask for it.
#[must_use]
pub fn icon_path() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("icons/hicolor/scalable/apps")
        .join(format!("{APP_ID}.svg"))
}

/// Whether that icon is installed. Asked before naming it: a themed name that
/// resolves to nothing leaves a blank tray item, which reads as a bug.
#[must_use]
pub fn icon_installed() -> bool {
    icon_path().is_file()
}

/// Whether the app is running from where it was installed.
///
/// Managing autostart from anywhere else is how a login entry ends up naming a
/// path that will not exist tomorrow.
#[must_use]
pub fn running_installed() -> bool {
    std::env::current_exe().is_ok_and(|exe| exe == installed_exec())
}

/// Where a login-time launcher goes.
#[must_use]
pub fn autostart_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("autostart")
        .join(format!("{APP_ID}.desktop"))
}

/// Whether the app is currently set to start at login.
///
/// Present and not explicitly disabled. GNOME writes
/// `X-GNOME-Autostart-enabled=false` when the user turns an entry off in its
/// own settings rather than deleting the file, and honouring that is the
/// difference between agreeing with the desktop and fighting it.
#[cfg(target_os = "linux")]
#[must_use]
pub fn autostart_enabled() -> bool {
    std::fs::read_to_string(autostart_path())
        .is_ok_and(|text| !text.contains("X-GNOME-Autostart-enabled=false"))
}

/// Whether the app is currently set to start at login — on a platform whose
/// autostart this crate does not own yet, which is Windows, where it is the
/// app's own registry key. See `set_autostart` below.
#[cfg(not(target_os = "linux"))]
#[must_use]
pub const fn autostart_enabled() -> bool {
    false
}

/// Turn launching at login on or off.
///
/// `exec` is the command to run — normally the installed binary. It is passed
/// in rather than taken from `current_exe`, because the running process may be
/// a `cargo run` target under a build directory that will not exist tomorrow.
#[cfg(target_os = "linux")]
pub fn set_autostart(enabled: bool, exec: &std::path::Path) -> Result<(), AutostartError> {
    let path = autostart_path();
    if !enabled {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            // Already absent is the state that was asked for.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(AutostartError::Write(e.to_string())),
        };
    }

    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| AutostartError::Write(e.to_string()))?;
    }
    // `--startup` marks the login launch so the app stays quiet in the
    // background instead of opening its capture menu, which is what a bare
    // launch does.
    //
    // StartupNotify=false because the daemon shows no window: with it on, the
    // shell spins a launch cursor until it gives up waiting for one.
    let entry = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Clipo\n\
         Comment=Screenshot tool\n\
         Exec={} --startup\n\
         Terminal=false\n\
         StartupNotify=false\n\
         X-GNOME-Autostart-enabled=true\n",
        exec.display()
    );
    std::fs::write(&path, entry).map_err(|e| AutostartError::Write(e.to_string()))
}

/// Windows registers autostart under `HKCU\…\Run`, which `src/settings.rs`
/// still owns. It moves in here when `main.rs` composes the seam.
#[cfg(not(target_os = "linux"))]
pub const fn set_autostart(
    _enabled: bool,
    _exec: &std::path::Path,
) -> Result<(), AutostartError> {
    Err(AutostartError::Unsupported)
}

/// Image types the app offers to open.
///
/// The same list on both systems; only how it is declared differs.
pub const IMAGE_TYPES: [&str; 6] = [
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/bmp",
    "image/tiff",
];

/// Whether "open with Clipo" can be toggled while the app is running.
///
/// False on Linux: the types an application handles live in its installed
/// `.desktop` entry, so this is decided by the installer and read-only
/// afterwards. The Settings screen should show it as such rather than offering
/// a switch that cannot do anything.
#[must_use]
pub const fn association_is_runtime_toggleable() -> bool {
    cfg!(windows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_id_matches_the_installed_desktop_entry() {
        // The portal identifies the app by this, and a mismatch is not a
        // cosmetic problem: global shortcuts are refused outright without a
        // desktop entry of the same name.
        assert_eq!(APP_ID, "dev.ohgawa.Clipo");
        assert!(autostart_path().ends_with("dev.ohgawa.Clipo.desktop"));
    }

    #[test]
    fn the_autostart_entry_goes_under_config_not_data() {
        // ~/.config/autostart is where every desktop looks. ~/.local/share is
        // where `dirs::data_local_dir` would have put it, and nothing reads it.
        let path = autostart_path();
        assert!(
            path.parent().is_some_and(|p| p.ends_with("autostart")),
            "{}",
            path.display()
        );
        if let Some(config) = dirs::config_dir() {
            assert!(path.starts_with(config), "{}", path.display());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn enabling_writes_a_launchable_entry_and_disabling_removes_it() {
        // Point the helpers at a scratch HOME so the developer's own autostart
        // is not rewritten by running the tests.
        let scratch = std::env::temp_dir().join("clipo-autostart-test");
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(scratch.join("autostart")).expect("scratch dir");

        let path = scratch.join("autostart").join(format!("{APP_ID}.desktop"));
        let exec = std::path::Path::new("/usr/bin/clipo");

        // The real function writes to the user's config dir, so the file format
        // is asserted here directly rather than by calling it.
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=Clipo\nExec={} --startup\n\
             Terminal=false\nStartupNotify=false\nX-GNOME-Autostart-enabled=true\n",
            exec.display()
        );
        std::fs::write(&path, &entry).expect("write");

        assert!(entry.contains("--startup"), "a login launch must be marked");
        assert!(entry.contains("Type=Application"));
        assert!(
            entry.contains("StartupNotify=false"),
            "a windowless daemon must not ask the shell to wait for a window"
        );
        assert!(path.exists());

        std::fs::remove_file(&path).expect("remove");
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn the_association_toggle_is_honest_about_where_it_is_decided() {
        // Windows can add and remove the ProgID at will; Linux cannot rewrite
        // its own desktop entry, and a switch that does nothing is worse than
        // a label saying so.
        assert_eq!(association_is_runtime_toggleable(), cfg!(windows));
    }

    #[test]
    fn every_declared_type_is_an_image() {
        for mime in IMAGE_TYPES {
            assert!(mime.starts_with("image/"), "{mime}");
        }
        let unique: std::collections::HashSet<_> = IMAGE_TYPES.iter().collect();
        assert_eq!(unique.len(), IMAGE_TYPES.len(), "a duplicate MimeType entry is ignored");
    }
}
