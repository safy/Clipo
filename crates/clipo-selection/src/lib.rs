//! The region-selection overlay: a fullscreen window over a frozen frame.
//!
//! This is deliberately *not* platform code. Windows and Linux both draw this
//! interaction themselves — only the rendering technology differs — so putting
//! it behind the platform seam would have meant two implementations of one
//! feature with no shared logic. The app composes region capture instead: grab
//! a frozen frame, show this over it, crop the result.
//!
//! Measured on GNOME Shell 50.4 / Wayland: 31 ms from `show()` to the first
//! frame on screen, with no repaint storm afterwards — the compositor is not
//! asking the client to paint an entry animation, which is what would have made
//! the frozen frame visibly lag the real desktop behind it.
//!
//! # The coordinate problem
//!
//! The window works in logical pixels and the frame is physical pixels, and on
//! a HiDPI display those differ by the scale factor — 1280x720 against 2560x1440
//! at 200%. Getting the conversion wrong does not fail loudly; it silently
//! captures the wrong part of the screen, at half or double the intended size.
//! So the `.slint` file reports the selection in its own space and
//! [`to_frame_rect`] does the conversion here, where it is tested.

use clipo_core::{CapturedImage, Rect};

slint::include_modules!();

/// The overlay window, built once and reused.
///
/// Building a Slint window is not free and a freshly-built one is not laid out
/// on its first show, so a per-capture window would open mis-sized. Keep one.
pub struct Selection {
    window: SelectionWindow,
}

/// A selection reported by the overlay, in the window's logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LogicalRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Selection {
    pub fn new() -> Result<Self, slint::PlatformError> {
        Ok(Self {
            window: SelectionWindow::new()?,
        })
    }

    /// Show the overlay over `frame` and call `done` with the chosen region, in
    /// **frame pixels**, or `None` if the user cancelled.
    ///
    /// Non-blocking: it hands the window to the running event loop and returns.
    /// The callback fires on the UI thread.
    pub fn show(
        &self,
        frame: &CapturedImage,
        done: impl Fn(Option<Rect>) + 'static,
    ) -> Result<(), slint::PlatformError> {
        let (frame_w, frame_h) = (frame.width, frame.height);
        self.window.set_frozen(to_slint_image(frame));
        self.window.set_frame_w(frame_w as i32);
        self.window.set_frame_h(frame_h as i32);

        let done = std::rc::Rc::new(done);
        let weak = self.window.as_weak();

        {
            let done = done.clone();
            let weak = weak.clone();
            self.window.on_confirmed(move |x, y, w, h| {
                let Some(win) = weak.upgrade() else { return };
                let size = win.window().size();
                let scale = win.window().scale_factor();
                let rect = to_frame_rect(
                    LogicalRect { x, y, width: w, height: h },
                    // The window reports physical size; the selection came back
                    // logical, so the widget's own logical extent is what the
                    // ratio has to be taken against.
                    size.width as f32 / scale,
                    size.height as f32 / scale,
                    frame_w,
                    frame_h,
                );
                let _ = win.hide();
                done(Some(rect));
            });
        }

        {
            self.window.on_cancelled(move || {
                if let Some(win) = weak.upgrade() {
                    let _ = win.hide();
                }
                done(None);
            });
        }

        self.window.window().set_fullscreen(true);
        self.window.show()
    }

    /// Whether to draw the 4x loupe. Off is a legitimate preference — it is a
    /// setting in the app — and it also costs a clipped redraw per mouse move.
    pub fn set_magnifier(&self, on: bool) {
        self.window.set_show_magnifier(on);
    }

    #[must_use]
    pub const fn window(&self) -> &SelectionWindow {
        &self.window
    }
}

/// Map a selection in the overlay's logical pixels onto the frozen frame's
/// pixels, clamped to the frame.
///
/// The two spaces differ by the display scale, so this is a ratio rather than a
/// copy: at 200% a 640-logical-pixel drag covers 1280 frame pixels. Deriving
/// the ratio from the measured widget extent rather than reading a scale factor
/// keeps it correct when the two disagree — which they do while a fullscreen
/// window is still settling, and on fractional scaling where the reported
/// factor is rounded.
#[must_use]
pub fn to_frame_rect(
    sel: LogicalRect,
    widget_w: f32,
    widget_h: f32,
    frame_w: u32,
    frame_h: u32,
) -> Rect {
    if widget_w <= 0.0 || widget_h <= 0.0 {
        return Rect { x: 0, y: 0, width: frame_w, height: frame_h };
    }
    let sx = frame_w as f32 / widget_w;
    let sy = frame_h as f32 / widget_h;

    // Round the edges rather than the origin and size independently: rounding
    // both separately can gain or lose a pixel on the far edge, which shows up
    // as a one-pixel sliver of neighbouring content along one side.
    let left = (sel.x * sx).round().max(0.0);
    let top = (sel.y * sy).round().max(0.0);
    let right = ((sel.x + sel.width) * sx).round().min(frame_w as f32);
    let bottom = ((sel.y + sel.height) * sy).round().min(frame_h as f32);

    Rect {
        x: left as i32,
        y: top as i32,
        width: (right - left).max(0.0) as u32,
        height: (bottom - top).max(0.0) as u32,
    }
}

/// BGRA capture to a Slint RGBA image.
///
/// The same channel swizzle the app uses elsewhere: one 32-bit read and write
/// per pixel instead of four byte operations, which matters because this runs
/// over a full frame every time the overlay opens.
fn to_slint_image(img: &CapturedImage) -> slint::Image {
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(img.width, img.height);
    let bytes = buf.make_mut_bytes();
    for (dst, src) in bytes
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(img.bgra.as_chunks::<4>().0)
    {
        let p = u32::from_le_bytes(*src);
        let rgba = (p & 0xFF00_FF00) | ((p & 0x0000_00FF) << 16) | ((p >> 16) & 0x0000_00FF);
        *dst = rgba.to_le_bytes();
    }
    slint::Image::from_rgba8(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sel(x: f32, y: f32, width: f32, height: f32) -> LogicalRect {
        LogicalRect { x, y, width, height }
    }

    #[test]
    fn a_one_to_one_display_maps_straight_through() {
        let r = to_frame_rect(sel(10.0, 20.0, 100.0, 50.0), 1920.0, 1080.0, 1920, 1080);
        assert_eq!(r, Rect { x: 10, y: 20, width: 100, height: 50 });
    }

    #[test]
    fn a_hidpi_display_doubles_the_selection() {
        // The measured case: 1280x720 logical over a 2560x1440 frame.
        let r = to_frame_rect(sel(100.0, 50.0, 640.0, 360.0), 1280.0, 720.0, 2560, 1440);
        assert_eq!(r, Rect { x: 200, y: 100, width: 1280, height: 720 });
    }

    #[test]
    fn fractional_scaling_does_not_drift_on_the_far_edge() {
        // 125% scaling: the ratio is not a whole number, so rounding the origin
        // and the size independently would let the right edge land a pixel off.
        // Rounding the edges keeps `x + width` exactly on the rounded far edge.
        let r = to_frame_rect(sel(33.0, 17.0, 101.0, 57.0), 1536.0, 864.0, 1920, 1080);
        let right = (33.0f32 + 101.0) * (1920.0 / 1536.0);
        assert_eq!(i64::from(r.x) + i64::from(r.width), right.round() as i64);
    }

    #[test]
    fn a_selection_covering_everything_yields_the_whole_frame() {
        let r = to_frame_rect(sel(0.0, 0.0, 1280.0, 720.0), 1280.0, 720.0, 2560, 1440);
        assert_eq!(r, Rect { x: 0, y: 0, width: 2560, height: 1440 });
    }

    #[test]
    fn a_selection_running_past_the_edge_is_clamped_to_the_frame() {
        // A drag can end outside the window on some compositors, so the far
        // edge has to be clamped or the crop reads past the buffer.
        let r = to_frame_rect(sel(1200.0, 700.0, 500.0, 500.0), 1280.0, 720.0, 2560, 1440);
        assert_eq!(r.x, 2400);
        assert_eq!(r.y, 1400);
        assert_eq!(r.x as u32 + r.width, 2560);
        assert_eq!(r.y as u32 + r.height, 1440);
    }

    #[test]
    fn a_negative_origin_clamps_without_wrapping() {
        // width is u32; an unclamped negative left edge would wrap to ~4 billion.
        let r = to_frame_rect(sel(-50.0, -50.0, 100.0, 100.0), 1280.0, 720.0, 2560, 1440);
        assert_eq!((r.x, r.y), (0, 0));
        assert!(r.width < 2560 && r.height < 1440);
    }

    #[test]
    fn a_zero_sized_widget_is_not_a_division_by_zero() {
        // The window reports 0x0 briefly on its very first show.
        let r = to_frame_rect(sel(10.0, 10.0, 20.0, 20.0), 0.0, 0.0, 800, 600);
        assert_eq!(r, Rect { x: 0, y: 0, width: 800, height: 600 });
    }
}
