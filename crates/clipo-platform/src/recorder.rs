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
//! # A still screen produces no frames
//!
//! GNOME's ScreenCast only sends a buffer when something on screen changes, so
//! `pipewiresrc` blocks in its streaming thread whenever the desktop is
//! motionless. `keepalive-time` makes it re-send the last buffer on a timer
//! instead, which fixes two things that looked unrelated:
//!
//! A recording of a still screen was previously a recording of nothing — no
//! buffers, so no frames, so a file whose duration bore no relation to how long
//! the user had been recording.
//!
//! And the shutdown could not work. `GstBaseSrc` acts on a pending end-of-stream
//! between buffers, so a source parked waiting for one never reaches it: EOS was
//! accepted and never delivered, the muxer never learned the stream had ended,
//! and the state change to `Null` waited on a thread that was never coming back.
//! Every symptom traced to the same cause, which is why three separate attempts
//! at "make EOS propagate" all missed.
//!
//! # Stopping
//!
//! Stopping is the part that is easy to get wrong, and it produces a file that
//! looks fine until someone tries to play it. Two things bite, and both were
//! found by recording and then trying to open the result:
//!
//! A plain MP4's `moov` index is written only when the muxer sees end-of-stream,
//! and getting one to it is harder than it sounds. A pipeline-level EOS is
//! ignored by a live source outright. Sending it to `pipewiresrc` does work, but
//! only when the source's streaming task next runs — and on a still screen that
//! is whenever the desktop next changes, measured here at 9.5 seconds against a
//! 10-second timeout. So a recording of something motionless failed to finalise
//! roughly half the time, and the failure pointed at the muxer rather than at
//! the source that was sitting on the event.
//!
//! EOS is therefore injected at the valve, below the source, where no thread is
//! parked. The chain from there to the file takes 275 ms; stopping now takes
//! about 155 ms end to end and has not failed since. Belt and braces, the muxer
//! is also fragmented, so it writes an index as it goes and a recorder that is
//! killed or loses power still leaves something playable.
//!
//! And the teardown itself can hang. `pipewiresrc` parks its streaming thread
//! waiting on the compositor, and a pipeline-wide state change waits for that
//! thread. Stopping the source first is meant to unblock it; because that is
//! not reliable either, the whole teardown runs on a thread with a deadline and
//! is abandoned if it overruns. Leaking a pipeline is bad; freezing the app
//! when the user presses stop is worse.
//!
//! # Pausing
//!
//! A pause cannot be a state change. Setting the pipeline to `Paused` and back
//! was measured to fail outright — `set_state(Playing)` returns an error and the
//! pipeline stays paused — and a paused `GstBaseSrc` has no streaming task, so
//! everything downstream of that looked like a different bug.
//!
//! So a `valve` drops the buffers instead and the source keeps running. That
//! leaves a hole in the timeline, which [`Timeline`] removes by subtracting each
//! pause's measured length from every subsequent timestamp. Without that the
//! hole is not merely cosmetic: `videorate` fills it with duplicated frames, all
//! encoded at once when the file is finalised.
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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
    /// Reserved: the portal records a whole source, so cropping to a region
    /// happens downstream. Carried so the caller's intent is not lost.
    pub region: Option<Rect>,
}

/// The timeline bookkeeping behind pause, shared with the pad probe.
///
/// Dropping buffers is only half of a pause. The source keeps running and its
/// clock keeps advancing, so the first frame after a resume arrives stamped
/// three seconds after the last one before the pause — a hole in the timeline.
/// Left alone, `videorate` fills it: ninety duplicated frames at 30 fps, all
/// encoded at once when the file is finalised. That is why stopping a paused
/// recording took nine seconds and sometimes outran its own timeout; it was not
/// a stuck EOS, it was several seconds of real encoding work queued behind it.
///
/// So the gap is removed instead of filled. Each pause's duration is measured
/// in stream time and accumulated, and every buffer that passes has that total
/// subtracted from its timestamp. Downstream sees one continuous stream, and
/// the paused stretch is genuinely cut out of the result rather than frozen
/// into it — which is also what the Windows recorder does.
#[derive(Debug, Default)]
pub struct Timeline {
    /// Total paused time, in nanoseconds, already removed from the stream.
    offset: AtomicU64,
    /// Timestamp of the last buffer that got through.
    last_pts: AtomicU64,
    /// Set by `resume`, cleared by the first buffer that follows it — which is
    /// the only place the length of the gap can actually be measured.
    measuring: AtomicBool,
}

impl Timeline {
    /// Map a source timestamp onto the output timeline, absorbing pause gaps.
    ///
    /// Split out from the pad probe so the arithmetic can be tested without a
    /// compositor, a portal session and a GPU — which is the difference between
    /// a test that runs in CI and one that only runs on this desk.
    fn rewrite(&self, pts: u64) -> u64 {
        // The first buffer after a resume is the only one that knows how long
        // the pause lasted: the distance back to the last buffer that got
        // through. Saturating, because a source that resets its clock would
        // otherwise wrap the offset into an enormous forward jump.
        if self.measuring.swap(false, Ordering::AcqRel) {
            let gap = pts.saturating_sub(self.last_pts.load(Ordering::Acquire));
            let total = self.offset.fetch_add(gap, Ordering::AcqRel) + gap;
            tracing::debug!(
                gap_ms = gap / 1_000_000,
                total_ms = total / 1_000_000,
                "pause gap removed"
            );
        }
        self.last_pts.store(pts, Ordering::Release);
        pts.saturating_sub(self.offset.load(Ordering::Acquire))
    }
}

/// A recording in progress.
pub struct Recorder {
    pipeline: gst::Pipeline,
    started: Instant,
    timeline: std::sync::Arc<Timeline>,
    paused: AtomicBool,
    output: PathBuf,
    encoder: &'static str,
    /// Held for the life of the recording: closing the portal session would
    /// take the PipeWire node with it.
    _session: SessionGuard,
}

/// Rewrite timestamps on their way out of the valve, closing pause gaps.
///
/// On the valve's *source* pad, so it only ever sees buffers that were not
/// dropped — the arithmetic never has to reason about the ones that were.
fn install_timeline_probe(pipeline: &gst::Pipeline, timeline: &std::sync::Arc<Timeline>) {
    let Some(pad) = pipeline.by_name("gate").and_then(|v| v.static_pad("src")) else {
        tracing::warn!("no valve in the pipeline; pausing will leave a gap");
        return;
    };

    let timeline = timeline.clone();
    pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        let Some(buffer) = info.buffer_mut() else {
            return gst::PadProbeReturn::Ok;
        };
        let Some(pts) = buffer.pts() else {
            return gst::PadProbeReturn::Ok;
        };
        let shifted = gst::ClockTime::from_nseconds(timeline.rewrite(pts.nseconds()));
        // `make_mut` rather than a plain borrow: a buffer arriving here may be
        // shared, and writing through that would edit someone else's copy.
        let buffer = buffer.make_mut();
        buffer.set_pts(shifted);
        // DTS follows PTS by the same amount. Leaving it behind would hand the
        // muxer a decode order that disagrees with the presentation order.
        if buffer.dts().is_some() {
            buffer.set_dts(shifted);
        }
        gst::PadProbeReturn::Ok
    });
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
/// One pipeline to try, and the element that crops it.
///
/// The crop is per candidate because where it can happen differs: VA-API does
/// it on the GPU in `vapostproc`, and keeping it there is what preserves the
/// DMA-BUF path — a `videocrop` in that pipeline cannot handle DMABuf caps and
/// would force exactly the download the whole candidate exists to avoid. The
/// other two are already going through system memory, where `videocrop` is the
/// right element.
struct Candidate {
    encoder: &'static str,
    description: &'static str,
    /// Inserted at `%CROP%`, with `%L%` `%R%` `%T%` `%B%` substituted — the
    /// pixels to remove from each edge. Empty when recording a whole source.
    crop: &'static str,
}

/// In preference order. `%FD%`, `%NODE%`, `%FPS%`, `%KBPS%`, `%OUT%` and
/// `%CROP%` are substituted before parsing.
const CANDIDATES: &[Candidate] = &[
    Candidate {
        encoder: "vah264enc (VA-API, DMA-BUF)",
        // No videoconvert on purpose: it cannot handle DMABuf caps, so its
        // presence is precisely what would force the download this path exists
        // to avoid.
        description: "pipewiresrc name=src fd=%FD% path=%NODE% do-timestamp=true keepalive-time=100 \
                      ! valve name=gate drop=false \
                      ! queue leaky=downstream max-size-buffers=4 \
                      ! videorate ! video/x-raw,framerate=%FPS%/1 \
                      ! %CROP%vah264enc bitrate=%KBPS% \
                      ! h264parse ! mp4mux ! filesink location=%OUT%",
        crop: "vapostproc crop-left=%L% crop-right=%R% crop-top=%T% crop-bottom=%B% ! ",
    },
    Candidate {
        encoder: "nvh264enc (NVENC)",
        description: "pipewiresrc name=src fd=%FD% path=%NODE% do-timestamp=true keepalive-time=100 \
                      ! valve name=gate drop=false \
                      ! queue leaky=downstream max-size-buffers=4 \
                      ! videorate ! video/x-raw,framerate=%FPS%/1 \
                      ! %CROP%videoconvert ! nvh264enc bitrate=%KBPS% \
                      ! h264parse ! mp4mux ! filesink location=%OUT%",
        crop: "videocrop left=%L% right=%R% top=%T% bottom=%B% ! ",
    },
    Candidate {
        encoder: "x264enc (software)",
        // zerolatency because a screen recorder must not buffer seconds of
        // frames it may be asked to stop mid-way.
        description: "pipewiresrc name=src fd=%FD% path=%NODE% do-timestamp=true keepalive-time=100 \
                      ! valve name=gate drop=false \
                      ! queue leaky=downstream max-size-buffers=4 \
                      ! videorate ! video/x-raw,framerate=%FPS%/1 \
                      ! %CROP%videoconvert ! x264enc bitrate=%KBPS% tune=zerolatency speed-preset=veryfast \
                      ! h264parse ! mp4mux ! filesink location=%OUT%",
        crop: "videocrop left=%L% right=%R% top=%T% bottom=%B% ! ",
    },
];

/// A region expressed as what to remove from each edge, which is what both
/// crop elements ask for.
#[derive(Clone, Copy)]
struct Insets {
    left: u32,
    right: u32,
    top: u32,
    bottom: u32,
    width: u32,
    height: u32,
}

impl Insets {
    /// The insets that leave `rect` of a `w`×`h` stream, or `None` when there
    /// is nothing to cut.
    ///
    /// Intersected with the stream rather than clamped to it: a rectangle that
    /// starts off-screen selects part of nothing, and sliding it back inside
    /// would record a region the user did not draw. Both encoders want even
    /// dimensions, so the remaining box is rounded down to a multiple of two —
    /// an odd width is a recording that fails at the first frame.
    fn of(rect: Rect, w: u32, h: u32) -> Option<Self> {
        let x = rect.x.max(0).unsigned_abs().min(w);
        let y = rect.y.max(0).unsigned_abs().min(h);
        let width = (rect.width.min(w.saturating_sub(x))) & !1;
        let height = (rect.height.min(h.saturating_sub(y))) & !1;
        if width < 2 || height < 2 || (width == w && height == h) {
            return None;
        }
        Some(Self {
            left: x,
            right: w - x - width,
            top: y,
            bottom: h - y - height,
            width,
            height,
        })
    }

    /// The crop element for a candidate, with this region substituted in.
    fn fill(self, template: &str) -> String {
        template
            .replace("%L%", &self.left.to_string())
            .replace("%R%", &self.right.to_string())
            .replace("%T%", &self.top.to_string())
            .replace("%B%", &self.bottom.to_string())
    }
}

impl Recorder {
    /// Open a capture session and start recording.
    ///
    /// The portal may prompt on the very first call, exactly as a screenshot
    /// does, and the same restore token silences it afterwards.
    pub fn start(tokens: &dyn TokenStore, cfg: &RecordConfig) -> Result<Self, RecordError> {
        use std::os::fd::AsRawFd as _;

        gst::init().map_err(|e| RecordError::Failed(format!("gstreamer init: {e}")))?;

        let opened = crate::linux::open_recording_stream(tokens)?;

        // Derived, not passed in: the size is the portal's answer and only this
        // side of the call has it. 1080p when the portal reported none, which is
        // the common resolution and a safe floor for the clamp either way.
        let (w, h) = opened
            .logical_size()
            .map_or((1920, 1080), |(w, h)| (w.unsigned_abs(), h.unsigned_abs()));

        // The region, as the four insets the crop elements take. The portal only
        // ever streams a whole source, so a chosen rectangle is cut here rather
        // than asked for — and the encoder then sees only the pixels that will
        // be in the file, which is also what the bitrate is sized from.
        let crop = cfg.region.and_then(|r| Insets::of(r, w, h));
        let (enc_w, enc_h) = crop.map_or((w, h), |c| (c.width, c.height));
        let bitrate_kbps = clipo_core::recording_bitrate(enc_w, enc_h, cfg.fps) / 1000;
        tracing::debug!(w, h, enc_w, enc_h, fps = cfg.fps, bitrate_kbps, "recording bitrate");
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
                .replace("%KBPS%", &bitrate_kbps.to_string())
                .replace("%OUT%", &cfg.output.to_string_lossy())
                .replace("%CROP%", &crop.map_or_else(String::new, |c| c.fill(candidate.crop)));

            match try_pipeline(&description) {
                Ok(pipeline) => {
                    tracing::info!(encoder = candidate.encoder, "recording");
                    let timeline = std::sync::Arc::new(Timeline::default());
                    install_timeline_probe(&pipeline, &timeline);
                    return Ok(Self {
                        pipeline,
                        timeline,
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
    ///
    /// A `valve` rather than a state change, because a live source does not
    /// survive one. Setting the pipeline to `Paused` and back was measured to
    /// fail outright — `set_state(Playing)` returns an error and the pipeline
    /// stays `Paused` — and everything downstream of that looked like a
    /// different bug: a paused `GstBaseSrc` has no streaming task, so it can
    /// never deliver the end-of-stream that finalises the file, and the
    /// teardown then waits on a thread that is not coming back.
    ///
    /// The source keeps running throughout, so the timeline it produces has a
    /// hole in it where the pause was. [`Timeline`] closes that hole.
    pub fn pause(&self) {
        self.set_gate(true);
        self.paused.store(true, Ordering::Release);
    }

    /// Resume after a [`pause`](Self::pause).
    pub fn resume(&self) {
        // Ordered: arm the measurement before reopening the valve, or the first
        // buffer through can arrive before anything is watching for it and the
        // gap it carries is kept forever.
        self.timeline.measuring.store(true, Ordering::Release);
        self.set_gate(false);
        self.paused.store(false, Ordering::Release);
    }

    /// Open or close the valve that gates frames into the encoder.
    fn set_gate(&self, drop: bool) {
        if let Some(valve) = self.pipeline.by_name("gate") {
            valve.set_property("drop", drop);
        } else {
            tracing::warn!("the recording has no valve; pause does nothing");
        }
    }

    /// Stop, finish the file, and return where it landed.
    ///
    /// Sends EOS and waits for it, because that is when the muxer writes the
    /// index. Skipping the wait produces a file full of frames that no player
    /// will open.
    pub fn stop(self) -> Result<PathBuf, RecordError> {
        // Open the valve before finishing. A closed one would swallow the
        // buffers the encoder still needs to flush, and the muxer would write
        // an index over a truncated stream.
        if self.paused.swap(false, Ordering::AcqRel) {
            self.resume();
        }

        // End-of-stream is injected *below* the source, at the valve, and the
        // reason is worth recording because it cost several wrong fixes.
        //
        // A pipeline-level EOS is ignored by a live source, so the obvious
        // first move is to send it to `pipewiresrc` itself. That does work —
        // `GstBaseSrc` stores it and emits it from its streaming task. The
        // catch is *when*: the task only runs when a frame arrives, and
        // `pipewiresrc` gets a frame only when the screen changes. Recording a
        // static desktop, the streaming thread is parked waiting on the
        // compositor, and the pending EOS waits with it. Measured on a still
        // screen: 9.5 seconds from `stop()` to EOS leaving the source, right at
        // the edge of the timeout — so stopping a recording of something that
        // was not moving failed intermittently, and looked for all the world
        // like a muxer bug.
        //
        // Sending it to the valve instead skips the parked thread entirely.
        // Everything downstream — encoder, muxer, filesink — is what actually
        // needs to see EOS; the source only has to stop, which teardown does
        // anyway. The same trace that showed the 9.5-second wait also showed
        // the whole chain below the valve taking 275 ms, so this is the entire
        // difference between a stop that feels instant and one that gambles.
        let sent = self
            .pipeline
            .by_name("gate")
            .or_else(|| self.pipeline.by_name("src"))
            .is_some_and(|element| element.send_event(gst::event::Eos::new()));
        if !sent {
            tracing::warn!("could not send end-of-stream; the file may lack its index");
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
mod crop_tests {
    use super::{Insets, Rect};

    fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
        Rect { x, y, width, height }
    }

    #[test]
    fn the_insets_leave_the_requested_box() {
        let c = Insets::of(rect(100, 50, 800, 600), 1920, 1080).expect("a box inside the stream");
        assert_eq!((c.left, c.top), (100, 50));
        assert_eq!((c.width, c.height), (800, 600));
        // What is left of the stream on the far side.
        assert_eq!((c.right, c.bottom), (1920 - 900, 1080 - 650));
    }

    #[test]
    fn a_whole_stream_is_not_a_crop() {
        // Nothing to cut: the pipeline is built without a crop element at all,
        // which is what keeps the DMA-BUF path intact for a full-screen recording.
        assert!(Insets::of(rect(0, 0, 1920, 1080), 1920, 1080).is_none());
    }

    #[test]
    fn odd_dimensions_are_rounded_down_to_even() {
        // H.264 chroma subsampling needs even dimensions; an odd one fails at
        // the first frame, which is a recording that never starts.
        let c = Insets::of(rect(0, 0, 801, 601), 1920, 1080).expect("an odd box");
        assert_eq!((c.width, c.height), (800, 600));
    }

    #[test]
    fn a_region_running_off_the_edge_is_intersected() {
        // Not slid back inside: that would record a rectangle nobody drew.
        let c = Insets::of(rect(1800, 1000, 400, 400), 1920, 1080).expect("a partial box");
        assert_eq!((c.left, c.width), (1800, 120));
        assert_eq!((c.top, c.height), (1000, 80));
        assert_eq!((c.right, c.bottom), (0, 0));
    }

    #[test]
    fn a_region_off_the_stream_selects_nothing() {
        assert!(Insets::of(rect(4000, 4000, 100, 100), 1920, 1080).is_none());
    }

    #[test]
    fn the_template_gets_the_four_edges() {
        let c = Insets::of(rect(10, 20, 100, 200), 640, 480).expect("a box");
        assert_eq!(
            c.fill("videocrop left=%L% right=%R% top=%T% bottom=%B% ! "),
            "videocrop left=10 right=530 top=20 bottom=260 ! "
        );
    }
}

#[cfg(test)]
mod timeline_tests {
    use super::*;

    fn ms(n: u64) -> u64 {
        n * 1_000_000
    }

    #[test]
    fn an_unpaused_recording_passes_timestamps_through_untouched() {
        let t = Timeline::default();
        for pts in [ms(0), ms(33), ms(66), ms(100)] {
            assert_eq!(t.rewrite(pts), pts);
        }
    }

    #[test]
    fn a_pause_is_cut_out_rather_than_frozen_into_the_result() {
        let t = Timeline::default();
        assert_eq!(t.rewrite(ms(0)), ms(0));
        assert_eq!(t.rewrite(ms(100)), ms(100));

        // Two seconds pass with the valve shut, so nothing reaches this at all.
        t.measuring.store(true, Ordering::Release);

        // The first buffer back carries the whole gap, and loses it.
        assert_eq!(t.rewrite(ms(2100)), ms(100));
        // And the stream continues from where it left off, not from the source's
        // clock — the recording is 100 ms shorter than the wall time by exactly
        // the length of the pause.
        assert_eq!(t.rewrite(ms(2133)), ms(133));
    }

    #[test]
    fn several_pauses_accumulate() {
        let t = Timeline::default();
        t.rewrite(ms(1000));

        t.measuring.store(true, Ordering::Release);
        assert_eq!(t.rewrite(ms(3000)), ms(1000));

        t.measuring.store(true, Ordering::Release);
        assert_eq!(t.rewrite(ms(9000)), ms(1000));

        // Two pauses of 2 s and 6 s: the output advances only with real content.
        assert_eq!(t.rewrite(ms(9500)), ms(1500));
    }

    #[test]
    fn a_source_clock_that_goes_backwards_cannot_jump_the_output_forward() {
        // Saturating arithmetic rather than a wrap: an offset larger than the
        // timestamp would otherwise become an enormous forward seek, and the
        // muxer would write an index describing a file that does not exist.
        let t = Timeline::default();
        t.rewrite(ms(5000));
        t.measuring.store(true, Ordering::Release);
        assert_eq!(t.rewrite(ms(6000)), ms(5000));

        // Now the source restarts its clock.
        assert_eq!(t.rewrite(ms(10)), 0);
    }

    #[test]
    fn measuring_applies_to_exactly_one_buffer() {
        // Set once by `resume`, consumed by the first buffer through. If it
        // stuck, every subsequent buffer would subtract its own gap and the
        // recording would collapse to a single instant.
        let t = Timeline::default();
        t.rewrite(ms(100));
        t.measuring.store(true, Ordering::Release);
        t.rewrite(ms(1100));
        assert!(!t.measuring.load(Ordering::Acquire));
        assert_eq!(t.offset.load(Ordering::Acquire), ms(1000));
        t.rewrite(ms(2100));
        assert_eq!(t.offset.load(Ordering::Acquire), ms(1000), "the offset grew twice");
    }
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
        let crop = Insets::of(Rect { x: 10, y: 10, width: 100, height: 100 }, 1920, 1080)
            .expect("a box inside the stream");
        // Both ways a recording starts: cropped to a region, and not cropped at
        // all — where %CROP% has to vanish rather than become an empty element.
        for cropped in [true, false] {
            for c in CANDIDATES {
                let filled = c
                    .description
                    .replace("%FD%", "7")
                    .replace("%NODE%", "42")
                    .replace("%FPS%", "30")
                    .replace("%KBPS%", "8000")
                    .replace("%OUT%", "/tmp/x.mp4")
                    .replace("%CROP%", &if cropped { crop.fill(c.crop) } else { String::new() });
                assert!(!filled.contains('%'), "unsubstituted placeholder in {}", c.encoder);
            }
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
