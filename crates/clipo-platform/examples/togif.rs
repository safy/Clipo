//! Convert one recording to a GIF, for a human to check the result.
//!
//! ```sh
//! cargo run -p clipo-platform --example togif -- shot.mp4
//! ```

fn main() {
    let Some(src) = std::env::args().nth(1).map(std::path::PathBuf::from) else {
        eprintln!("usage: togif <file.mp4>");
        return;
    };
    println!("ffmpeg: {:?}", clipo_platform::gif::locate());
    let t = std::time::Instant::now();
    match clipo_platform::gif::export(&src) {
        Ok(gif) => {
            let bytes = std::fs::metadata(&gif).map_or(0, |m| m.len());
            println!(
                "{} ({} KiB) em {:.0} ms",
                gif.display(),
                bytes / 1024,
                t.elapsed().as_secs_f64() * 1000.0
            );
        }
        Err(e) => println!("falhou: {e}"),
    }
}
