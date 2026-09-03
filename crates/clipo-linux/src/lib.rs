//! The Linux shell, as a library.
//!
//! The binary is the daemon; this exists so the same windows and wiring can be
//! opened directly from an example, without needing an installed application
//! and a key press to reach them. Everything of substance is still in the
//! crates this composes.

pub mod gallery;
pub mod tray;
pub mod windows;
