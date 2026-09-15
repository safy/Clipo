//! Open the annotation editor on one capture, for a human to draw on.
//!
//! ```sh
//! cargo run -p clipo-linux --example editor -- ~/Pictures/Clipo/shot.png
//! ```
//!
//! Without an argument it takes the most recent capture in the folder.

// The crate this opens is the Linux shell, and compiles to nothing off it.
// This example opens a window of the Linux shell; run it on Linux.
#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("This example opens a window of the Linux shell; run it on Linux.");
}

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_target(false)
        .init();

    let path = std::env::args().nth(1).map(std::path::PathBuf::from).or_else(|| {
        clipo_linux::gallery::list_captures(&clipo_platform::paths::captures())
            .into_iter()
            .find(|p| p.extension().is_some_and(|e| e != "mp4"))
    });
    let Some(path) = path else {
        eprintln!("nenhuma captura para abrir");
        return Ok(());
    };

    println!("editando {}", path.display());
    clipo_linux::windows::build()?;
    clipo_linux::windows::show_editor(&path);
    slint::run_event_loop_until_quit()?;
    Ok(())
}
