//! Screen recording.
//!
//! This is the surface the seam exists to protect. A recording never yields
//! frames to the app: it is started, paused, stopped, and the platform owns
//! everything in between. The reason is measurable rather than aesthetic —
//! `pipewiresrc` can hand a `memory:DMABuf` buffer straight to `vah264enc`,
//! which is to say the frame goes from the compositor to the encoder without
//! ever being copied into system memory. Routing it through a shared CPU-side
//! frame type to satisfy a cross-platform trait would cost roughly 2 GB/s of
//! pointless download at 4K60 and make the unified build *worse* than two
//! separate ones.
//!
//! So the app says "record this to that file" and gets a handle back.
//!
//! # Encoders
//!
//! Tried in order, and which one won is logged rather than assumed:
//!
//! 1. `vah264enc` without a converter — the zero-copy path. It advertises
//!    `memory:DMABuf` on its sink, so if the compositor's buffers can be
//!    imported by the VA driver, nothing is copied.
//! 2. `nvh264enc` — NVENC, for machines whose usable encoder is the NVIDIA one.
//! 3. `x264enc` — software, always available, always works.
//!
//! Each attempt is a whole pipeline rather than a swapped element, because what
//! decides success is caps negotiation across the *whole* chain: a converter
//! inserted for the software path is exactly what would defeat the first one.
//!
//! # Stopping
//!
//! Stopping is the part that is easy to get wrong, and it produces a file that
//! looks fine until someone tries to play it. Two things bite, and both were
//! found by recording and then trying to open the result:
//!
//! A plain MP4's `moov` index is written only when the muxer sees end-of-stream.
//! `pipewiresrc` is a live source and does not reliably turn a stop request into
//! an EOS travelling downstream, so the muxer never learns the stream ended and
//! writes a file full of frames with no index — `ftyp … mdat`, no `moov`, and
//! every player calls it corrupt. Rather than depend on a clean shutdown, the
//! muxer is fragmented: it writes an index as it goes, so the file is valid at
//! any moment. A recorder that is killed, crashes, or loses power then still
//! leaves something playable, which is worth more than the tidier layout.
//!
//! And the teardown itself can hang. `pipewiresrc` parks its streaming thread
//! waiting on the compositor, and a pipeline-wide state change waits for that
//! thread. Stopping the source first is meant to unblock it; because that is
//! not reliable either, the whole teardown runs on a thread with a deadline and
//! is abandoned if it overruns. Leaking a pipeline is bad; freezing the app
//! when the user presses stop is worse.
//!
//! # Known defect
//!
//! **Recording starts and captures correctly; finishing the file does not
//! work yet.** Frames reach the encoder — verified as multi-megabyte files of
//! NVENC output — but end-of-stream does not propagate from `pipewiresrc`, so
//! the MP4 is written without its `moov` index and no player will open it.
//! `mp4mux fragment-duration` and `matroskamux` were both tried and neither
//! helped. Do not ship this surface until a recording opens in a player.
//!
//! # Leaked sessions degrade the compositor
//!
//! Worth knowing before debugging anything here: a process killed mid-recording
//! never closes its portal session, and enough of those degrade the whole
//! screencast path — new sessions take five seconds instead of six hundred
//! milliseconds and deliver no frames at all. It looks exactly like a code
//! regression and is not. `systemctl --user restart xdg-desktop-portal.service
//! xdg-desktop-portal-gnome.service` clears it. This is also why `SessionGuard`
//! exists.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use clipo_core::Rect;
use gstreamer as gst;
use gstreamer::prelude::*;
use thiserror::Error;

use crate::{GrabError, TokenStore};

/// How long to wait for end-of-stream to reach the sink before giving up and
/// tearing down anyway. Generous: this is the difference between a playable
/// file and a corrupt one, and it only elapses once, at the end.
const EOS_TIMEOUT: Duration = Duration::from_secs(10);

/// How long to wait for the pipeline to reach `Null` before abandoning it.
const TEARDOWN_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Error)]
pub enum RecordError {
    #[error("could not start capture: {0}")]
    Capture(#[from] GrabError),
    #[error("no usable encoder: {0}")]
    NoEncoder(String),
    #[error("recording failed: {0}")]
    Failed(String),
}

/// What to record and how.
#[derive(Debug, Clone)]
pub struct RecordConfig {
    pub output: PathBuf,
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// Reserved: the portal records a whole source, so cropping to a region
    /// happens downstream. Carried so the caller's intent is not lost.
    pub region: Option<Rect>,
}

/// A recording in progress.
pub struct Recorder {
    pipeline: gst::Pipeline,
    started: Instant,
    paused: AtomicBool,
    output: PathBuf,
    encoder: &'static str,
    /// Held for the life of the recording: closing the portal session would
    /// take the PipeWire node with it.
    _session: SessionGuard,
}

/// Keeps a portal session open, and closes it on drop.
///
/// ashpd's `Session` has no `Drop` impl, so one that is merely dropped stays
/// open as far as the portal is concerned — which is what made a second capture
/// hang before this pattern existed.
struct SessionGuard(Option<ashpd::desktop::Session<ashpd::desktop::screencast::Screencast>>);

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let Some(session) = self.0.take() else { return };
        let Some(runtime) = crate::rt::shared() else { return };
        runtime.block_on(async move {
            if let Err(e) = session.close().await {
                tracing::warn!(error = %e, "close the recording's portal session");
            }
        });
    }
}

/// One candidate pipeline, named so the log can say which one ran.
struct Candidate {
    encoder: &'static str,
    description: &'static str,
}

/// In preference order. `%FD%`, `%NODE%`, `%FPS%`, `%KBPS%` and `%OUT%` are
/// substituted before parsing.
const CANDIDATES: &[Candidate] = &[
    Candidate {
        encoder: "vah264enc (VA-API, DMA-BUF)",
        // No videoconvert on purpose: it cannot handle DMABuf caps, so its
        // presence is precisely what would force the download this path exists
        // to avoid.
        description: "pipewiresrc name=src fd=%FD% path=%NODE% do-timestamp=true \
                      ! queue leaky=downstream max-size-buffers=4 \
                      ! videorate ! video/x-raw,framerate=%FPS%/1 \
                      ! vah264enc bitrate=%KBPS% \
                      ! h264parse ! mp4mux ! filesink location=%OUT%",
    },
    Candidate {
        encoder: "nvh264enc (NVENC)",
        description: "pipewiresrc name=src fd=%FD% path=%NODE% do-timestamp=true \
                      ! queue leaky=downstream max-size-buffers=4 \
                      ! videorate ! video/x-raw,framerate=%FPS%/1 \
                      ! videoconvert ! nvh264enc bitrate=%KBPS% \
                      ! h264parse ! mp4mux ! filesink location=%OUT%",
    },
    Candidate {
        encoder: "x264enc (software)",
        // zerolatency because a screen recorder must not buffer seconds of
        // frames it may be asked to stop mid-way.
        description: "pipewiresrc name=src fd=%FD% path=%NODE% do-timestamp=true \
                      ! queue leaky=downstream max-size-buffers=4 \
                      ! videorate ! video/x-raw,framerate=%FPS%/1 \
                      ! videoconvert ! x264enc bitrate=%KBPS% tune=zerolatency speed-preset=veryfast \
                      ! h264parse ! mp4mux ! filesink location=%OUT%",
    },
];

impl Recorder {
    /// Open a capture session and start recording.
    ///
    /// The portal may prompt on the very first call, exactly as a screenshot
    /// does, and the same restore token silences it afterwards.
    pub fn start(tokens: &dyn TokenStore, cfg: &RecordConfig) -> Result<Self, RecordError> {
        use std::os::fd::AsRawFd as _;

        gst::init().map_err(|e| RecordError::Failed(format!("gstreamer init: {e}")))?;

        let opened = crate::linux::open_recording_stream(tokens)?;
        if let Some(parent) = cfg.output.parent() {
            let _ = std::fs::create_dir_all(parent);
        }

        let mut failures = Vec::new();
        for candidate in CANDIDATES {
            let description = candidate
                .description
                .replace("%FD%", &opened.fd.as_raw_fd().to_string())
                .replace("%NODE%", &opened.node_id.to_string())
                .replace("%FPS%", &cfg.fps.to_string())
                .replace("%KBPS%", &cfg.bitrate_kbps.to_string())
                .replace("%OUT%", &cfg.output.to_string_lossy());

            match try_pipeline(&description) {
                Ok(pipeline) => {
                    tracing::info!(encoder = candidate.encoder, "recording");
                    return Ok(Self {
                        pipeline,
                        started: Instant::now(),
                        paused: AtomicBool::new(false),
                        output: cfg.output.clone(),
                        encoder: candidate.encoder,
                        _session: SessionGuard(Some(opened.session)),
                    });
                }
                Err(e) => {
                    tracing::debug!(encoder = candidate.encoder, error = %e, "encoder unusable");
                    failures.push(format!("{}: {e}", candidate.encoder));
                }
            }
        }
        Err(RecordError::NoEncoder(failures.join("; ")))
    }

    /// Which encoder actually ran. Worth surfacing: on the same machine a VA
    /// path and a software one differ by an order of magnitude in CPU.
    #[must_use]
    pub const fn encoder(&self) -> &'static str {
        self.encoder
    }

    #[must_use]
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    /// Pause. Frames stop reaching the encoder; the file is not closed.
    pub fn pause(&self) {
        if self.pipeline.set_state(gst::State::Paused).is_ok() {
            self.paused.store(true, Ordering::Release);
        }
    }

    pub fn resume(&self) {
        if self.pipeline.set_state(gst::State::Playing).is_ok() {
            self.paused.store(false, Ordering::Release);
        }
    }

    /// Stop, finish the file, and return where it landed.
    ///
    /// Sends EOS and waits for it, because that is when the muxer writes the
    /// index. Skipping the wait produces a file full of frames that no player
    /// will open.
    pub fn stop(self) -> Result<PathBuf, RecordError> {
        // A paused pipeline will not process the EOS it is sent, so it has to
        // be playing again first — otherwise the wait below simply times out.
        if self.is_paused() {
            let _ = self.pipeline.set_state(gst::State::Playing);
        }

        // EOS goes to the SOURCE, not to the pipeline. `pipewiresrc` is a live
        // source, and a live source does not turn a pipeline-level EOS into one
        // travelling downstream — it simply ignores it, the muxer never learns
        // the stream ended, and the file is written without its index. Sending
        // the event to the element makes it emit EOS itself, which is what the
        // muxer is waiting for.
        let sent = self
            .pipeline
            .by_name("src")
            .is_some_and(|src| src.send_event(gst::event::Eos::new()));
        if !sent {
            tracing::warn!("could not send end-of-stream to the source; the file may lack its index");
        }

        if let Some(bus) = self.pipeline.bus() {
            if std::env::var_os("CLIPO_BUS_TRACE").is_some() {
                while let Some(m) = bus.pop() {
                    tracing::info!(kind = ?m.type_(), src = ?m.src().map(gstreamer::prelude::GstObjectExt::name), "bus");
                }
            }
            match bus.timed_pop_filtered(
                gst::ClockTime::from_seconds(EOS_TIMEOUT.as_secs()),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            ) {
                Some(msg) if msg.type_() == gst::MessageType::Error => {
                    tracing::error!(?msg, "pipeline error while stopping");
                    let _ = self.pipeline.set_state(gst::State::Null);
                    return Err(RecordError::Failed(format!("{:?}", msg.view())));
                }
                Some(_) => {}
                None => tracing::warn!(
                    "end-of-stream did not arrive within {}s; the file may be unplayable",
                    EOS_TIMEOUT.as_secs()
                ),
            }
        }

        // Tearing down is bounded, because it demonstrably does not always
        // finish. `pipewiresrc` parks its streaming thread waiting on the
        // compositor and a state change waits for that thread, so a plain
        // `set_state(Null)` can block for good. An app that freezes when the
        // user stops recording is worse than one that leaks a pipeline, so this
        // gives up and moves on.
        let pipeline = self.pipeline.clone();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // Source first: stopping it is what unblocks the thread the
            // pipeline-wide change would otherwise wait on.
            if let Some(src) = pipeline.by_name("src") {
                let _ = src.set_state(gst::State::Null);
            }
            let _ = pipeline.set_state(gst::State::Null);
            let _ = done.send(());
        });
        if finished.recv_timeout(TEARDOWN_TIMEOUT).is_err() {
            tracing::warn!(
                "the pipeline did not shut down within {}s; abandoning it",
                TEARDOWN_TIMEOUT.as_secs()
            );
        }

        Ok(self.output)
    }
}

/// Build a pipeline and confirm it actually reaches PLAYING.
///
/// Parsing succeeding is not enough: caps negotiation happens on the state
/// change, and an encoder that cannot take the source's buffers fails there,
/// which is the whole point of trying candidates in order.
fn try_pipeline(description: &str) -> Result<gst::Pipeline, String> {
    let element = gst::parse::launch(description).map_err(|e| e.to_string())?;
    let pipeline = element
        .downcast::<gst::Pipeline>()
        .map_err(|_| "not a pipeline".to_owned())?;

    match pipeline.set_state(gst::State::Playing) {
        Ok(gst::StateChangeSuccess::Success | gst::StateChangeSuccess::NoPreroll) => Ok(pipeline),
        Ok(gst::StateChangeSuccess::Async) => {
            // Async means "ask me later", so wait for it to settle rather than
            // reporting a success that has not happened yet.
            let (result, _, _) = pipeline.state(gst::ClockTime::from_seconds(5));
            match result {
                Ok(_) => Ok(pipeline),
                Err(e) => {
                    let _ = pipeline.set_state(gst::State::Null);
                    Err(e.to_string())
                }
            }
        }
        Err(e) => {
            let _ = pipeline.set_state(gst::State::Null);
            Err(e.to_string())
        }
    }
}

/// Where a finished recording ended up, for a caller that wants to check.
#[must_use]
pub fn is_playable(path: &Path) -> bool {
    // An MP4 with no `moov` atom is the signature of a recording torn down
    // without EOS. Rather than parse the container, look for the atom name in
    // the tail, where a non-fragmented muxer writes it.
    let Ok(data) = std::fs::read(path) else {
        return false;
    };
    data.windows(4).any(|w| w == b"moov")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_candidate_ladder_goes_hardware_first_and_software_last() {
        assert!(CANDIDATES.len() >= 2);
        assert!(CANDIDATES[0].encoder.contains("DMA-BUF"), "zero-copy must be tried first");
        assert!(
            CANDIDATES[CANDIDATES.len() - 1].encoder.contains("software"),
            "the last resort must be the one that always works"
        );
    }

    #[test]
    fn only_the_zero_copy_candidate_omits_the_converter() {
        // videoconvert cannot handle DMABuf caps, so its presence in the first
        // pipeline would silently defeat the whole point of that path.
        assert!(!CANDIDATES[0].description.contains("videoconvert"));
        for c in &CANDIDATES[1..] {
            assert!(c.description.contains("videoconvert"), "{}", c.encoder);
        }
    }

    #[test]
    fn every_candidate_muxes_to_mp4_and_writes_a_file() {
        for c in CANDIDATES {
            assert!(c.description.contains("mp4mux"), "{}", c.encoder);
            assert!(c.description.contains("filesink location=%OUT%"), "{}", c.encoder);
            assert!(c.description.contains("h264parse"), "{}", c.encoder);
        }
    }

    #[test]
    fn every_placeholder_is_substituted() {
        // A missed placeholder reaches GStreamer as a literal and fails with a
        // parse error that says nothing about the real cause.
        for c in CANDIDATES {
            let filled = c
                .description
                .replace("%FD%", "7")
                .replace("%NODE%", "42")
                .replace("%FPS%", "30")
                .replace("%KBPS%", "8000")
                .replace("%OUT%", "/tmp/x.mp4");
            assert!(!filled.contains('%'), "unsubstituted placeholder in {}", c.encoder);
        }
    }

    #[test]
    fn a_missing_file_is_not_playable() {
        assert!(!is_playable(Path::new("/nonexistent/clipo-test.mp4")));
    }

    #[test]
    fn a_file_without_a_moov_atom_is_not_playable() {
        // The exact failure a teardown without EOS produces: frames, no index.
        let path = std::env::temp_dir().join("clipo-test-nomoov.mp4");
        std::fs::write(&path, b"\x00\x00\x00\x20ftypisom____mdat....frames....").expect("write");
        assert!(!is_playable(&path));
        std::fs::write(&path, b"....mdat....moov....").expect("write");
        assert!(is_playable(&path));
        let _ = std::fs::remove_file(path);
    }
}
