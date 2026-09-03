//! Record for a few seconds and check the result, on a real desktop.
//!
//! ```sh
//! RECORD_SECS=5 cargo run -p clipo-platform --example record
//! ```
//!
//! The two things worth watching: which encoder was negotiated (the first
//! candidate is the zero-copy DMA-BUF path, and falling past it means frames
//! are going through system memory), and whether the file is playable — an MP4
//! torn down without end-of-stream has frames but no index.

use std::time::{Duration, Instant};

use clipo_platform::{paths, FileTokenStore, RecordConfig, Recorder};

fn main() {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_target(false)
        .init();

    let secs: u64 = std::env::var("RECORD_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);

    let tokens = FileTokenStore(paths::config().join("screencast-token"));
    let output = paths::captures().join(paths::capture_name("mp4"));
    let cfg = RecordConfig {
        output: output.clone(),
        fps: 30,
        bitrate_kbps: 8000,
        region: None,
    };

    println!("gravando {secs}s para {}", output.display());
    let t = Instant::now();
    let recorder = match Recorder::start(&tokens, &cfg) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("não consegui iniciar: {e}");
            return;
        }
    };
    println!("  encoder: {}", recorder.encoder());
    println!("  início em {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);

    std::thread::sleep(Duration::from_secs(secs / 2));
    recorder.pause();
    println!("  pausado {}s", secs / 2);
    std::thread::sleep(Duration::from_secs(1));
    recorder.resume();
    std::thread::sleep(Duration::from_secs(secs / 2));

    let t = Instant::now();
    match recorder.stop() {
        Ok(path) => {
            println!("  parado em {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
            let bytes = std::fs::metadata(&path).map_or(0, |m| m.len());
            println!("\narquivo: {} ({} KiB)", path.display(), bytes / 1024);
            if clipo_platform::is_playable(&path) {
                println!("moov atom presente — reproduzível");
            } else {
                println!("SEM moov atom — nenhum player vai abrir isso");
            }
        }
        Err(e) => eprintln!("stop falhou: {e}"),
    }
}
