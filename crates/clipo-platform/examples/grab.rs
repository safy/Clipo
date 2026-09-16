//! End-to-end check of `Screens::grab`, for a human to run on a real desktop.
//!
//! Not a `#[test]`: it needs a live compositor and a portal, and on the very
//! first run it needs someone to answer a consent dialog. CI has none of those,
//! so this stays an example — run it by hand:
//!
//! ```sh
//! cargo run -p clipo-platform --example grab
//! ```
//!
//! It captures the screen and reports the frame's shape, never its content. The
//! only thing it looks at is how many distinct pixel values came back, which
//! answers the one question a dimension check cannot: whether the buffer holds
//! a real desktop or a plausibly-sized rectangle of black.

use std::time::Instant;

use clipo_core::Rect;
use clipo_platform::{FileTokenStore, GrabTarget, Screens};

/// Distinct pixel values in a sample of the frame. A real desktop has
/// thousands; a failed capture is one (all black) or a small handful.
fn variety(bgra: &[u8]) -> usize {
    bgra.as_chunks::<4>()
        .0
        .iter()
        .step_by(97) // a prime stride, so this does not sample one column
        .map(|px| u32::from_le_bytes(*px))
        .collect::<std::collections::HashSet<_>>()
        .len()
}

fn main() {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_target(false)
        .init();

    let token = std::env::temp_dir().join("clipo-example-restore-token");
    println!("token: {}", token.display());
    if token.exists() {
        println!("(existe — execução quente, não deve abrir diálogo)\n");
    } else {
        println!("(ausente — execução fria, autorize o diálogo do GNOME)\n");
    }

    let screens = Screens::new(Box::new(FileTokenStore(token)));

    let t = Instant::now();
    match screens.grab(GrabTarget::FullVirtual) {
        Ok(img) => {
            println!("FullVirtual  {:>7.1} ms  {}x{}", t.elapsed().as_secs_f64() * 1000.0, img.width, img.height);
            println!("             {} bytes, {} valores distintos", img.bgra.len(), variety(&img.bgra));
            assert_eq!(
                img.bgra.len(),
                (img.width * img.height * 4) as usize,
                "buffer size must match the stated dimensions"
            );
        }
        Err(e) => println!("FullVirtual  FALHOU: {e}"),
    }

    // A crop exercises the stride handling: if rows were copied with padding
    // included, this comes back sheared rather than merely wrong-sized.
    let rect = Rect { x: 100, y: 100, width: 640, height: 360 };
    let t = Instant::now();
    match screens.grab(GrabTarget::Region(rect)) {
        Ok(img) => {
            println!("Region       {:>7.1} ms  {}x{}", t.elapsed().as_secs_f64() * 1000.0, img.width, img.height);
            println!("             {} valores distintos", variety(&img.bgra));
            assert_eq!((img.width, img.height), (640, 360), "crop must honour the request");
        }
        Err(e) => println!("Region       FALHOU: {e}"),
    }

    // Window picking goes through the compositor's own picker, so it prompts
    // every time by design. Off by default: it needs a second click, and the
    // point of this example is the silent path.
    if std::env::var_os("GRAB_WINDOW").is_some() {
        println!("\nEscolha uma janela no seletor do compositor...");
        let t = Instant::now();
        match screens.grab(GrabTarget::InteractiveWindow) {
            Ok(img) => {
                println!(
                    "InteractiveWindow {:>7.1} ms  {}x{}  {} valores distintos",
                    t.elapsed().as_secs_f64() * 1000.0,
                    img.width,
                    img.height,
                    variety(&img.bgra)
                );
            }
            Err(e) => println!("InteractiveWindow FALHOU: {e}"),
        }
    } else {
        println!("\n(defina GRAB_WINDOW=1 para exercitar o seletor de janelas)");
    }
}
