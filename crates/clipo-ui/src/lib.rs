//! Every window Clipo shows.
//!
//! This crate is the generated Slint code and nothing else: the markup lives at
//! the repository root under `ui/`, and the build script compiles it here so
//! both shells can use the same windows instead of each growing their own.
//!
//! What comes out of [`slint::include_modules!`] is one type per exported
//! component — `HistoryWindow`, `EditorWindow`, `ViewerWindow`, and the rest —
//! plus the `Theme` global. They are re-exported as this crate's public API by
//! virtue of being generated at its root.
//!
//! Nothing here is platform-specific, which the Linux CI job proves by building
//! it: markup that quietly depended on Windows would stop compiling there.

slint::include_modules!();

// The Settings window's platform-free half: everything whose whole effect is a
// changed field in settings.json. Private, re-exported below: a public module
// called `settings` would collide with the Windows shell's own, which is the
// half that acts on the system.
mod settings;
pub use settings::{
    apply_upload_fields, language_index, populate_settings, wire_persisted_settings,
};

/// A captured frame as a Slint image.
///
/// Lives here because three crates were each carrying their own copy of the
/// same channel swizzle — the gallery, the selection overlay and the editor —
/// and a fourth was about to. Anything that shows a capture needs it, and
/// everything that shows a capture already depends on this crate.
///
/// One 32-bit read, swap and write per pixel rather than four byte operations:
/// it runs over a whole frame every time an overlay opens or the editor
/// re-renders, so the difference is not theoretical.
#[must_use]
pub fn to_slint_image(img: &clipo_core::CapturedImage) -> slint::Image {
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
