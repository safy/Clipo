//! Pure data types shared across crates. No platform deps.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Recording bitrate (bps): w·h·fps_shoulder·0.1, clamped to [2, 80] Mbps.
///
/// Shared: both platforms record, and a second copy of this is two files that
/// can disagree about what a 4K60 capture should weigh.
#[must_use]
pub fn recording_bitrate(w: u32, h: u32, fps: u32) -> u32 {
    let shoulder = 30 + fps.saturating_sub(30) / 2;
    let bps = u64::from(w) * u64::from(h) * u64::from(shoulder) / 10;
    bps.clamp(2_000_000, 80_000_000) as u32
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct CapturedImage {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("io: {0}")]
    Io(String),
    #[error("encode: {0}")]
    Encode(String),
    #[error("platform: {0}")]
    Platform(String),
    #[error("region outside any monitor")]
    RegionOutsideMonitor,
}
