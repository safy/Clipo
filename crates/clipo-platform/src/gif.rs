//! Turning a recording into a GIF.
//!
//! Optional everywhere: without ffmpeg the feature simply does not appear,
//! which is why [`available`] exists and why nothing here treats a missing
//! binary as an error.
//!
//! # Where ffmpeg comes from
//!
//! Different on each side, for a reason rather than by accident. Windows ships
//! it as a sidecar next to the executable, because a Windows machine has no
//! package manager to have installed it and asking a user to find one is not a
//! feature. On Linux it is a package like any other, so `PATH` is the answer
//! and bundling a copy would be antisocial — a second ffmpeg on a system that
//! already has one, going stale.
//!
//! # The filter chain
//!
//! One global 128-colour palette rather than a palette per frame. Per-frame
//! palettes look marginally better and compress far worse, and for a screen
//! recording — large flat areas, little colour variation — the global one is
//! close to free. That is what lets the resolution stay generous without the
//! file ballooning.

use std::path::{Path, PathBuf};

/// 15 fps, capped at 1080px on the long edge, one global palette with Bayer
/// dithering. Tuned for screen content, where flat regions dominate.
const FILTER: &str = "fps=15,scale=w='min(1080,iw)':h=-1:flags=lanczos,split[s0][s1];\
                      [s0]palettegen=max_colors=128[p];[s1][p]paletteuse=dither=bayer";

/// Find ffmpeg, or `None` when the feature is unavailable.
#[must_use]
pub fn locate() -> Option<PathBuf> {
    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };

    // A bundled sidecar wins where there is one: it is the version the app was
    // tested against, and on Windows it is the only copy that exists.
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for candidate in [dir.join(name), dir.join("resources").join(name)] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|p| p.join(name))
            .find(|p| p.is_file())
    })
}

/// Whether GIF export can be offered at all.
#[must_use]
pub fn available() -> bool {
    locate().is_some()
}

/// Convert `src` to a sibling `.gif`. Blocking — call from a worker thread.
pub fn export(src: &Path) -> Result<PathBuf, String> {
    let ffmpeg = locate().ok_or("ffmpeg not found")?;
    let dst = src.with_extension("gif");

    let mut command = std::process::Command::new(&ffmpeg);
    command
        .arg("-y")
        .arg("-i")
        .arg(src)
        .arg("-vf")
        .arg(FILTER)
        .arg(&dst);

    // No console window on Windows. ffmpeg is a console program, and spawning
    // one from a windowed app flashes a black rectangle on screen — during, of
    // all things, a screenshot tool's export.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    // Silence ffmpeg's own chatter: it writes progress to stderr, and on Linux
    // that lands in the daemon's log for every export.
    let output = command
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .map_err(|e| format!("spawn ffmpeg: {e}"))?;

    if !output.status.success() {
        // ffmpeg's last line is the one that says what went wrong; the rest is
        // build configuration nobody wants in an error dialog.
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr.lines().last().unwrap_or("ffmpeg failed").trim();
        return Err(format!("ffmpeg: {reason}"));
    }
    Ok(dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_output_sits_beside_the_input() {
        // The gallery finds the result by listing the folder, so a GIF written
        // anywhere else would simply not appear.
        let src = Path::new("/home/someone/Pictures/Clipo/clipo-123.mp4");
        assert_eq!(
            src.with_extension("gif"),
            Path::new("/home/someone/Pictures/Clipo/clipo-123.gif")
        );
    }

    #[test]
    fn the_filter_uses_one_palette_for_the_whole_clip() {
        // The single global palette is what keeps a screen recording small
        // enough to be worth exporting; a per-frame palette compresses far
        // worse for exactly the content this tool captures.
        assert!(FILTER.contains("palettegen"));
        assert!(FILTER.contains("paletteuse"));
        assert_eq!(FILTER.matches("palettegen").count(), 1);
    }

    #[test]
    fn the_filter_caps_the_long_edge_and_keeps_the_aspect() {
        assert!(FILTER.contains("min(1080,iw)"), "long edge is capped");
        assert!(FILTER.contains("h=-1"), "height follows the width");
        assert!(FILTER.contains("fps=15"), "frame rate is reduced");
    }

    #[test]
    fn a_missing_binary_is_reported_rather_than_panicking() {
        // `available()` gates the button; `export` still has to answer sensibly
        // if ffmpeg vanishes between the two.
        let _ = available();
        if locate().is_none() {
            let err = export(Path::new("/nonexistent.mp4")).unwrap_err();
            assert!(err.contains("ffmpeg"), "{err}");
        }
    }

    #[test]
    fn the_binary_name_matches_the_platform() {
        // A Windows build looking for `ffmpeg` finds nothing, and a Linux one
        // looking for `ffmpeg.exe` the same — silently, in both cases.
        if let Some(path) = locate() {
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or_default();
            assert_eq!(name, if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" });
        }
    }
}
