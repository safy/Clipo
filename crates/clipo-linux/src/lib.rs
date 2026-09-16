//! The Linux shell, as a library.
//!
//! The binary is the daemon; this exists so the same windows and wiring can be
//! opened directly from an example, without needing an installed application
//! and a key press to reach them. Everything of substance is still in the
//! crates this composes.

// Linux only, and said here rather than left to whichever build runs:
// every line below speaks to a portal, a PipeWire node or a D-Bus tray.
// Without the gate a Windows `cargo check --workspace` builds this crate
// and fails on the first `use ksni`, which says nothing about the code.
#![cfg(target_os = "linux")]

use clipo_settings::Settings;

/// Where captures go: the user's chosen folder, or the platform default.
#[must_use]
pub fn capture_dir(settings: &Settings) -> std::path::PathBuf {
    settings
        .capture_folder
        .as_ref()
        .filter(|s| !s.is_empty())
        .map_or_else(clipo_platform::paths::captures, std::path::PathBuf::from)
}

pub mod gallery;
pub mod prefs;
pub mod tray;
pub mod windows;
