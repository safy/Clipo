//! Windows capture: an adapter over the existing DXGI Desktop Duplication
//! engine in `clipo-capture`.
//!
//! Deliberately thin. The engine works, it is tuned, and it is not being
//! rewritten to fit a vocabulary — it is being spoken to in one. Everything
//! that made it fast stays exactly where it was: a D3D11 device pinned to its
//! own worker thread, answering channel requests, because DXGI objects are
//! thread-affine.
//!
//! The engine starts once and lives for the process, which is possible here and
//! not on Linux: DXGI needs no consent and holds no user-visible indicator, so
//! there is nothing to be gained by tearing it down between captures.
//!
//! [`crate::TokenStore`] is ignored — there is no permission to remember.

use std::sync::OnceLock;

use clipo_capture::{CaptureEngine, CaptureHandle};
use clipo_core::CapturedImage;

use crate::{GrabError, GrabTarget, TokenStore};

/// The engine outlives any single `Screens`, so it is started once and shared.
/// Starting it is not free — it creates a D3D11 device and spawns a thread —
/// and a second one would duplicate both for no gain.
static ENGINE: OnceLock<Option<CaptureHandle>> = OnceLock::new();

fn handle() -> Result<&'static CaptureHandle, GrabError> {
    ENGINE
        .get_or_init(|| match CaptureEngine::start() {
            Ok(engine) => Some(engine.handle()),
            Err(e) => {
                tracing::error!(error = %e, "capture engine failed to start");
                None
            }
        })
        .as_ref()
        .ok_or_else(|| GrabError::Failed("capture engine unavailable".into()))
}

pub struct Screens {
    _tokens: Box<dyn TokenStore>,
}

impl Screens {
    #[must_use]
    pub fn new(tokens: Box<dyn TokenStore>) -> Self {
        Self { _tokens: tokens }
    }

    /// Capture `target`.
    ///
    /// Blocking, with a bounded wait inside the engine — callers still belong
    /// on a worker thread, since the UI thread parking on a wedged GPU for ten
    /// seconds is exactly the hang the engine's own timeout exists to cap.
    pub fn grab(&self, target: GrabTarget) -> Result<CapturedImage, GrabError> {
        let engine = handle()?;
        match target {
            // The engine's "primary" is the whole virtual desktop.
            GrabTarget::FullVirtual | GrabTarget::Screen(_) => engine.capture_primary(),
            GrabTarget::Region(r) => engine.capture_region(r),
            // These live in the overlay and the window picker, which have not
            // moved behind the seam yet. Unsupported rather than a panic, so a
            // caller that reaches here degrades instead of dying.
            GrabTarget::InteractiveRegion => {
                return Err(GrabError::Unsupported("interactive region"))
            }
            GrabTarget::InteractiveWindow => {
                return Err(GrabError::Unsupported("interactive window"))
            }
        }
        .map_err(|e| GrabError::Failed(e.to_string()))
    }
}
