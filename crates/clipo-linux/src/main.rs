//! The daemon binary: which `main` a target gets.
//!
//! The daemon itself is daemon.rs, gated the way lib.rs is. A bin target has
//! to define `main` everywhere, so off-Linux this is the whole program.

#[cfg(target_os = "linux")]
mod daemon;

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    daemon::main()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("clipo-linux is the Linux shell — build it on Linux.");
}
