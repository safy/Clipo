//! Clipboard round trip, for a human to run on a real desktop.
//!
//! Not a `#[test]`: it needs a compositor and a clipboard, which CI has
//! neither of. Run it by hand:
//!
//! ```sh
//! cargo run -p clipo-platform --example clip
//! CLIP_HOLD=30 cargo run -p clipo-platform --example clip   # stay alive to paste
//! ```
//!
//! The image is synthetic on purpose. A screen capture would prove the same
//! thing while putting someone's desktop through the clipboard, and a known
//! pattern proves more: if red and blue were swapped, or the rows were read
//! with the wrong stride, a photo would still look like a photo.

use clipo_core::CapturedImage;
use clipo_platform::Clipboard;

/// Every pixel carries its own coordinates and a distinct alpha, so a channel
/// swap, a row shift or a lost alpha all show up as a specific wrong number
/// rather than as "looks a bit off".
fn pattern(w: u32, h: u32) -> CapturedImage {
    let mut bgra = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            bgra.extend_from_slice(&[
                (x % 251) as u8,          // B
                (y % 251) as u8,          // G
                ((x + y) % 251) as u8,    // R
                255,
            ]);
        }
    }
    CapturedImage { width: w, height: h, bgra }
}

fn main() {
    let mut clipboard = match Clipboard::new() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("sem clipboard: {e}");
            return;
        }
    };

    println!("--- texto ---");
    let text = "clipo clipboard round trip ✓ ação";
    match clipboard.copy_text(text) {
        Ok(()) => println!("  copiado: {text:?}"),
        Err(e) => println!("  FALHOU: {e}"),
    }

    println!("\n--- imagem ---");
    let sent = pattern(64, 48);
    println!("  enviando {}x{}, {} bytes", sent.width, sent.height, sent.bgra.len());
    if let Err(e) = clipboard.copy_image(&sent) {
        println!("  copy FALHOU: {e}");
        return;
    }

    match clipboard.read_image() {
        Ok(got) => {
            println!("  de volta  {}x{}, {} bytes", got.width, got.height, got.bgra.len());
            if (got.width, got.height) != (sent.width, sent.height) {
                println!("  DIMENSÕES DIVERGEM");
                return;
            }
            let mismatches = sent
                .bgra
                .as_chunks::<4>()
                .0
                .iter()
                .zip(got.bgra.as_chunks::<4>().0)
                .filter(|(a, b)| a != b)
                .count();
            if mismatches == 0 {
                println!("  IDÊNTICO — {} pixels conferem", sent.width * sent.height);
            } else {
                println!("  {mismatches} pixels divergem de {}", sent.width * sent.height);
                // Show the first difference: which channel moved says which bug
                // it is. Swapped R/B is a swizzle error; a shifted row is stride.
                if let Some((a, b)) = sent
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(got.bgra.as_chunks::<4>().0)
                    .find(|(a, b)| a != b)
                {
                    println!("  primeiro: enviado BGRA{a:?} -> recebido BGRA{b:?}");
                }
            }
        }
        Err(e) => println!("  leitura FALHOU: {e}"),
    }

    // On Wayland the clipboard is a promise served by this process, so quitting
    // empties it unless a clipboard manager took over. Holding the process open
    // is what lets someone paste into another app and see for themselves.
    if let Some(secs) = std::env::var("CLIP_HOLD").ok().and_then(|v| v.parse().ok()) {
        println!("\nSegurando o clipboard por {secs}s — cole em algum lugar para conferir.");
        std::thread::sleep(std::time::Duration::from_secs(secs));
        println!("Liberando. No Wayland sem gerenciador de clipboard, o conteúdo some agora.");
    } else {
        println!("\n(CLIP_HOLD=30 mantém o processo vivo para você colar em outro app)");
    }
}
