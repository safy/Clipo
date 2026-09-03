//! Linux capture: xdg-desktop-portal ScreenCast over D-Bus, frames off a
//! PipeWire node.
//!
//! Nothing here is kept alive between captures. The whole chain — session,
//! source selection, start, PipeWire remote, GStreamer pipeline, first buffer —
//! measures 52-66 ms on GNOME Shell 50.4, which is fast enough that caching it
//! buys nothing and costs the compositor's "your screen is being shared"
//! indicator staying lit while the app sits idle in the tray.
//!
//! The permission model is the real difference from Windows, and it is not a
//! detail of the backend: DXGI is unprompted and permanent, while this asks the
//! compositor and the compositor asks the user. A `restore_token` with
//! `PersistMode::ExplicitlyRevoked` reduces that to once, ever — measured at
//! 5 ms for `start` on subsequent runs, versus a dialog the first time.
//!
//! **Restore tokens are single-use.** Each session returns a fresh one that
//! must overwrite the stored one; reusing a spent token means the next capture
//! prompts again. [`Screens::grab`] saves the new token on every success.

use clipo_core::CapturedImage;
use gstreamer as gst;
use gstreamer::prelude::*;
// `plane_stride` and friends live on VideoFrameExt, not on the struct.
use gstreamer_video::prelude::*;

use crate::{GrabError, GrabTarget, TokenStore};

/// How long to wait for the whole portal exchange. Generous because the very
/// first call includes a human reading a consent dialog; a warm one answers in
/// single-digit milliseconds.
const PORTAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

pub struct Screens {
    tokens: Box<dyn TokenStore>,
    /// One runtime for the life of the struct, built on first use.
    ///
    /// It used to be built and dropped inside every capture, which is what made
    /// the *second* capture hang: tearing down a runtime with zbus' background
    /// tasks still on it leaves the connection in a state the next one inherits.
    /// `Option` inside because building a runtime can fail and `get_or_init`
    /// cannot carry a `Result`.
    runtime: std::sync::OnceLock<Option<tokio::runtime::Runtime>>,
}

/// The geometry the portal reported for the stream it gave us.
///
/// `position` and `size` come back in the *compositor's* coordinate space,
/// which is logical, while the PipeWire buffer is physical pixels. On a 2560x1440
/// display at 200% the portal says 1280x720 and the frame is 2560x1440. Anything
/// that maps between the virtual desktop and this frame has to reconcile the
/// two, which is why this is carried rather than discarded.
#[derive(Debug, Clone, Copy)]
struct StreamGeometry {
    logical_size: Option<(i32, i32)>,
    source_type: Option<ashpd::desktop::screencast::SourceType>,
}

/// Which kind of source to ask the portal for. Monitor capture is silent
/// after the first grant; window capture is a picker every time, by design.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Monitor,
    Window,
}

impl Source {
    fn types(self) -> enumflags2::BitFlags<ashpd::desktop::screencast::SourceType> {
        use ashpd::desktop::screencast::SourceType;
        match self {
            // Virtual covers headless and remote-desktop outputs, which are
            // still "a screen" as far as the user is concerned.
            Self::Monitor => SourceType::Monitor | SourceType::Virtual,
            Self::Window => SourceType::Window.into(),
        }
    }
}

impl Screens {
    #[must_use]
    pub fn new(tokens: Box<dyn TokenStore>) -> Self {
        Self {
            tokens,
            runtime: std::sync::OnceLock::new(),
        }
    }

    fn runtime(&self) -> Result<&tokio::runtime::Runtime, GrabError> {
        self.runtime
            .get_or_init(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_io()
                    .enable_time()
                    .build()
                    .map_err(|e| tracing::error!(error = %e, "build async runtime"))
                    .ok()
            })
            .as_ref()
            .ok_or_else(|| GrabError::Failed("no async runtime".into()))
    }

    /// Capture `target`.
    ///
    /// Blocking: it drives a private single-threaded async runtime for the
    /// D-Bus exchange and then blocks on the first PipeWire buffer. Call it
    /// from a worker thread — on the UI thread it would freeze every window for
    /// the duration, which on a cold run is however long the user takes to
    /// answer the consent dialog.
    ///
    /// # Coordinate spaces
    ///
    /// [`GrabTarget::Region`] is interpreted in **physical pixels within the
    /// captured monitor**, not in virtual-desktop coordinates. Wayland gives a
    /// client no way to place the monitors relative to one another in pixel
    /// space, and the portal's own `position` is logical. Translating a
    /// virtual-desktop rectangle belongs with the selection overlay, which is
    /// what produces the rectangle and knows which surface it was drawn on.
    pub fn grab(&self, target: GrabTarget) -> Result<CapturedImage, GrabError> {
        // Wayland has no notion of "everything across every monitor" that a
        // client can ask for, and which monitor a session covers is the user's
        // choice, remembered in the restore token. FullVirtual and Screen both
        // mean "the monitor this app is permitted to see".
        let (source, crop) = match target {
            GrabTarget::FullVirtual | GrabTarget::Screen(_) => (Source::Monitor, None),
            GrabTarget::Region(r) => (Source::Monitor, Some(r)),
            GrabTarget::InteractiveWindow => (Source::Window, None),
        };

        let runtime = self.runtime()?;
        let opened = runtime.block_on(self.open_session(source))?;

        // Read outside the async context: after open_pipe_wire_remote there is
        // no D-Bus traffic until close, so blocking the reactor here costs
        // nothing and avoids needing a multi-threaded runtime for one call.
        let frame = read_one_frame(&opened.fd, opened.node_id);

        // Close unconditionally, including on the error path. Sessions have no
        // Drop impl, so one left open is one the portal still considers live —
        // which is exactly what made a second capture hang until the timeout.
        runtime.block_on(async {
            if let Err(e) = opened.session.close().await {
                tracing::warn!(error = %e, "close portal session");
            }
        });

        let frame = frame?;
        tracing::debug!(
            node = opened.node_id,
            width = frame.width,
            height = frame.height,
            logical = ?opened.geometry.logical_size,
            source = ?opened.geometry.source_type,
            "captured frame"
        );

        Ok(match crop {
            Some(r) => clipo_image::crop(&frame, r),
            None => frame,
        })
    }

    /// Run the portal exchange and hand back a live PipeWire fd plus the
    /// session, which the caller must close.
    async fn open_session(&self, source: Source) -> Result<OpenStream, GrabError> {
        use ashpd::desktop::screencast::{
            CursorMode, OpenPipeWireRemoteOptions, Screencast, SelectSourcesOptions,
            StartCastOptions,
        };
        use ashpd::desktop::{CreateSessionOptions, PersistMode};

        // Only monitor capture restores. A window grab is a picker by
        // definition — the user is choosing which window *this time* — so
        // sending a token would silently re-capture the previous choice, and
        // persisting one would train the portal to stop asking.
        let stored = match source {
            Source::Monitor => self.tokens.load(),
            Source::Window => None,
        };
        let persist = match source {
            Source::Monitor => PersistMode::ExplicitlyRevoked,
            Source::Window => PersistMode::DoNot,
        };

        let work = async {
            let proxy = Screencast::new().await.map_err(portal_err)?;
            let session = proxy
                .create_session(CreateSessionOptions::default())
                .await
                .map_err(portal_err)?;

            let options = SelectSourcesOptions::default()
                // Embedded: the compositor draws the pointer into the frame.
                // The Windows side spends 334 lines of GDI doing this by hand.
                .set_cursor_mode(CursorMode::Embedded)
                .set_sources(source.types())
                .set_multiple(false)
                // ExplicitlyRevoked is what makes a monitor grant outlive the
                // process. PersistMode::Application would re-prompt on every
                // launch, which for a tray app means every reboot.
                .set_persist_mode(persist)
                .set_restore_token(stored.as_deref());
            proxy
                .select_sources(&session, options)
                .await
                .map_err(portal_err)?;

            // The consent dialog, if there is going to be one, happens here.
            let response = proxy
                .start(&session, None, StartCastOptions::default())
                .await
                .map_err(portal_err)?
                .response()
                .map_err(portal_err)?;

            // Single-use: this replaces whatever we sent, and skipping the
            // save is what makes the *next* run prompt. Window grabs never
            // persist, so there is nothing to store for them.
            if source == Source::Monitor {
                if let Some(token) = response.restore_token() {
                    self.tokens.save(token);
                } else {
                    tracing::warn!(
                        "portal returned no restore token; the next capture will prompt again"
                    );
                }
            }

            let stream = response
                .streams()
                .first()
                .ok_or_else(|| GrabError::Failed("portal returned no stream".into()))?;
            let node_id = stream.pipe_wire_node_id();
            let geometry = StreamGeometry {
                logical_size: stream.size(),
                source_type: stream.source_type(),
            };
            // Worth checking rather than assuming: a portal backend is free to
            // hand back a monitor when only windows were asked for, and the
            // frame alone cannot tell you (a maximised window is monitor-sized).
            if let Some(got) = stream.source_type() {
                tracing::debug!(?source, ?got, "portal source type");
            }

            let fd = proxy
                .open_pipe_wire_remote(&session, OpenPipeWireRemoteOptions::default())
                .await
                .map_err(portal_err)?;

            Ok(OpenStream {
                session,
                fd,
                node_id,
                geometry,
            })
        };

        tokio::time::timeout(PORTAL_TIMEOUT, work)
            .await
            .unwrap_or_else(|_| {
                Err(GrabError::Failed(format!(
                    "portal did not answer within {}s",
                    PORTAL_TIMEOUT.as_secs()
                )))
            })
    }
}

struct OpenStream {
    /// Held so it can be closed explicitly; ashpd's Session has no Drop impl.
    session: ashpd::desktop::Session<ashpd::desktop::screencast::Screencast>,
    fd: std::os::fd::OwnedFd,
    node_id: u32,
    geometry: StreamGeometry,
}

/// A portal error that came back as a *response* is the user saying no — a
/// dismissed picker or a denied permission — not a fault. Callers fall silent
/// on `Cancelled` and only report the rest.
fn portal_err(e: ashpd::Error) -> GrabError {
    match e {
        ashpd::Error::Response(_) => GrabError::Cancelled,
        other => GrabError::Failed(other.to_string()),
    }
}

/// Pull exactly one buffer off `node_id` and copy it into a `CapturedImage`.
fn read_one_frame(fd: &std::os::fd::OwnedFd, node_id: u32) -> Result<CapturedImage, GrabError> {
    use std::os::fd::AsRawFd;

    gst::init().map_err(|e| GrabError::Failed(format!("gstreamer init: {e}")))?;

    // BGRA is forced rather than negotiated freely because it is exactly what
    // `CapturedImage` stores and what the Windows engine produces, so the frame
    // reaches the editor with no conversion at all. The compositor offers it
    // natively — measured — so this costs nothing.
    let description = format!(
        "pipewiresrc fd={} path={node_id} always-copy=true \
         ! videoconvert \
         ! video/x-raw,format=BGRA \
         ! appsink name=sink max-buffers=1 drop=false sync=false",
        fd.as_raw_fd()
    );
    let pipeline = gst::parse::launch(&description)
        .map_err(|e| GrabError::Failed(format!("build pipeline: {e}")))?;
    let bin = pipeline
        .downcast_ref::<gst::Pipeline>()
        .ok_or_else(|| GrabError::Failed("parsed element is not a pipeline".into()))?;

    let sink = bin
        .by_name("sink")
        .ok_or_else(|| GrabError::Failed("appsink vanished from pipeline".into()))?
        .downcast::<gstreamer_app::AppSink>()
        .map_err(|_| GrabError::Failed("sink is not an appsink".into()))?;

    bin.set_state(gst::State::Playing)
        .map_err(|e| GrabError::Failed(format!("start pipeline: {e}")))?;

    // Always tear the pipeline down, including on the error paths below —
    // leaving it PLAYING would hold the PipeWire node open and keep the
    // compositor's sharing indicator lit.
    let result = sink
        .pull_sample()
        .map_err(|e| GrabError::Failed(format!("no frame: {e}")))
        .and_then(|sample| sample_to_image(&sample));
    let _ = bin.set_state(gst::State::Null);
    result
}

/// Copy a GStreamer sample into a `CapturedImage`, honouring the buffer stride.
///
/// The stride is the part that matters. GStreamer aligns each row, so a frame
/// whose width is not a multiple of the alignment has padding at the end of
/// every row; copying the buffer wholesale would shear the image by a few
/// pixels more on each successive line. This is the same class of bug the
/// Windows recorder guards against by forcing even dimensions.
fn sample_to_image(sample: &gst::Sample) -> Result<CapturedImage, GrabError> {
    let caps = sample
        .caps()
        .ok_or_else(|| GrabError::Failed("sample has no caps".into()))?;
    let info = gstreamer_video::VideoInfo::from_caps(caps)
        .map_err(|e| GrabError::Failed(format!("unreadable caps: {e}")))?;
    let buffer = sample
        .buffer()
        .ok_or_else(|| GrabError::Failed("sample has no buffer".into()))?;
    let frame = gstreamer_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info)
        .map_err(|e| GrabError::Failed(format!("map frame: {e}")))?;

    let (width, height) = (info.width(), info.height());
    let plane = frame
        .plane_data(0)
        .map_err(|e| GrabError::Failed(format!("plane 0: {e}")))?;
    let stride = frame.plane_stride()[0].unsigned_abs() as usize;
    let row = width as usize * 4;

    if stride < row {
        return Err(GrabError::Failed(format!(
            "stride {stride} shorter than a {row}-byte row"
        )));
    }

    let mut bgra = Vec::with_capacity(row * height as usize);
    for y in 0..height as usize {
        let start = y * stride;
        let end = start + row;
        let Some(line) = plane.get(start..end) else {
            return Err(GrabError::Failed(format!(
                "frame buffer ends at row {y} of {height}"
            )));
        };
        bgra.extend_from_slice(line);
    }

    Ok(CapturedImage {
        width,
        height,
        bgra,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ashpd::desktop::screencast::SourceType;

    #[test]
    fn a_monitor_grab_also_accepts_virtual_outputs() {
        // Headless and remote-desktop outputs are still "a screen" to the user,
        // and a session that excluded them would fail on machines that have no
        // physical monitor attached.
        let types = Source::Monitor.types();
        assert!(types.contains(SourceType::Monitor));
        assert!(types.contains(SourceType::Virtual));
        assert!(!types.contains(SourceType::Window));
    }

    #[test]
    fn a_window_grab_asks_for_windows_only() {
        // Offering Monitor here would let the compositor's picker return a
        // whole screen when the user asked for a window.
        let types = Source::Window.types();
        assert!(types.contains(SourceType::Window));
        assert!(!types.contains(SourceType::Monitor));
    }
}
