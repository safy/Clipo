//! Two pieces of desktop integration that behave very differently on each side:
//! whether a tray icon will be seen at all, and how a post-capture toast is
//! delivered.
//!
//! # The tray
//!
//! On Windows a tray icon simply appears. On Linux it is published over D-Bus
//! as a `StatusNotifierItem`, which is only shown if something on the bus owns
//! `org.kde.StatusNotifierWatcher` and draws it. KDE does. **GNOME does not**,
//! and has not since Shell 3.26 — it needs the AppIndicator extension, which is
//! not installed by default.
//!
//! For a tray-resident app that is not a cosmetic difference; it is the
//! difference between running and appearing not to. Clipo has no main window,
//! so with no watcher there is nothing for the user to click and no sign the
//! app started. It has to say so rather than sit there.
//!
//! This is not hypothetical, and it is not rare. On the GNOME 50 session this
//! was written against there is no watcher, and another app on the same bus is
//! already publishing a `StatusNotifierItem` that nothing is listening to.
//!
//! # Toasts
//!
//! The post-capture panel on Windows is a real window placed at the bottom
//! right. Wayland gives a client no way to place a window, so the same
//! information goes through the notification portal instead — which is what a
//! Linux user expects anyway. That is a UX change rather than a workaround, and
//! it is why the app asks for "a toast" instead of "a window at 8px from the
//! corner".

use thiserror::Error;

/// Whether a tray icon published now would actually be seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraySupport {
    /// Something is watching; the icon will appear.
    Available,
    /// Nothing owns `org.kde.StatusNotifierWatcher`. Publishing an icon is
    /// legal, silent and pointless.
    NoWatcher,
    /// The check itself could not run — no session bus, or it refused. Treated
    /// as "assume it works" by callers, since a broken probe is a worse reason
    /// to nag the user than a missing tray.
    Unknown,
}

impl TraySupport {
    /// What to tell the user, or `None` when there is nothing to say.
    ///
    /// Deliberately concrete. "Tray unavailable" sends someone to a search
    /// engine; naming the extension sends them to the fix.
    #[must_use]
    pub const fn advice(self) -> Option<&'static str> {
        match self {
            Self::NoWatcher => Some(
                "No tray icon will appear: nothing on this desktop is showing them. \
                 On GNOME, install the AppIndicator extension. Clipo keeps working — \
                 use its keyboard shortcuts or launch it again from the app grid.",
            ),
            Self::Available | Self::Unknown => None,
        }
    }
}

#[derive(Debug, Error)]
pub enum NotifyError {
    #[error("notifications are not used on this platform")]
    Unsupported,
    #[error("notification failed: {0}")]
    Failed(String),
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{NotifyError, TraySupport};

    /// Ask the bus who owns the watcher name.
    ///
    /// `NameHasOwner` rather than trying to introspect it: an unowned,
    /// non-activatable name makes introspection fail with an error that reads
    /// like a bug, while this is a plain yes or no.
    #[must_use]
    pub fn tray_support() -> TraySupport {
        let Some(runtime) = crate::rt::shared() else {
            return TraySupport::Unknown;
        };

        runtime.block_on(async {
            let Ok(connection) = zbus::Connection::session().await else {
                return TraySupport::Unknown;
            };
            let Ok(dbus) = zbus::fdo::DBusProxy::new(&connection).await else {
                return TraySupport::Unknown;
            };
            match dbus
                .name_has_owner(
                    "org.kde.StatusNotifierWatcher"
                        .try_into()
                        .expect("a valid bus name literal"),
                )
                .await
            {
                Ok(true) => TraySupport::Available,
                Ok(false) => TraySupport::NoWatcher,
                Err(_) => TraySupport::Unknown,
            }
        })
    }


    /// Whether the desktop asks for a dark appearance.
    ///
    /// `org.freedesktop.appearance color-scheme`, read through the Settings
    /// portal — the same one GTK and Qt applications follow, so Clipo turns
    /// dark when the rest of the session does. "No preference" and an
    /// unreachable portal both mean light, which is the freedesktop default.
    #[must_use]
    pub fn prefers_dark() -> bool {
        use ashpd::desktop::settings::{ColorScheme, Settings};

        let Some(runtime) = crate::rt::shared() else { return false };
        runtime.block_on(async {
            let Ok(settings) = Settings::new().await else { return false };
            settings
                .color_scheme()
                .await
                .is_ok_and(|scheme| scheme == ColorScheme::PreferDark)
        })
    }

    /// Post a desktop notification through the portal.
    ///
    /// The portal rather than libnotify: it works identically inside and
    /// outside a sandbox, and the app has to be sandbox-ready anyway — the
    /// GlobalShortcuts portal refuses an app with no identity.
    pub fn notify(title: &str, body: &str) -> Result<(), NotifyError> {
        use ashpd::desktop::notification::{Notification, NotificationProxy, Priority};

        let runtime = crate::rt::shared()
            .ok_or_else(|| NotifyError::Failed("no async runtime".into()))?;

        runtime.block_on(async {
            let proxy = NotificationProxy::new()
                .await
                .map_err(|e| NotifyError::Failed(e.to_string()))?;
            // A capture notification is informational: it must not steal focus
            // or sit there demanding dismissal.
            let id = format!("clipo-{}", std::process::id());
            proxy
                .add_notification(
                    &id,
                    Notification::new(title).body(body).priority(Priority::Normal),
                )
                .await
                .map_err(|e| NotifyError::Failed(e.to_string()))
        })
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::{NotifyError, TraySupport};

    /// Windows shows tray icons unconditionally.
    #[must_use]
    pub const fn tray_support() -> TraySupport {
        TraySupport::Available
    }

    /// Windows uses its own post-capture window, placed at the bottom right,
    /// which it is allowed to do. Nothing routes through the OS notifier.
    pub const fn notify(_title: &str, _body: &str) -> Result<(), NotifyError> {
        Err(NotifyError::Unsupported)
    }
}

pub use imp::{notify, tray_support};
// Linux only: on Windows the shell reads the same preference out of the
// registry and owns that code.
#[cfg(target_os = "linux")]
pub use imp::prefers_dark;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_missing_watcher_produces_advice() {
        assert!(TraySupport::NoWatcher.advice().is_some());
        assert!(TraySupport::Available.advice().is_none());
        // A failed probe stays quiet: nagging someone because a D-Bus call
        // failed is worse than saying nothing about a tray that may be fine.
        assert!(TraySupport::Unknown.advice().is_none());
    }

    #[test]
    fn the_advice_names_the_fix_and_says_the_app_still_works() {
        let advice = TraySupport::NoWatcher.advice().expect("advice");
        assert!(advice.contains("AppIndicator"), "must name the extension");
        assert!(
            advice.contains("keeps working"),
            "must not read as a fatal error"
        );
    }

    #[test]
    fn the_probe_answers_without_panicking() {
        // Whatever the session looks like — bus, no bus, no watcher — this has
        // to return rather than fail, because it runs at startup.
        let support = tray_support();
        assert!(matches!(
            support,
            TraySupport::Available | TraySupport::NoWatcher | TraySupport::Unknown
        ));
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn windows_always_has_a_tray() {
        assert_eq!(tray_support(), TraySupport::Available);
    }
}
