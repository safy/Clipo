//! Putting a capture on the clipboard.
//!
//! Text is the same everywhere. Images are not, and the difference is not
//! cosmetic:
//!
//! On Windows the app publishes `CF_DIBV5` itself, because the V5 header
//! carries premultiplied alpha and an sRGB tag — which is what makes Office and
//! Chromium paste the image with its transparency intact instead of compositing
//! it onto black. That code is tuned and stays where it is; this module just
//! calls it.
//!
//! On Wayland the clipboard is a *promise*, not a copy: the owning client
//! advertises the formats it can provide and hands over the bytes only when
//! something pastes. Ownership therefore dies with the process unless a
//! clipboard manager is running to take over — and this machine has none, which
//! is the common case on a stock GNOME install. For Clipo that is survivable
//! because it is a tray app that stays running, but it does mean a capture
//! copied and then "quit Clipo" is a capture no longer on the clipboard. The
//! Windows build has no such rule.

use clipo_core::CapturedImage;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ClipboardError {
    #[error("clipboard unavailable: {0}")]
    Unavailable(String),
    #[error("could not put {what} on the clipboard: {reason}")]
    Failed { what: &'static str, reason: String },
}

pub struct Clipboard {
    inner: arboard::Clipboard,
}

thread_local! {
    /// The process's clipboard, opened once.
    ///
    /// This is not an optimisation. On Wayland the clipboard is a *promise*
    /// served by the owning client: the bytes move only when something pastes,
    /// so a `Clipboard` created for one copy and dropped immediately after
    /// publishes an offer nobody can ever take up. arboard says so out loud —
    /// "dropped very quickly after writing (0ms); clipboard managers may not
    /// have seen the contents" — which is exactly what a per-copy handle does.
    ///
    /// Keeping one alive for the process is what makes a copy actually stick.
    /// It also means the app must stay running for the paste to work, which is
    /// what [`Capabilities::clipboard_outlives_process`](crate::Capabilities)
    /// records.
    static SHARED: std::cell::RefCell<Option<Clipboard>> =
        const { std::cell::RefCell::new(None) };
}

/// Copy an image using the process's long-lived clipboard.
///
/// Prefer this to building a [`Clipboard`] per copy: see `SHARED` for why a
/// short-lived one silently fails on Wayland.
pub fn copy_image(img: &CapturedImage) -> Result<(), ClipboardError> {
    with_shared(|c| c.copy_image(img))
}

/// Copy text using the process's long-lived clipboard.
pub fn copy_text(text: &str) -> Result<(), ClipboardError> {
    with_shared(|c| c.copy_text(text))
}

fn with_shared<T>(
    f: impl FnOnce(&mut Clipboard) -> Result<T, ClipboardError>,
) -> Result<T, ClipboardError> {
    SHARED.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(Clipboard::new()?);
        }
        let clipboard = slot
            .as_mut()
            .ok_or_else(|| ClipboardError::Unavailable("clipboard not opened".into()))?;
        f(clipboard)
    })
}

impl Clipboard {
    pub fn new() -> Result<Self, ClipboardError> {
        arboard::Clipboard::new()
            .map(|inner| Self { inner })
            .map_err(|e| ClipboardError::Unavailable(e.to_string()))
    }

    pub fn copy_text(&mut self, text: &str) -> Result<(), ClipboardError> {
        self.inner.set_text(text).map_err(|e| ClipboardError::Failed {
            what: "text",
            reason: e.to_string(),
        })
    }

    /// Publish `img` as an image.
    ///
    /// Blocking only in the sense that it returns once the clipboard has been
    /// told; on Wayland no bytes move until someone pastes.
    pub fn copy_image(&mut self, img: &CapturedImage) -> Result<(), ClipboardError> {
        if img.width == 0 || img.height == 0 {
            return Err(ClipboardError::Failed {
                what: "image",
                reason: "empty capture".into(),
            });
        }

        #[cfg(windows)]
        {
            // The tuned CF_DIBV5 path — premultiplied alpha and an sRGB tag, so
            // pasting into Office or Chromium keeps transparency.
            let _ = &mut self.inner;
            clipo_capture::copy_image_to_clipboard(img).map_err(|e| ClipboardError::Failed {
                what: "image",
                reason: e.to_string(),
            })
        }

        #[cfg(not(windows))]
        {
            let bytes = bgra_to_rgba(&img.bgra);
            self.inner
                .set_image(arboard::ImageData {
                    width: img.width as usize,
                    height: img.height as usize,
                    bytes: std::borrow::Cow::Owned(bytes),
                })
                .map_err(|e| ClipboardError::Failed {
                    what: "image",
                    reason: e.to_string(),
                })
        }
    }

    /// Read an image back. Only used to verify a round trip — the app never
    /// pastes — so it is behind a feature-free `cfg(test)`-ish door of taste
    /// rather than a real one.
    pub fn read_image(&mut self) -> Result<CapturedImage, ClipboardError> {
        let got = self.inner.get_image().map_err(|e| ClipboardError::Failed {
            what: "image read",
            reason: e.to_string(),
        })?;
        // These dimensions come from whatever app owns the clipboard, so they
        // are validated rather than cast: a bogus size should be an error here
        // and not a truncated allocation somewhere further down.
        let dims = u32::try_from(got.width)
            .ok()
            .zip(u32::try_from(got.height).ok())
            .ok_or_else(|| ClipboardError::Failed {
                what: "image read",
                reason: format!("implausible size {}x{}", got.width, got.height),
            })?;
        Ok(CapturedImage {
            width: dims.0,
            height: dims.1,
            bgra: rgba_to_bgra(&got.bytes),
        })
    }
}

/// BGRA to RGBA, one 32-bit word per pixel.
///
/// The same swizzle the rest of the app uses: a single read, swap and write
/// instead of four byte operations, which is worth it over a full 4K frame.
#[must_use]
pub fn bgra_to_rgba(bgra: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; bgra.len()];
    for (dst, src) in out.as_chunks_mut::<4>().0.iter_mut().zip(bgra.as_chunks::<4>().0) {
        let p = u32::from_le_bytes(*src);
        let swapped = (p & 0xFF00_FF00) | ((p & 0x0000_00FF) << 16) | ((p >> 16) & 0x0000_00FF);
        *dst = swapped.to_le_bytes();
    }
    out
}

/// RGBA to BGRA. The swizzle is its own inverse — red and blue simply trade
/// places — so this exists for the name, not for different arithmetic.
#[must_use]
pub fn rgba_to_bgra(rgba: &[u8]) -> Vec<u8> {
    bgra_to_rgba(rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_swizzle_moves_red_and_blue_and_leaves_the_rest() {
        // One pixel: B=1, G=2, R=3, A=4.
        let bgra = [1u8, 2, 3, 4];
        assert_eq!(bgra_to_rgba(&bgra), vec![3, 2, 1, 4]);
    }

    #[test]
    fn the_swizzle_is_its_own_inverse() {
        let original: Vec<u8> = (0..64).collect();
        assert_eq!(rgba_to_bgra(&bgra_to_rgba(&original)), original);
    }

    #[test]
    fn alpha_survives_untouched() {
        // The channel that matters for pasting into Office and Chromium.
        let bgra = [10u8, 20, 30, 0, 40, 50, 60, 128, 70, 80, 90, 255];
        let rgba = bgra_to_rgba(&bgra);
        assert_eq!([rgba[3], rgba[7], rgba[11]], [0, 128, 255]);
    }

    #[test]
    fn a_trailing_partial_pixel_is_ignored_rather_than_panicking() {
        // as_chunks drops the remainder, so a malformed buffer truncates
        // instead of indexing past the end.
        let bgra = [1u8, 2, 3, 4, 9, 9];
        let out = bgra_to_rgba(&bgra);
        assert_eq!(out.len(), 6);
        assert_eq!(&out[..4], &[3, 2, 1, 4]);
    }
}
