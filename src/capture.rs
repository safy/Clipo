//! Screen-capture helper: BGRA capture → Slint RGBA image conversion.
use clipo_core::CapturedImage;

/// BGRA capture → Slint RGBA image (channel swap).
pub fn to_slint_image(img: &CapturedImage) -> slint::Image {
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(img.width, img.height);
    let bytes = buf.make_mut_bytes();
    // BGRA → RGBA one 32-bit word per pixel (single read + write + swizzle of
    // the B/R bytes) instead of four byte ops — fewer memory accesses on this
    // full-frame loop. Windows is LE.
    // as_chunks over chunks_exact: the pixels come back as `[u8; 4]`, so the
    // length is proven at compile time and both the four-way index and the
    // copy_from_slice collapse into a read and an assignment.
    for (dst, src) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(img.bgra.as_chunks::<4>().0) {
        let p = u32::from_le_bytes(*src);
        let rgba = (p & 0xFF00_FF00) | ((p & 0x0000_00FF) << 16) | ((p >> 16) & 0x0000_00FF);
        *dst = rgba.to_le_bytes();
    }
    slint::Image::from_rgba8(buf)
}
