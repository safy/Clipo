//! The tray icon.
//!
//! Published over D-Bus as a `StatusNotifierItem`, which is drawn only if
//! something on the bus owns `org.kde.StatusNotifierWatcher`. KDE does; GNOME
//! has not since Shell 3.26 and still does not without the AppIndicator
//! extension.
//!
//! So this asks first. Publishing into a desktop that shows nothing is legal,
//! silent and pointless — and for an app with no main window it is the
//! difference between running and appearing not to. With no watcher the icon is
//! skipped, and the daemon has already said why at startup.
//!
//! # Why ksni and not tray-icon
//!
//! `tray-icon` is the obvious choice and the wrong one here: its menu layer
//! links `libxdo`, which is X11 automation tooling, on a system that has no X11
//! session at all. Pulling an X server dependency into a Wayland-only build to
//! draw a menu is backwards. `ksni` speaks the StatusNotifierItem protocol
//! directly over D-Bus, which is the whole mechanism — the menu is part of that
//! protocol, so there is nothing left for a toolkit to do.
//!
//! # Threading
//!
//! ksni runs its own D-Bus service, so menu callbacks arrive off the UI thread.
//! Every one of them hops back with `invoke_from_event_loop` before touching a
//! window: Slint is single-threaded and will not forgive otherwise.

/// What the user picked from the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// The all-in-one menu, which is every action in one window.
    Menu,
    CaptureRegion,
    CaptureScreen,
    CaptureWindow,
    /// Start recording, or stop the one running — the same entry, because the
    /// menu already says which of the two it will do.
    Record,
    History,
    Quit,
}

/// The tray item. Its fields are what the menu closures need to report back.
struct ClipoTray {
    icon: Option<ksni::Icon>,
    on_action: std::sync::Arc<dyn Fn(Action) + Send + Sync>,
    /// Drives the label of the record entry, and nothing else.
    recording: bool,
}

impl ksni::Tray for ClipoTray {
    fn id(&self) -> String {
        // Must be stable across sessions: it is how a desktop remembers where
        // the user put this item, and a changing id makes the icon jump.
        clipo_platform::autostart::APP_ID.to_owned()
    }

    fn title(&self) -> String {
        "Clipo".to_owned()
    }

    fn icon_name(&self) -> String {
        // The app id: install.sh drops assets/brand.svg into the hicolor theme
        // under exactly this name, so the desktop resolves the app's own mark at
        // whatever size it draws the item. A themed fallback covers a binary
        // that was never installed, so the item is never blank.
        if clipo_platform::autostart::icon_installed() {
            clipo_platform::autostart::APP_ID.to_owned()
        } else {
            "applets-screenshooter".to_owned()
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icon.clone().into_iter().collect()
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{MenuItem, StandardItem};

        let item = |label: &str, action: Action| {
            let on_action = self.on_action.clone();
            MenuItem::Standard(StandardItem {
                label: label.to_owned(),
                activate: Box::new(move |_: &mut Self| on_action(action)),
                ..StandardItem::default()
            })
        };

        vec![
            item("Open menu", Action::Menu),
            MenuItem::Separator,
            item("Capture region", Action::CaptureRegion),
            item("Capture screen", Action::CaptureScreen),
            item("Capture window", Action::CaptureWindow),
            MenuItem::Separator,
            item(
                if self.recording { "Stop recording" } else { "Record screen" },
                Action::Record,
            ),
            MenuItem::Separator,
            item("History", Action::History),
            MenuItem::Separator,
            item("Quit Clipo", Action::Quit),
        ]
    }
}

/// A live tray item. Dropping the handle removes the icon, so the caller keeps
/// it for as long as the daemon runs.
pub struct Tray {
    handle: ksni::blocking::Handle<ClipoTray>,
}

impl Tray {
    /// Tell the menu whether a recording is running, so its entry reads "Stop
    /// recording" while one is. The item is redrawn by the desktop, not by us.
    pub fn set_recording(&self, recording: bool) {
        self.handle.update(|tray: &mut ClipoTray| tray.recording = recording);
    }
}

/// Publish the tray icon, or report that this desktop shows none.
///
/// `Ok(None)` means there is no watcher: a property of the session rather than
/// a failure, and the caller carries on without an icon.
pub fn build(
    icon_path: Option<&std::path::Path>,
    on_action: impl Fn(Action) + Send + Sync + 'static,
) -> Result<Option<Tray>, String> {
    use ksni::blocking::TrayMethods as _;

    if clipo_platform::tray_support() == clipo_platform::TraySupport::NoWatcher {
        return Ok(None);
    }

    ClipoTray {
        icon: icon_path.and_then(load_icon),
        on_action: std::sync::Arc::new(on_action),
        recording: false,
    }
    .spawn()
    .map(|handle| Some(Tray { handle }))
    .map_err(|e| e.to_string())
}

/// Decode an image into the ARGB pixmap the protocol expects.
///
/// Through `clipo-image` so the app has one decoder rather than two. The
/// protocol wants ARGB in network byte order, and captures are BGRA — which on
/// a little-endian machine is the same four bytes in the opposite order, so the
/// conversion is a reverse per pixel rather than a channel shuffle.
fn load_icon(path: &std::path::Path) -> Option<ksni::Icon> {
    let img = clipo_image::decode_to_bgra(path).ok()?;
    let mut argb = Vec::with_capacity(img.bgra.len());
    for px in img.bgra.as_chunks::<4>().0 {
        argb.extend_from_slice(&[px[3], px[2], px[1], px[0]]);
    }
    Some(ksni::Icon {
        width: i32::try_from(img.width).ok()?,
        height: i32::try_from(img.height).ok()?,
        data: argb,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_action_is_distinct() {
        // The menu closures capture an action each; two variants comparing
        // equal would make one item do another's job.
        let all = [
            Action::Menu,
            Action::CaptureRegion,
            Action::CaptureScreen,
            Action::CaptureWindow,
            Action::Record,
            Action::History,
            Action::Quit,
        ];
        for (i, a) in all.iter().enumerate() {
            for (j, b) in all.iter().enumerate() {
                assert_eq!(i == j, a == b, "{a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn a_desktop_with_no_watcher_gets_no_icon_and_no_error() {
        // Whatever session this runs in, a missing tray must not be reported as
        // a failure: the daemon is expected to carry on without one.
        match build(None, |_| {}) {
            Ok(_) => {}
            Err(e) => panic!("a missing tray must not be an error: {e}"),
        }
    }

    #[test]
    fn the_tray_id_matches_the_installed_application() {
        // Desktops key an item's position off this, and it is also the app id
        // the shortcut portal insists on — they have to be the same string.
        let tray = ClipoTray {
            icon: None,
            on_action: std::sync::Arc::new(|_| {}),
            recording: false,
        };
        assert_eq!(
            ksni::Tray::id(&tray),
            clipo_platform::autostart::APP_ID
        );
    }
}
