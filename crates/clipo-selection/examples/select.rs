//! The whole region-capture flow, composed from its three parts.
//!
//! This is the composition the platform seam deliberately does *not* contain:
//!
//!   1. `clipo_platform::Screens::grab` freezes the screen  (~60 ms measured)
//!   2. `clipo_selection::Selection::show` puts the overlay over it (~31 ms)
//!   3. `clipo_image::crop` cuts out what the user dragged
//!
//! Run it by hand — it needs a compositor, a portal, and someone to drag a
//! rectangle:
//!
//! ```sh
//! cargo run -p clipo-selection --example select
//! CLIPO_SAVE=/tmp/shot.png cargo run -p clipo-selection --example select
//! ```
//!
//! Nothing is written to disk unless `CLIPO_SAVE` names a path. Without it the
//! example reports the shape of the result and throws the pixels away.

use std::time::Instant;

use clipo_platform::{FileTokenStore, GrabTarget, Screens};
use clipo_selection::Selection;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let token = std::env::temp_dir().join("clipo-example-restore-token");
    let screens = Screens::new(Box::new(FileTokenStore(token)));

    println!("Congelando a tela...");
    let t = Instant::now();
    let frame = match screens.grab(GrabTarget::FullVirtual) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("captura falhou: {e}");
            return Ok(());
        }
    };
    let grab_ms = t.elapsed().as_secs_f64() * 1000.0;
    println!("  {}x{} em {grab_ms:.1} ms", frame.width, frame.height);
    println!("\nArraste um retângulo. Esc cancela.");

    let selection = Selection::new()?;
    let shown = Instant::now();
    let frame_for_crop = frame.clone();

    selection.show(&frame, move |rect| {
        match rect {
            Some(r) => {
                let cropped = clipo_image::crop(&frame_for_crop, r);
                println!(
                    "\nSelecionado {}x{} em ({}, {}) — {:.1} ms desde o overlay aparecer",
                    r.width,
                    r.height,
                    r.x,
                    r.y,
                    shown.elapsed().as_secs_f64() * 1000.0
                );
                println!(
                    "Recorte: {}x{}, {} bytes",
                    cropped.width,
                    cropped.height,
                    cropped.bgra.len()
                );
                assert_eq!(
                    cropped.bgra.len(),
                    (cropped.width * cropped.height * 4) as usize,
                    "crop must produce a buffer matching its own dimensions"
                );

                if let Some(path) = std::env::var_os("CLIPO_SAVE") {
                    let path = std::path::PathBuf::from(path);
                    match save_png(&cropped, &path) {
                        Ok(()) => println!("Gravado em {}", path.display()),
                        Err(e) => eprintln!("não consegui gravar: {e}"),
                    }
                } else {
                    println!("(defina CLIPO_SAVE=/caminho.png para gravar e conferir)");
                }
            }
            None => println!("\nCancelado."),
        }
        let _ = slint::quit_event_loop();
    })?;

    // NOT run_event_loop(): the callback hides the window, and that would end
    // the loop before quit_event_loop is reached.
    slint::run_event_loop_until_quit()?;
    Ok(())
}

/// Minimal BGRA to PNG, so the example can prove the crop landed where the user
/// dragged without pulling the app's encoder into a dev-dependency.
fn save_png(img: &clipo_core::CapturedImage, path: &std::path::Path) -> std::io::Result<()> {
    let mut rgba = Vec::with_capacity(img.bgra.len());
    for px in img.bgra.as_chunks::<4>().0 {
        rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
    }
    let file = std::fs::File::create(path)?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), img.width, img.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&rgba)?;
    Ok(())
}
