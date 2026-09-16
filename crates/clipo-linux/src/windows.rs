//! Wiring the gallery and viewer windows to the daemon.
//!
//! The windows themselves are `clipo-ui` — the same markup the Windows build
//! shows. What is here is which callback does what, and the small amount of
//! state two browsable windows need.
//!
//! Both are built once at startup and hidden rather than dropped, for the same
//! reason the selection overlay is: a freshly-built Slint window is not laid
//! out on its first show, so building one per open makes the first one appear
//! at the wrong size.
//!
//! Every card and viewer action is wired: open, copy, edit, OCR, GIF export,
//! upload, copy link, reveal and delete. The two that reach the network or the
//! disk for seconds — upload and GIF export — run off the event loop and hop
//! back to touch the UI.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use clipo_editor::EditorState;
use clipo_settings::{
    cached_upload_url, load_settings, remember_upload_url, upload_key, upload_location,
};
use clipo_ui::{EditorWindow, HistoryWindow, MenuWindow, OcrWindow, ViewerWindow};
use slint::ComponentHandle;

use crate::gallery;

/// Where the viewer is in the folder it is browsing.
#[derive(Default)]
struct Browse {
    files: Vec<PathBuf>,
    index: usize,
}

thread_local! {
    static HISTORY: RefCell<Option<HistoryWindow>> = const { RefCell::new(None) };
    static VIEWER: RefCell<Option<ViewerWindow>> = const { RefCell::new(None) };
    static EDITOR: RefCell<Option<EditorWindow>> = const { RefCell::new(None) };
    static OCR: RefCell<Option<OcrWindow>> = const { RefCell::new(None) };
    static MENU: RefCell<Option<MenuWindow>> = const { RefCell::new(None) };
    static BROWSE: RefCell<Browse> = RefCell::new(Browse::default());
    /// The editor's document: the image, its annotations, the undo stack. It
    /// outlives any one open, which is what makes reopening the same capture
    /// pick up where the user left off.
    static EDITOR_STATE: Rc<RefCell<EditorState>> =
        Rc::new(RefCell::new(EditorState::default()));
}

/// Build both windows and connect their callbacks. Call once, on the UI thread.
pub fn build() -> Result<(), slint::PlatformError> {
    let history = HistoryWindow::new()?;
    let viewer = ViewerWindow::new()?;
    let editor = EditorWindow::new()?;
    let ocr = OcrWindow::new()?;

    wire_history(&history);
    wire_ocr(&ocr);
    wire_viewer(&viewer);
    EDITOR_STATE.with(|state| clipo_editor::wire_editor(&editor, state));

    HISTORY.with(|c| *c.borrow_mut() = Some(history));
    VIEWER.with(|c| *c.borrow_mut() = Some(viewer));
    EDITOR.with(|c| *c.borrow_mut() = Some(editor));
    OCR.with(|c| *c.borrow_mut() = Some(ocr));
    Ok(())
}

/// What the menu's capture cells do. The flows belong to the daemon — this
/// module owns windows, not capture — so they arrive as closures.
pub struct MenuActions {
    pub capture_region: Box<dyn Fn()>,
    pub capture_screen: Box<dyn Fn()>,
    pub capture_window: Box<dyn Fn()>,
    pub extract_text: Box<dyn Fn()>,
    pub record: Box<dyn Fn()>,
}

/// Build the all-in-one menu. Call once, on the UI thread, like `build`.
///
/// Two cells are dimmed rather than dropped: recording a chosen region, which
/// the portal cannot give (it hands out a whole source), and Settings, whose
/// actions are still Win32. The grid stays the same eight things Clipo does on
/// either system — a hole where a cell used to be reads as a bug.
pub fn build_menu(actions: MenuActions) -> Result<(), slint::PlatformError> {
    let menu = MenuWindow::new()?;
    menu.set_can_record_region(false);
    menu.set_can_open_settings(true);

    // Every cell hides the menu first: it is a launcher, and leaving it over
    // the screen it is about to capture would put it in the shot.
    let hide_then = |f: Box<dyn Fn()>| {
        move || {
            hide_menu();
            f();
        }
    };
    menu.on_capture_region(hide_then(actions.capture_region));
    menu.on_capture_fullscreen(hide_then(actions.capture_screen));
    menu.on_capture_window(hide_then(actions.capture_window));
    menu.on_capture_ocr(hide_then(actions.extract_text));
    menu.on_capture_record(hide_then(actions.record));
    menu.on_open_history(|| {
        hide_menu();
        show_history(crate::capture_dir(&load_settings()));
    });
    menu.on_open_settings(|| {
        hide_menu();
        crate::prefs::show();
    });
    menu.on_dismiss(hide_menu);

    MENU.with(|c| *c.borrow_mut() = Some(menu));
    Ok(())
}

/// Show the menu. The compositor decides where it lands: on Wayland a client
/// cannot place its own windows, which is the one thing about it that differs
/// from the Windows build.
pub fn show_menu() {
    MENU.with(|cell| {
        if let Some(Err(e)) = cell.borrow().as_ref().map(MenuWindow::show) {
            tracing::error!(error = %e, "show the menu");
        }
    });
}

fn hide_menu() {
    MENU.with(|cell| {
        if let Some(menu) = cell.borrow().as_ref() {
            let _ = menu.hide();
        }
    });
}

/// Apply a theme to every window this module holds.
///
/// Slint's `Theme` is a global *per component instance*, so a window built
/// before the switch keeps the old one until it is told. They are all built at
/// startup and reused, which is exactly the case that needs this.
pub fn apply_theme(dark: bool) {
    // Written out per window rather than through a helper: `global::<Theme>()`
    // is implemented per component type, so a generic one does not compile.
    macro_rules! theme {
        ($cell:ident) => {
            $cell.with(|c| {
                if let Some(w) = c.borrow().as_ref() {
                    w.global::<clipo_ui::Theme<'_>>().set_dark(dark);
                }
            });
        };
    }
    theme!(HISTORY);
    theme!(VIEWER);
    theme!(EDITOR);
    theme!(OCR);
    theme!(MENU);
}

/// Show the gallery, loading the capture folder in the background.
pub fn show_history(capture_dir: PathBuf) {
    HISTORY.with(|cell| {
        let borrowed = cell.borrow();
        let Some(history) = borrowed.as_ref() else {
            tracing::error!("the history window was never built");
            return;
        };
        // Empty until the worker reports back, so an empty folder shows the
        // window's own empty state rather than a spinner that never stops.
        history.set_loaded(false);
        // Only offer the export where ffmpeg is actually present; a button that
        // reports "ffmpeg not found" is a button that should not have been
        // drawn.
        history.set_gif_ready(clipo_platform::gif::available());
        gallery::populate(
            &history.as_weak(),
            capture_dir,
            clipo_platform::paths::cache().join("thumbs"),
        );
        if let Err(e) = history.show() {
            tracing::error!(error = %e, "show history");
        }
    });
}

/// Open `path` in the viewer, browsing its folder siblings.
pub fn show_viewer(path: &std::path::Path) {
    let (files, index) = gallery::siblings(path);
    BROWSE.with(|b| *b.borrow_mut() = Browse { files, index });

    VIEWER.with(|cell| {
        let borrowed = cell.borrow();
        let Some(viewer) = borrowed.as_ref() else {
            tracing::error!("the viewer window was never built");
            return;
        };
        refresh(viewer);
        if let Err(e) = viewer.show() {
            tracing::error!(error = %e, "show viewer");
        }
    });
}

fn refresh(viewer: &ViewerWindow) {
    BROWSE.with(|b| {
        let b = b.borrow();
        gallery::refresh_viewer(viewer, &b.files, b.index);
    });
}

/// Move the viewer one image forward or back, stopping at the ends.
fn step(viewer: &ViewerWindow, forward: bool) {
    BROWSE.with(|b| {
        let mut b = b.borrow_mut();
        if forward {
            if b.index + 1 < b.files.len() {
                b.index += 1;
            }
        } else {
            b.index = b.index.saturating_sub(1);
        }
    });
    refresh(viewer);
}

/// The path the viewer is currently showing.
fn current() -> Option<PathBuf> {
    BROWSE.with(|b| {
        let b = b.borrow();
        b.files.get(b.index).cloned()
    })
}

/// Copy an image file to the clipboard, decoding it first.
///
/// The viewer holds a path, not pixels — the window shows a `slint::Image`,
/// which cannot be handed back as bytes — so this re-reads from disk.
fn copy_file(path: &std::path::Path) {
    match clipo_image::decode_to_bgra(path)
        .map_err(|e| e.to_string())
        .and_then(|img| clipo_platform::copy_image(&img).map_err(|e| e.to_string()))
    {
        Ok(()) => tracing::info!(path = %path.display(), "copied"),
        Err(e) => tracing::warn!(path = %path.display(), error = %e, "copy"),
    }
}

/// Hand a path to the desktop's default application.
fn open_external(path: &std::path::Path) {
    // `xdg-open` rather than the portal's OpenURI: it is what every desktop
    // provides, needs no session, and the daemon is already installed as a
    // normal application rather than sandboxed.
    match std::process::Command::new("xdg-open").arg(path).spawn() {
        Ok(_) => tracing::info!(path = %path.display(), "opened externally"),
        Err(e) => tracing::warn!(error = %e, "xdg-open"),
    }
}

/// Show a file in the desktop's file manager, selected where possible.
fn reveal(path: &std::path::Path) {
    // The freedesktop FileManager1 interface selects the file rather than just
    // opening its folder, which is what "reveal" means to a user. Falling back
    // to opening the parent keeps it working where nothing implements it.
    let uri = format!("file://{}", path.display());
    let shown = std::process::Command::new("dbus-send")
        .args([
            "--session",
            "--dest=org.freedesktop.FileManager1",
            "--type=method_call",
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1.ShowItems",
            &format!("array:string:{uri}"),
            "string:",
        ])
        .status()
        .is_ok_and(|s| s.success());
    if let Some(parent) = path.parent().filter(|_| !shown) {
        open_external(parent);
    }
}

/// Move a capture to the trash and drop it from the gallery.
///
/// The trash rather than an unlink: a capture the user deletes by mistake is
/// recoverable everywhere else on their desktop, and a screenshot tool has no
/// business being the exception.
fn delete(path: &std::path::Path) {
    // Best effort through `gio trash`, which every GTK-based desktop provides
    // and which respects the freedesktop trash spec.
    let trashed = std::process::Command::new("gio")
        .args(["trash", &path.to_string_lossy()])
        .status()
        .is_ok_and(|s| s.success());
    if trashed {
        tracing::info!(path = %path.display(), "moved to trash");
    } else {
        tracing::warn!(path = %path.display(), "could not move to trash; leaving it alone");
    }
}

/// Open a capture in the annotation editor.
pub fn show_editor(path: &std::path::Path) {
    EDITOR.with(|cell| {
        let borrowed = cell.borrow();
        let Some(editor) = borrowed.as_ref() else {
            tracing::error!("the editor window was never built");
            return;
        };
        EDITOR_STATE.with(|state| {
            clipo_editor::open_editor(&editor.as_weak(), state, path.to_path_buf(), |e| {
                // Wayland gives a client no way to place or size a window from
                // the outside, so there is no remembered geometry to restore:
                // the compositor decides, and asking again would be a lie.
                if let Err(err) = e.show() {
                    tracing::error!(error = %err, "show editor");
                }
            });
        });
    });
}

/// Read the text in a capture and show it.
///
/// Off the UI thread: recognition takes seconds, and the very first call also
/// downloads the models. Blocking the event loop for that would freeze every
/// window, including the one about to display the answer.
pub fn show_ocr(path: &std::path::Path) {
    let path = path.to_path_buf();
    extract_and_show(move || clipo_ocr::extract_from_file(&path));
}

/// The same, for pixels that were never saved: the menu extracts text from a
/// selection directly, and writing it to disk first would leave a file behind
/// that nobody asked for.
pub fn show_ocr_image(img: clipo_core::CapturedImage) {
    extract_and_show(move || clipo_ocr::extract(&img));
}

/// Run an extraction off the UI thread and present whatever it returns.
fn extract_and_show(extract: impl FnOnce() -> Result<clipo_ocr::Text, clipo_ocr::OcrError> + Send + 'static) {
    if !clipo_ocr::models_ready() {
        tracing::info!("first text extraction: downloading recognition models (~12 MB)");
    }
    std::thread::spawn(move || {
        let result = extract();
        let _ = slint::invoke_from_event_loop(move || {
            OCR.with(|cell| {
                let borrowed = cell.borrow();
                let Some(window) = borrowed.as_ref() else { return };
                match result {
                    Ok(text) => {
                        let (chars, words) = text.counts();
                        window.set_text(text.full_text.as_str().into());
                        window.set_word_count(i32::try_from(words).unwrap_or(i32::MAX));
                        window.set_char_count(i32::try_from(chars).unwrap_or(i32::MAX));
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "text extraction");
                        // Empty text is the window's own "nothing found" state,
                        // which is the right thing to show for a failure too:
                        // the log carries the reason, the user gets no jargon.
                        window.set_text(slint::SharedString::new());
                        window.set_char_count(0);
                    }
                }
                if let Err(e) = window.show() {
                    tracing::error!(error = %e, "show ocr window");
                }
            });
        });
    });
}

fn wire_ocr(ocr: &OcrWindow) {
    let weak = ocr.as_weak();
    ocr.on_dismiss(move || {
        if let Some(w) = weak.upgrade() {
            let _ = w.hide();
        }
    });
    let weak = ocr.as_weak();
    ocr.on_minimize(move || {
        if let Some(w) = weak.upgrade() {
            w.window().set_minimized(true);
        }
    });
    ocr.on_drag_move(|_, _| {});

    let weak = ocr.as_weak();
    ocr.on_copy_text(move || {
        let Some(w) = weak.upgrade() else { return };
        match clipo_platform::copy_text(w.get_text().as_str()) {
            Ok(()) => w.set_copied(true),
            Err(e) => tracing::warn!(error = %e, "copy extracted text"),
        }
    });
}

/// Upload one capture and put its public link on the clipboard.
///
/// Off the UI thread: this is a PUT of the whole file over the network, and
/// the gallery it was started from has to stay usable while it runs.
///
/// The signing is clipo-net, shared with the Windows build; what differs is
/// the socket under it — ureq over rustls here, WinHTTP there — and that is
/// the whole of the difference.
fn upload(path: &std::path::Path) {
    let settings = load_settings();
    if !settings.upload_ready() {
        tracing::warn!("upload is not configured — fill the keys in Settings first");
        return;
    }
    // An already-uploaded file answers from the cache, which is also what
    // makes a second click cheap instead of a second PUT.
    if let Some(url) = cached_upload_url(&settings.r2_public_url, path) {
        copy_link(&url);
        return;
    }
    let Some((key, content_type)) = upload_key(path) else {
        tracing::warn!(path = %path.display(), "no usable file name to upload under");
        return;
    };
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                tracing::error!(path = %path.display(), error = %e, "read for upload");
                return;
            }
        };
        let (endpoint, region) = upload_location(&settings);
        let target = clipo_net::S3Target {
            endpoint: &endpoint,
            region: &region,
            access_key_id: &settings.r2_access_key_id,
            secret_access_key: &settings.r2_secret_access_key,
            bucket: &settings.r2_bucket,
            public_url: &settings.r2_public_url,
        };
        match clipo_net::upload(&target, &bytes, &key, content_type) {
            Ok(url) => {
                remember_upload_url(&settings.r2_public_url, &path, &url);
                // Back on the event loop: the clipboard is the shell's, and
                // on Wayland it belongs to a window that has to stay alive to
                // serve it.
                let _ = slint::invoke_from_event_loop(move || copy_link(&url));
            }
            Err(e) => tracing::error!(path = %path.display(), error = %e, "upload"),
        }
    });
}

/// Copy the link of a capture that has already been uploaded. Says so when
/// there is none rather than copying an empty string.
fn copy_uploaded_link(path: &std::path::Path) {
    let settings = load_settings();
    if let Some(url) = cached_upload_url(&settings.r2_public_url, path) {
        copy_link(&url);
    } else {
        tracing::warn!(path = %path.display(), "not uploaded yet — nothing to copy");
    }
}

fn copy_link(url: &str) {
    match clipo_platform::copy_text(url) {
        Ok(()) => tracing::info!(url, "link copied"),
        Err(e) => tracing::warn!(url, error = %e, "copy link"),
    }
}

fn wire_history(history: &HistoryWindow) {
    let weak = history.as_weak();
    history.on_dismiss(move || {
        if let Some(w) = weak.upgrade() {
            let _ = w.hide();
        }
    });

    let weak = history.as_weak();
    history.on_minimize(move || {
        if let Some(w) = weak.upgrade() {
            w.window().set_minimized(true);
        }
    });

    // Maximise toggles between filling the screen and a windowed size. There is
    // no work-area query on Wayland, so `set_maximized` is the whole mechanism.
    let weak = history.as_weak();
    history.on_maximize(move || {
        if let Some(w) = weak.upgrade() {
            let maximized = !w.get_is_maximized();
            w.window().set_maximized(maximized);
            w.set_is_maximized(maximized);
        }
    });

    // Dragging a borderless window by its header. On Wayland a client cannot
    // move its own window, so this is a no-op there — logged once rather than
    // silently ignored, because it is a real capability difference.
    history.on_drag_move(|_, _| {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::debug!("window dragging is the compositor's job on Wayland");
        });
    });

    // Filtering is pure and instant: the entries are already decoded, so this
    // only re-groups them.
    let weak = history.as_weak();
    history.on_filter_changed(move || {
        if let Some(w) = weak.upgrade() {
            gallery::rebuild(&w);
        }
    });

    history.on_open(|path| show_viewer(std::path::Path::new(path.as_str())));
    history.on_copy_capture(|path| copy_file(std::path::Path::new(path.as_str())));
    history.on_reveal_capture(|path| reveal(std::path::Path::new(path.as_str())));
    history.on_open_external_capture(|path| open_external(std::path::Path::new(path.as_str())));

    let weak = history.as_weak();
    history.on_delete_capture(move |path| {
        delete(std::path::Path::new(path.as_str()));
        // Reload rather than patching the model: the folder is the truth, and
        // a delete that silently failed must not leave a card that is gone.
        if let Some(w) = weak.upgrade() {
            gallery::populate(
                &w.as_weak(),
                clipo_platform::paths::captures(),
                clipo_platform::paths::cache().join("thumbs"),
            );
        }
    });

    history.on_edit_capture(|path| show_editor(std::path::Path::new(path.as_str())));
    history.on_ocr_capture(|path| show_ocr(std::path::Path::new(path.as_str())));
    let weak = history.as_weak();
    history.on_export_gif(move |path| {
        let src = std::path::PathBuf::from(path.as_str());
        let weak = weak.clone();
        // Off the UI thread: ffmpeg on a minute of 4K takes seconds, and the
        // gallery must stay responsive while it runs.
        std::thread::spawn(move || {
            let result = clipo_platform::gif::export(&src);
            let _ = slint::invoke_from_event_loop(move || match result {
                Ok(gif) => {
                    tracing::info!(path = %gif.display(), "exported gif");
                    // Reload so the new file appears as a card of its own.
                    if let Some(w) = weak.upgrade() {
                        gallery::populate(
                            &w.as_weak(),
                            clipo_platform::paths::captures(),
                            clipo_platform::paths::cache().join("thumbs"),
                        );
                    }
                }
                Err(e) => tracing::error!(error = %e, "export gif"),
            });
        });
    });
    history.on_upload_capture(|path| upload(std::path::Path::new(path.as_str())));
    history.on_copy_link_capture(|path| copy_uploaded_link(std::path::Path::new(path.as_str())));
}

fn wire_viewer(viewer: &ViewerWindow) {
    let weak = viewer.as_weak();
    viewer.on_dismiss(move || {
        if let Some(w) = weak.upgrade() {
            let _ = w.hide();
        }
    });

    let weak = viewer.as_weak();
    viewer.on_minimize(move || {
        if let Some(w) = weak.upgrade() {
            w.window().set_minimized(true);
        }
    });

    let weak = viewer.as_weak();
    viewer.on_maximize(move || {
        if let Some(w) = weak.upgrade() {
            let maximized = !w.get_is_maximized();
            w.window().set_maximized(maximized);
            w.set_is_maximized(maximized);
        }
    });

    viewer.on_drag_move(|_, _| {});

    let weak = viewer.as_weak();
    viewer.on_prev(move || {
        if let Some(w) = weak.upgrade() {
            step(&w, false);
        }
    });

    let weak = viewer.as_weak();
    viewer.on_next(move || {
        if let Some(w) = weak.upgrade() {
            step(&w, true);
        }
    });

    viewer.on_copy(|| {
        if let Some(path) = current() {
            copy_file(&path);
        }
    });
    viewer.on_reveal(|| {
        if let Some(path) = current() {
            reveal(&path);
        }
    });
    viewer.on_open_external(|| {
        if let Some(path) = current() {
            open_external(&path);
        }
    });

    let weak = viewer.as_weak();
    viewer.on_delete(move || {
        let Some(path) = current() else { return };
        delete(&path);
        // Step to a neighbour rather than closing: the user is browsing, and
        // being thrown out of the viewer on every delete is hostile.
        let empty = BROWSE.with(|b| {
            let mut b = b.borrow_mut();
            let index = b.index;
            b.files.remove(index);
            if b.index >= b.files.len() {
                b.index = b.files.len().saturating_sub(1);
            }
            b.files.is_empty()
        });
        if let Some(w) = weak.upgrade() {
            if empty {
                let _ = w.hide();
            } else {
                refresh(&w);
            }
        }
    });

    viewer.on_ocr(|| {
        if let Some(path) = current() {
            show_ocr(&path);
        }
    });
    viewer.on_edit(|| {
        if let Some(path) = current() {
            show_editor(&path);
        }
    });
    viewer.on_upload(|| {
        if let Some(path) = current() {
            upload(&path);
        }
    });
    viewer.on_copy_link(|| {
        if let Some(path) = current() {
            copy_uploaded_link(&path);
        }
    });
}
