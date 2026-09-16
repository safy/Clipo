//! The platform seam: one vocabulary, two implementations.
//!
//! This crate is where "capture the screen" stops meaning "call DXGI" and
//! starts meaning something each OS answers its own way. The rule that shapes
//! it is that **the seam is coarse**: it names what the user asked for, not how
//! the pixels move. [`GrabTarget::InteractiveWindow`] says "let them pick a
//! window and give me the result" — on Windows that is the app's own enumerated
//! list, on Linux the compositor's picker, because a Wayland client may not see
//! other windows at all. The whole difference is absorbed here rather than
//! leaking into the app.
//!
//! The criterion is narrower than it first looks, and it was narrowed by
//! building this: only what changes *owner* belongs behind the seam. Region
//! selection looked like it qualified and does not — both systems draw that UI
//! themselves — so it lives in `clipo-selection` and the app composes it.
//!
//! The rule matters most where it is least visible. A finer seam — a
//! `FrameSource` trait yielding frames — would read naturally and would be a
//! serious mistake: PipeWire hands out DMA-BUF handles that can go straight
//! into a VA-API encoder without ever touching system memory, and forcing them
//! through a shared CPU-side buffer type would cost roughly 2 GB/s of pointless
//! GPU→CPU download at 4K60. So single frames cross this boundary (a screenshot
//! is one copy, and nobody cares) and recordings never do: the platform owns
//! that pipeline end to end.
//!
//! Measured on GNOME Shell 50.4 / Wayland, the Linux grab path costs 52-66 ms
//! for the whole chain built from scratch — session, source selection, start,
//! PipeWire remote, pipeline, first buffer. That number is why there is no warm
//! session or cached stream in here: an earlier design kept one alive to
//! amortise a latency that turned out not to exist, at the cost of leaving the
//! compositor's "your screen is being shared" indicator lit permanently.

use clipo_core::Rect;
use thiserror::Error;

pub mod autostart;
mod clipboard;
mod desktop;
pub mod gif;
pub mod paths;
#[cfg(target_os = "linux")]
mod rt;
mod shortcuts;
#[cfg(target_os = "linux")]
mod recorder;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

pub use clipboard::{bgra_to_rgba, copy_image, copy_text, rgba_to_bgra, Clipboard, ClipboardError};
pub use desktop::{notify, tray_support, NotifyError, TraySupport};
/// The desktop's appearance preference. Linux only: on Windows the shell reads
/// the same answer out of the registry, and owns that code.
#[cfg(target_os = "linux")]
pub use desktop::prefers_dark;
pub use shortcuts::{bind as bind_shortcuts, Bound, ShortcutError, ShortcutSpec};
#[cfg(target_os = "linux")]
pub use recorder::{is_playable, RecordConfig, RecordError, Recorder};
#[cfg(target_os = "linux")]
pub use linux::Screens;
#[cfg(windows)]
pub use windows::Screens;

/// Identifies a monitor. Opaque on purpose: it is an `HMONITOR`-derived index
/// on Windows and a portal-chosen node on Linux, and neither survives a
/// reboot, so it is never persisted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScreenId(pub u32);

/// A monitor, as the platform describes it.
#[derive(Debug, Clone)]
pub struct ScreenInfo {
    pub id: ScreenId,
    /// Position and size in the virtual desktop, in physical pixels.
    pub bounds: Rect,
    /// Physical pixels per logical pixel. 2.0 on a HiDPI display at 200%.
    pub scale: f64,
    pub primary: bool,
}

/// What the user asked to capture.
///
/// # Why region selection is not in here
///
/// The first draft had an `InteractiveRegion` variant, on the theory that
/// "let the user drag a rectangle" is a platform concern. Building the Linux
/// backend showed it is not. Both systems draw that selection UI *themselves* —
/// today a layered GDI window on Windows, a fullscreen Slint window on Linux —
/// so what differs is the rendering technology, not who owns the interaction.
/// Putting it behind the seam would have meant two implementations of one
/// feature with no shared logic, and a platform crate that depends on the UI
/// toolkit.
///
/// Region selection is composed by the app instead: grab a frozen frame with
/// [`GrabTarget::FullVirtual`], draw the overlay over it, then `clipo_image::crop`
/// the result. One selection UI, one code path, and the platform stays out of it.
///
/// [`GrabTarget::InteractiveWindow`] stays because it is genuinely different:
/// *who owns the picker* changes. Windows enumerates windows and draws its own
/// list; Wayland forbids a client from seeing other windows at all, so the
/// compositor shows its picker and hands back what the user chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrabTarget {
    /// Everything the app is permitted to see, as one frame.
    FullVirtual,
    /// One monitor, whole.
    Screen(ScreenId),
    /// A known rectangle — no UI. See the platform's docs for which coordinate
    /// space it is measured in; they differ, and it matters.
    Region(Rect),
    /// Let the user pick a window, then capture it.
    InteractiveWindow,
}

#[derive(Debug, Error)]
pub enum GrabError {
    /// The user dismissed a picker or a permission prompt. Not a failure —
    /// callers should fall silent rather than showing an error.
    #[error("cancelled by the user")]
    Cancelled,
    /// The OS refused, or a permission was revoked and must be asked again.
    #[error("permission denied: {0}")]
    Denied(String),
    /// This target has no implementation on this platform yet.
    #[error("{0} is not implemented on this platform yet")]
    Unsupported(&'static str),
    #[error("capture failed: {0}")]
    Failed(String),
}

/// What this build can actually do, so the UI can stop promising what it
/// cannot deliver.
///
/// Slint reads these as globals and hides or relabels rows. That is why this
/// exists at all: without it, the alternative is `#[cfg]` scattered through the
/// `.slint` files, or — worse — a Settings screen offering a shortcut-rebinding
/// UI on a platform where the compositor owns the bindings.
// Five independent yes/no facts about the host, each answered by a different
// subsystem. Bundling them into sub-structs to satisfy the lint would invent
// groupings the platform does not have, and every call site would still name
// the same five flags.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy)]
pub struct Capabilities {
    /// Click rings can be drawn into a recording. Needs global mouse-button
    /// state, which Wayland does not expose outside the RemoteDesktop portal —
    /// and that grants full input control, which is wildly disproportionate for
    /// drawing a circle.
    pub click_highlight: bool,
    /// The app can enumerate windows and draw its own picker with titles and
    /// icons. False wherever the compositor owns that list.
    pub own_window_picker: bool,
    /// Shortcuts can be rebound inside the app. False where they are declared
    /// to a portal and the user rebinds them in system settings.
    pub in_app_rebind: bool,
    /// The app can place its own windows at exact coordinates. False on
    /// xdg-shell without layer-shell, where a toast becomes a notification.
    pub precise_placement: bool,
    /// The app can replace its own binary. False for packaged builds, where
    /// the package manager owns updates.
    pub self_update: bool,
    /// Clipboard contents outlive the process.
    ///
    /// Windows copies the bytes into the system clipboard, so a capture stays
    /// pasteable after the app quits. Wayland's clipboard is a *promise* served
    /// by the owning client: quitting empties it unless a clipboard manager
    /// happens to be running to take over, and a stock GNOME install has none.
    /// It matters little for a tray app that stays running, and a great deal
    /// for "copy, then quit".
    pub clipboard_outlives_process: bool,
}

impl Capabilities {
    #[must_use]
    pub const fn current() -> Self {
        Self {
            click_highlight: cfg!(windows),
            own_window_picker: cfg!(windows),
            in_app_rebind: cfg!(windows),
            precise_placement: cfg!(windows),
            self_update: cfg!(windows),
            clipboard_outlives_process: cfg!(windows),
        }
    }
}

/// Somewhere to keep a portal restore token across runs.
///
/// The platform layer has no business knowing about `settings.json`, and the
/// settings layer has no business knowing what a restore token is, so they meet
/// here. Unused on Windows, where capture needs no consent at all.
///
/// **Tokens are single-use.** Every session hands back a fresh one that must
/// replace the stored one; keeping the old token means the next launch prompts
/// again. [`Screens::grab`] calls [`save`](TokenStore::save) on every success
/// for exactly that reason.
pub trait TokenStore: Send + Sync {
    fn load(&self) -> Option<String>;
    fn save(&self, token: &str);
}

/// A [`TokenStore`] that forgets everything, for tests and for Windows.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoTokenStore;

impl TokenStore for NoTokenStore {
    fn load(&self) -> Option<String> {
        None
    }
    fn save(&self, _token: &str) {}
}

/// A [`TokenStore`] backed by a file. The token is not a secret — it grants
/// nothing on its own, and the portal validates it against the app identity —
/// so a plain file is enough.
pub struct FileTokenStore(pub std::path::PathBuf);

impl TokenStore for FileTokenStore {
    fn load(&self) -> Option<String> {
        std::fs::read_to_string(&self.0)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }

    fn save(&self, token: &str) {
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(&self.0, token) {
            tracing::warn!(path = %self.0.display(), error = %e, "save restore token");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_describe_this_build_not_a_wish() {
        let c = Capabilities::current();
        // The point of the struct is that these differ per platform; asserting
        // the actual values would just restate cfg!(windows). What must hold is
        // that they agree with each other about which world we are in.
        assert_eq!(c.click_highlight, c.own_window_picker);
        assert_eq!(c.in_app_rebind, c.precise_placement);
        assert_eq!(c.click_highlight, cfg!(windows));
        assert_eq!(c.clipboard_outlives_process, cfg!(windows));
    }

    #[test]
    fn no_token_store_never_remembers() {
        let s = NoTokenStore;
        s.save("anything");
        assert!(s.load().is_none());
    }

    #[test]
    fn file_token_store_round_trips_and_rotates() {
        let dir = std::env::temp_dir().join("clipo-platform-test-tokens");
        let _ = std::fs::remove_dir_all(&dir);
        let store = FileTokenStore(dir.join("nested").join("token"));

        // Nothing stored yet, and the directory does not even exist.
        assert!(store.load().is_none());

        store.save("first");
        assert_eq!(store.load().as_deref(), Some("first"));

        // Tokens are single-use, so saving must overwrite rather than append.
        store.save("second");
        assert_eq!(store.load().as_deref(), Some("second"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_token_store_ignores_blank_content() {
        let path = std::env::temp_dir().join("clipo-platform-test-blank");
        std::fs::write(&path, "   \n ").expect("write");
        assert!(FileTokenStore(path.clone()).load().is_none());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn cancelled_reads_as_cancelled_not_as_failure() {
        // Callers branch on this: a dismissed picker must fall silent, while a
        // real failure gets logged and surfaced.
        assert!(matches!(GrabError::Cancelled, GrabError::Cancelled));
        assert_eq!(GrabError::Cancelled.to_string(), "cancelled by the user");
        assert_eq!(
            GrabError::Unsupported("interactive window").to_string(),
            "interactive window is not implemented on this platform yet"
        );
    }
}
