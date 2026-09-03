//! Every window Clipo shows.
//!
//! This crate is the generated Slint code and nothing else: the markup lives at
//! the repository root under `ui/`, and the build script compiles it here so
//! both shells can use the same windows instead of each growing their own.
//!
//! What comes out of [`slint::include_modules!`] is one type per exported
//! component — `HistoryWindow`, `EditorWindow`, `ViewerWindow`, and the rest —
//! plus the `Theme` global. They are re-exported as this crate's public API by
//! virtue of being generated at its root.
//!
//! Nothing here is platform-specific, which the Linux CI job proves by building
//! it: markup that quietly depended on Windows would stop compiling there.

slint::include_modules!();
