//! Clipo on Linux: a shortcut-driven capture daemon.
//!
//! It holds a Slint event loop open, listens for the global shortcuts the
//! compositor bound, and runs the capture flow when one fires. Every piece of
//! substance is a shared crate; what is here is the wiring and the ordering.
//!
//! # Why this is a separate binary for now
//!
//! Global shortcuts need the app to *be* an installed application: the portal
//! refuses one with no identity, and identity means a `.desktop` file plus a
//! process inside a desktop-created systemd scope. That cannot be an `example`,
//! so it is a binary. It is staging, not a fork — when `src/main.rs` stops
//! calling Win32 directly and starts composing the same crates, this merges
//! into it and disappears.
//!
//! # Threading
//!
//! Slint owns the main thread and every capture touches its window, so all of
//! the flow runs on the event loop. The shortcut listener lives on the shared
//! runtime's pool and hops back via `invoke_from_event_loop`. Nothing else may
//! touch the UI.

// From the library rather than declared again here: these are the lib's own
// modules, and a bin that re-declares them compiles each file a second time.
// Imported by name, so every `tray::…` and `windows::…` call below reads as it
// did when they were `mod` items.
use clipo_linux::{capture_dir, prefs, tray, windows};

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use clipo_platform::{paths, FileTokenStore, GrabTarget, Screens, ShortcutSpec};
use clipo_selection::Selection;
use clipo_settings::load_settings;

/// The actions this build offers, with the triggers to ask the compositor for.
/// It may assign something else; what it chose is reported at startup.
fn shortcut_specs() -> Vec<ShortcutSpec> {
    vec![
        ShortcutSpec {
            id: "capture-region".into(),
            description: "Capture a region".into(),
            preferred: "Print".into(),
        },
        ShortcutSpec {
            id: "capture-full".into(),
            description: "Capture the whole screen".into(),
            preferred: "SHIFT+Print".into(),
        },
        ShortcutSpec {
            id: "capture-window".into(),
            description: "Capture a window".into(),
            preferred: "ALT+Print".into(),
        },
        ShortcutSpec {
            id: "menu".into(),
            description: "Open Clipo's menu".into(),
            preferred: "CTRL+SHIFT+c".into(),
        },
        ShortcutSpec {
            id: "history".into(),
            description: "Open Clipo's history".into(),
            preferred: "CTRL+SHIFT+h".into(),
        },
    ]
}

thread_local! {
    /// Built once, at startup. A freshly-built Slint window is not laid out on
    /// its first show, so building one per capture would open the first overlay
    /// mis-sized.
    static OVERLAY: RefCell<Option<Selection>> = const { RefCell::new(None) };
}

fn install_logging() {
    let level = match std::env::var("CLIPO_LOG").as_deref() {
        Ok("trace") => tracing::Level::TRACE,
        Ok("debug") => tracing::Level::DEBUG,
        Ok("info") => tracing::Level::INFO,
        _ => tracing::Level::WARN,
    };
    let _ = tracing_subscriber::fmt()
        .with_max_level(level)
        .with_target(false)
        .compact()
        .try_init();
}

/// Save, copy and announce a finished capture. Everything after the pixels.
///
/// Settings are read here rather than passed in because a capture can be
/// minutes after the last one, and the user may have changed the folder or the
/// format in between.
fn deliver(img: &clipo_core::CapturedImage) {
    let settings = load_settings();

    let dir = capture_dir(&settings);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::error!(dir = %dir.display(), error = %e, "create the capture folder");
        return;
    }

    // 0 = PNG, 1 = JPEG, matching the Settings dropdown.
    let jpeg = settings.image_format == 1;
    let path = dir.join(paths::capture_name(if jpeg { "jpg" } else { "png" }));

    let saved = if jpeg {
        clipo_image::save_jpeg(img, &path, clipo_image::CAPTURE_JPEG_QUALITY)
    } else {
        clipo_image::save_png(img, &path)
    };
    if let Err(e) = saved {
        tracing::error!(path = %path.display(), error = %e, "save the capture");
        return;
    }

    // Best effort from here: a capture that was saved but not copied is still a
    // capture, and failing the whole thing over the clipboard would be worse
    // than the missing copy. The user can also turn the copy off entirely.
    if settings.copy_enabled() {
        match clipo_platform::copy_image(img) {
            Ok(()) => tracing::info!("copied to the clipboard"),
            Err(e) => tracing::warn!(error = %e, "copy to the clipboard"),
        }
    }

    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("capture");
    if let Err(e) = clipo_platform::notify(
        "Capture saved",
        &format!("{name} · {} × {}", img.width, img.height),
    ) {
        tracing::warn!(error = %e, "notify");
    }
    println!("saved {}  ({}x{})", path.display(), img.width, img.height);

    // Show it. The Windows build pops a corner panel with the same actions;
    // Wayland gives a client no way to place one, so the viewer — which already
    // has copy, reveal, open and delete — is where those live here.
    windows::show_viewer(&path);
}

/// What happens to the pixels once they are taken: the ordinary path saves,
/// copies and shows them; Extract text reads them and keeps nothing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Then {
    Deliver,
    ExtractText,
}

/// What a capture is aimed at. The picker for a window is the portal's own, so
/// that case reaches the backend as a target rather than as a UI of ours.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shot {
    Region,
    Screen,
    Window,
}

/// Run one capture. On the UI thread, always.
fn capture(screens: &Rc<Screens>, shot: Shot) {
    capture_then(screens, shot, Then::Deliver);
}

/// The same, saying what to do with the result.
fn capture_then(screens: &Rc<Screens>, shot: Shot, then: Then) {
    let t = Instant::now();
    let target = if shot == Shot::Window {
        GrabTarget::InteractiveWindow
    } else {
        GrabTarget::FullVirtual
    };
    let frame = match screens.grab(target) {
        Ok(f) => f,
        Err(e) => {
            // A dismissed consent dialog is the user saying no, not a fault.
            tracing::warn!(error = %e, "capture");
            return;
        }
    };
    tracing::info!(ms = t.elapsed().as_millis(), "screen frozen");

    if shot != Shot::Region {
        finish(frame, then);
        return;
    }

    OVERLAY.with(|cell| {
        let borrowed = cell.borrow();
        let Some(overlay) = borrowed.as_ref() else {
            tracing::error!("the overlay was never built");
            return;
        };
        overlay.set_magnifier(load_settings().magnifier_enabled());
        let source = frame.clone();
        let outcome = overlay.show(&frame, move |rect| {
            if let Some(rect) = rect {
                finish(clipo_image::crop(&source, rect), then);
            } else {
                tracing::info!("selection cancelled");
            }
        });
        if let Err(e) = outcome {
            tracing::error!(error = %e, "show the overlay");
        }
    });
}

// The tray handle, once published. Set where it is built and read wherever a
// recording starts or stops, which is three places now — the tray itself, the
// menu, and the region flow.
thread_local! {
    static TRAY: RefCell<Option<Rc<tray::Tray>>> = const { RefCell::new(None) };
}

// The recording in progress, if any. On the UI thread like everything else the
// tray reaches, so a plain `RefCell` is the whole of the synchronisation.
thread_local! {
    static RECORDER: RefCell<Option<clipo_platform::Recorder>> = const { RefCell::new(None) };
}

/// Start recording, or finish the one that is running.
///
/// One entry point for both because the tray offers one entry: what it says
/// depends on this state, and letting the two drift is how a menu ends up
/// offering to start a second recording over the first.
fn toggle_recording() -> bool {
    start_or_stop_recording(None)
}

/// Stop a running recording, or start one cropped to `region` (the whole source
/// when `None`).
fn start_or_stop_recording(region: Option<clipo_core::Rect>) -> bool {
    if let Some(recorder) = RECORDER.with(|r| r.borrow_mut().take()) {
        let encoder = recorder.encoder();
        match recorder.stop() {
            Ok(path) => {
                let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("recording");
                println!("saved {}", path.display());
                if let Err(e) = clipo_platform::notify("Recording saved", name) {
                    tracing::warn!(error = %e, "notify");
                }
            }
            Err(e) => tracing::error!(error = %e, encoder, "finish the recording"),
        }
        return false;
    }

    let settings = load_settings();
    let cfg = clipo_platform::RecordConfig {
        output: capture_dir(&settings).join(paths::capture_name("mp4")),
        fps: settings.fps(),
        region,
    };
    let tokens = FileTokenStore(paths::config().join("screencast-token"));
    match clipo_platform::Recorder::start(&tokens, &cfg) {
        Ok(recorder) => {
            println!("recording to {}  ({})", cfg.output.display(), recorder.encoder());
            RECORDER.with(|r| *r.borrow_mut() = Some(recorder));
            true
        }
        Err(e) => {
            // A refused consent dialog arrives here too, and is not a fault.
            tracing::warn!(error = %e, "start recording");
            false
        }
    }
}

/// Ask the compositor for this build's shortcuts and report what it granted.
///
/// Separate from `main` because the answer is three cases and each one has
/// something to say: none bound, some bound (with the triggers it chose), or
/// a portal that refused outright and why.
fn install_shortcuts() {
    match clipo_platform::bind_shortcuts(&shortcut_specs(), |id| {
        // Off the UI thread. Everything the handler touches — the overlay, the
        // Slint window — must be reached from the event loop, so hop.
        let _ = slint::invoke_from_event_loop(move || {
            if id == "history" {
                windows::show_history(capture_dir(&load_settings()));
                return;
            }
            if id == "menu" {
                windows::show_menu();
                return;
            }
            let shot = match id.as_str() {
                "capture-full" => Shot::Screen,
                "capture-window" => Shot::Window,
                _ => Shot::Region,
            };
            SCREENS.with(|s| {
                if let Some(screens) = s.borrow().as_ref() {
                    capture(screens, shot);
                }
            });
        });
    }) {
        Ok(bound) if bound.is_empty() => {
            println!("warning: the compositor bound no shortcuts at all.");
        }
        Ok(bound) => {
            println!("shortcuts:");
            for b in bound {
                println!("  {:<16} {}", b.id, b.trigger);
            }
            println!();
        }
        Err(e) => {
            println!("shortcuts unavailable: {e}");
            if let Some(advice) = e.advice() {
                println!("  {advice}");
            }
            println!();
        }
    }
}
/// Hand a finished capture to whichever ending was asked for.
fn finish(img: clipo_core::CapturedImage, then: Then) {
    match then {
        Then::Deliver => deliver(&img),
        Then::ExtractText => windows::show_ocr_image(img),
    }
}

/// Record a region: the selection overlay over a frozen frame, then a
/// recording cropped to whatever was drawn.
///
/// The frame is thrown away — it exists so there is something to drag a
/// rectangle on. The portal cannot be asked for a region, so the crop happens
/// in the pipeline; see `clipo_platform::RecordConfig::region`.
fn record_region(screens: &Rc<Screens>) {
    if RECORDER.with(|r| r.borrow().is_some()) {
        // Already recording: a second press means stop, exactly as it does from
        // the tray, and asking for a new region would be nonsense.
        set_tray_recording(start_or_stop_recording(None));
        return;
    }

    let frame = match screens.grab(GrabTarget::FullVirtual) {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(error = %e, "capture for the recording region");
            return;
        }
    };
    OVERLAY.with(|cell| {
        let borrowed = cell.borrow();
        let Some(overlay) = borrowed.as_ref() else {
            tracing::error!("the overlay was never built");
            return;
        };
        overlay.set_magnifier(load_settings().magnifier_enabled());
        let outcome = overlay.show(&frame, move |rect| {
            if let Some(rect) = rect {
                set_tray_recording(start_or_stop_recording(Some(rect)));
            } else {
                tracing::info!("region recording cancelled");
            }
        });
        if let Err(e) = outcome {
            tracing::error!(error = %e, "show the overlay");
        }
    });
}

/// Tell the tray's entry which of start/stop it should now offer.
fn set_tray_recording(recording: bool) {
    TRAY.with(|t| {
        if let Some(tray) = t.borrow().as_ref() {
            tray.set_recording(recording);
        }
    });
}

/// Run a capture from the menu, where every cell has already hidden it.
fn from_menu(shot: Shot, then: Then) {
    SCREENS.with(|s| {
        if let Some(screens) = s.borrow().as_ref() {
            capture_then(screens, shot, then);
        }
    });
}

pub fn main() -> Result<(), Box<dyn std::error::Error>> {
    install_logging();
    println!("Clipo (Linux) — press a shortcut to capture, Ctrl+C to quit.\n");

    // Say so before anything else: with no watcher there is no icon, no window
    // and no other sign the daemon started.
    let tray_support = clipo_platform::tray_support();
    if let Some(advice) = tray_support.advice() {
        println!("note: {advice}\n");
    }

    let settings = load_settings();
    println!("settings: {}", clipo_settings::settings_path().display());
    println!(
        "captures: {}  ({})\n",
        capture_dir(&settings).display(),
        if settings.image_format == 1 { "JPEG" } else { "PNG" }
    );

    let screens = Rc::new(Screens::new(Box::new(FileTokenStore(
        paths::config().join("screencast-token"),
    ))));
    OVERLAY.with(|cell| *cell.borrow_mut() = Some(Selection::new().expect("build the overlay")));
    windows::build().expect("build the gallery windows");
    prefs::build().expect("build the settings window");
    windows::build_menu(windows::MenuActions {
        capture_region: Box::new(|| from_menu(Shot::Region, Then::Deliver)),
        capture_screen: Box::new(|| from_menu(Shot::Screen, Then::Deliver)),
        capture_window: Box::new(|| from_menu(Shot::Window, Then::Deliver)),
        extract_text: Box::new(|| from_menu(Shot::Region, Then::ExtractText)),
        record: Box::new(|| set_tray_recording(toggle_recording())),
        record_region: Box::new(|| {
            SCREENS.with(|s| {
                if let Some(screens) = s.borrow().as_ref() {
                    record_region(screens);
                }
            });
        }),
    })
    .expect("build the menu");

    install_shortcuts();

    SCREENS.with(|s| *s.borrow_mut() = Some(screens));

    // The tray menu is the only way in for someone who has no shortcuts — which
    // is the whole GNOME case, since the portal refuses an app it cannot
    // identify. Its callbacks arrive on ksni's D-Bus thread, so each one hops
    // to the event loop before touching a window.
    let _tray = match tray::build(None, |action| {
        let _ = slint::invoke_from_event_loop(move || match action {
            tray::Action::Menu => windows::show_menu(),
            tray::Action::History => windows::show_history(capture_dir(&load_settings())),
            tray::Action::Quit => {
                let _ = slint::quit_event_loop();
            }
            tray::Action::Record => set_tray_recording(toggle_recording()),
            tray::Action::CaptureRegion | tray::Action::CaptureScreen | tray::Action::CaptureWindow => {
                let shot = match action {
                    tray::Action::CaptureScreen => Shot::Screen,
                    tray::Action::CaptureWindow => Shot::Window,
                    _ => Shot::Region,
                };
                SCREENS.with(|s| {
                    if let Some(screens) = s.borrow().as_ref() {
                        capture(screens, shot);
                    }
                });
            }
        });
    }) {
        Ok(Some(tray)) => {
            println!("tray: icon published\n");
            let tray = Rc::new(tray);
            TRAY.with(|t| *t.borrow_mut() = Some(Rc::clone(&tray)));
            Some(tray)
        }
        Ok(None) => None,
        Err(e) => {
            println!("tray: {e}\n");
            None
        }
    };

    // Keep the daemon in the session unless the user says otherwise — but only
    // when running from where it was installed. Writing a login entry that
    // names a build directory produces something that works until the next
    // `cargo clean` and then fails silently at every login.
    if load_settings().autostart {
        use clipo_platform::autostart;
        if autostart::running_installed() {
            if let Err(e) = autostart::set_autostart(true, &autostart::installed_exec()) {
                tracing::warn!(error = %e, "enable autostart");
            }
        } else {
            tracing::debug!("not managing autostart: running from outside the install location");
        }
    }

    // NOT run_event_loop(): the overlay hides itself after each capture, and
    // that would end the loop the first time someone took a screenshot.
    slint::run_event_loop_until_quit()?;
    Ok(())
}

thread_local! {
    /// Reachable from the shortcut handler after it hops onto the UI thread.
    /// `Screens` is not `Send`, so it cannot be captured by the listener
    /// closure directly.
    static SCREENS: RefCell<Option<Rc<Screens>>> = const { RefCell::new(None) };
}
