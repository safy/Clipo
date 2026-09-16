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

// Recording never crosses the seam — it is the backend's own, and on Windows
// that is the DXGI engine the app drives directly.
// This example drives the Linux recorder; run it on Linux.
#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("This example drives the Linux recorder; run it on Linux.");
}

#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use clipo_platform::{paths, FileTokenStore, RecordConfig, Recorder};

#[cfg(target_os = "linux")]
fn main() {
    // EnvFilter rather than `with_max_level`, which pins the ceiling at INFO
    // and silently discards RUST_LOG — so the debug lines this example exists
    // to show could not be turned on at all.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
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

    if std::env::var_os("NO_PAUSE").is_some() {
        std::thread::sleep(Duration::from_secs(secs));
    } else {
        std::thread::sleep(Duration::from_secs(secs / 2));
        recorder.pause();
        println!("  pausado 1s");
        std::thread::sleep(Duration::from_secs(1));
        recorder.resume();
        std::thread::sleep(Duration::from_secs(secs / 2));
    }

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
