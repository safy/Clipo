//! Global shortcuts.
//!
//! The model is inverted from Windows, and the inversion reaches the UI rather
//! than stopping at the backend. `RegisterHotKey` is imperative: the app picks
//! a combination, owns it, and offers to rebind it in its own Settings screen.
//! The portal is declarative: the app *declares* actions with suggested
//! triggers, the compositor decides what they end up bound to, and the user
//! rebinds them in system settings. Clipo's Shortcuts tab therefore becomes a
//! read-only list on Linux — which is what [`crate::Capabilities::in_app_rebind`]
//! exists to tell it.
//!
//! # The app must have an identity
//!
//! Measured on GNOME 50: without one the portal refuses outright with
//! `NotAllowed: An app id is required`, and "identity" means both an installed
//! `.desktop` file *and* a process running inside an `app-<launcher>-<appid>-<pid>`
//! systemd scope — which is what a desktop creates when it launches an app from
//! its menu. A binary started from a terminal gets no global shortcuts at all.
//!
//! That turns packaging from a distribution preference into a functional
//! requirement: it decides whether the app's main gesture exists. With identity
//! in place, the first bind shows a consent dialog and every later one costs
//! about 5 ms with no prompt, and the compositor honoured all three requested
//! triggers exactly.

use thiserror::Error;

/// An action the app wants a key for.
#[derive(Debug, Clone)]
pub struct ShortcutSpec {
    /// Stable identifier, echoed back on activation. Never shown to the user.
    pub id: String,
    /// Shown in the compositor's own shortcut settings, so it is the user's
    /// only description of what the key does.
    pub description: String,
    /// What to ask for. A suggestion — the compositor may assign something
    /// else, and [`Bound::trigger`] is what it actually chose.
    pub preferred: String,
}

/// What a shortcut ended up bound to.
#[derive(Debug, Clone)]
pub struct Bound {
    pub id: String,
    /// Human-readable, from the compositor: "Press `<Shift><Control>k`".
    /// Display it rather than the requested trigger, which may not be what
    /// happened.
    pub trigger: String,
}

#[derive(Debug, Error)]
pub enum ShortcutError {
    /// The portal is missing, or refused because the app has no identity.
    /// [`ShortcutError::advice`] explains the second case, which is the common
    /// one and the fixable one.
    #[error("global shortcuts unavailable: {0}")]
    Unavailable(String),
    #[error("the user declined the shortcut request")]
    Declined,
    #[error("global shortcuts are not used on this platform")]
    Unsupported,
}

impl ShortcutError {
    /// A concrete next step, where there is one.
    #[must_use]
    pub fn advice(&self) -> Option<&'static str> {
        match self {
            Self::Unavailable(reason) if reason.contains("app id") => Some(
                "Global shortcuts need Clipo to be launched as an installed application. \
                 Start it from your applications menu rather than from a terminal, or \
                 install the Flatpak.",
            ),
            _ => None,
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{Bound, ShortcutError, ShortcutSpec};

    /// Declare `specs` and call `on_activated` with the id of whichever fires,
    /// for as long as the process lives.
    ///
    /// Returns what the compositor actually bound. The listener runs on the
    /// shared runtime's pool rather than blocking, so captures can still make
    /// their own D-Bus calls while it waits.
    pub fn bind(
        specs: &[ShortcutSpec],
        on_activated: impl Fn(String) + Send + 'static,
    ) -> Result<Vec<Bound>, ShortcutError> {
        use ashpd::desktop::global_shortcuts::{
            BindShortcutsOptions, GlobalShortcuts, NewShortcut,
        };
        use ashpd::desktop::CreateSessionOptions;
        use futures_util::StreamExt as _;

        let runtime = crate::rt::shared()
            .ok_or_else(|| ShortcutError::Unavailable("no async runtime".into()))?;

        let wanted: Vec<NewShortcut> = specs
            .iter()
            .map(|s| {
                NewShortcut::new(s.id.clone(), s.description.clone())
                    .preferred_trigger(s.preferred.as_str())
            })
            .collect();

        runtime.block_on(async move {
            let proxy = GlobalShortcuts::new()
                .await
                .map_err(|e| ShortcutError::Unavailable(e.to_string()))?;
            let session = proxy
                .create_session(CreateSessionOptions::default())
                .await
                .map_err(|e| ShortcutError::Unavailable(e.to_string()))?;

            // Subscribe before binding: an activation arriving between the two
            // would otherwise be dropped on the floor.
            let mut activated = proxy
                .receive_activated()
                .await
                .map_err(|e| ShortcutError::Unavailable(e.to_string()))?;

            let response = proxy
                .bind_shortcuts(&session, &wanted, None, BindShortcutsOptions::default())
                .await
                .map_err(|e| ShortcutError::Unavailable(e.to_string()))?
                .response()
                .map_err(|_| ShortcutError::Declined)?;

            let bound: Vec<Bound> = response
                .shortcuts()
                .iter()
                .map(|s| Bound {
                    id: s.id().to_owned(),
                    trigger: s.trigger_description().to_owned(),
                })
                .collect();

            // The session has to outlive this function or the bindings go with
            // it, and there is no natural owner in a daemon that runs until it
            // is killed — so the listener task holds it.
            crate::rt::shared()
                .expect("runtime checked above")
                .spawn(async move {
                    let _session = session;
                    while let Some(event) = activated.next().await {
                        on_activated(event.shortcut_id().to_owned());
                    }
                    tracing::warn!("the global-shortcut stream ended; shortcuts are now dead");
                });

            Ok(bound)
        })
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::{Bound, ShortcutError, ShortcutSpec};

    /// Windows registers its hotkeys imperatively through `global-hotkey`, in
    /// the app. Nothing routes through here.
    pub fn bind(
        _specs: &[ShortcutSpec],
        _on_activated: impl Fn(String) + Send + 'static,
    ) -> Result<Vec<Bound>, ShortcutError> {
        Err(ShortcutError::Unsupported)
    }
}

pub use imp::bind;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_app_id_gets_specific_advice() {
        // The measured failure on GNOME 50, and the one the user can act on.
        let e = ShortcutError::Unavailable(
            "Portal request failed: org.freedesktop.portal.Error.NotAllowed: \
             An app id is required"
                .into(),
        );
        let advice = e.advice().expect("advice for a missing app id");
        assert!(advice.contains("applications menu"), "must name the fix");
    }

    #[test]
    fn other_failures_get_no_invented_advice() {
        // Guessing at a cause the app does not know is worse than saying
        // nothing: it sends the user to fix something that was never wrong.
        assert!(ShortcutError::Unavailable("connection refused".into()).advice().is_none());
        assert!(ShortcutError::Declined.advice().is_none());
        assert!(ShortcutError::Unsupported.advice().is_none());
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn windows_does_not_route_through_the_portal() {
        assert!(matches!(
            bind(&[], |_| {}),
            Err(ShortcutError::Unsupported)
        ));
    }
}
