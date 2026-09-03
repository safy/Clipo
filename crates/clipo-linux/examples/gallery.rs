//! Open the history window on the capture folder, for a human to look at.
//!
//! ```sh
//! cargo run -p clipo-linux --example gallery
//! ```
//!
//! The daemon reaches the same window through its shortcut; this is the same
//! code path without needing an installed application and a key press.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_target(false)
        .init();

    let dir = clipo_platform::paths::captures();
    println!("histórico de {}", dir.display());

    clipo_linux::windows::build()?;
    clipo_linux::windows::show_history(dir);
    slint::run_event_loop_until_quit()?;
    Ok(())
}
