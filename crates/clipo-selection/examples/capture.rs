//! The whole region-capture loop, working, on Linux.
//!
//! ```sh
//! cargo run -p clipo-selection --example capture
//! ```
//!
//! This is not a demo of one piece — it is the composition, and it doubles as
//! the specification for what `main.rs` becomes. Every step is a crate that
//! already exists, and the ordering is the interesting part:
//!
//! ```text
//!   clipo_platform::Screens::grab   freeze the screen        ~60 ms
//!   clipo_selection::Selection      overlay over the freeze  ~31 ms
//!   clipo_image::crop               cut out the drag
//!   clipo_image::save_png           write it
//!   clipo_platform::Clipboard       copy it
//!   clipo_platform::notify          say so
//! ```
//!
//! Note what is absent. There is no `#[cfg]` here and no mention of a portal,
//! PipeWire or D-Bus: the app asks for a frozen frame and gets one. That is the
//! seam doing its job, and it is the same sequence the Windows build will run
//! once `main.rs` is composing rather than calling Win32 directly.

use std::time::Instant;

use clipo_platform::{paths, Clipboard, FileTokenStore, GrabTarget, Screens};
use clipo_selection::Selection;

fn ms(t: Instant) -> String {
    format!("{:.0} ms", t.elapsed().as_secs_f64() * 1000.0)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The restore token lives beside the settings, so the consent survives a
    // restart. It is not a secret — the portal validates it against the app
    // identity — so a plain file is enough.
    let screens = Screens::new(Box::new(FileTokenStore(
        paths::config().join("screencast-token"),
    )));

    let tray = clipo_platform::tray_support();
    if let Some(advice) = tray.advice() {
        println!("aviso de inicialização: {advice}\n");
    }

    let t = Instant::now();
    let frame = match screens.grab(GrabTarget::FullVirtual) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("captura falhou: {e}");
            return Ok(());
        }
    };
    println!("congelado    {}x{} em {}", frame.width, frame.height, ms(t));
    println!("\nArraste um retângulo. Esc cancela.");

    let selection = Selection::new()?;
    let shown = Instant::now();
    let source = frame.clone();

    selection.show(&frame, move |rect| {
        let Some(rect) = rect else {
            println!("\ncancelado");
            let _ = slint::quit_event_loop();
            return;
        };
        println!("selecionado  {}x{} em {}", rect.width, rect.height, ms(shown));

        let cropped = clipo_image::crop(&source, rect);

        let dir = paths::captures();
        if let Err(e) = std::fs::create_dir_all(&dir) {
            eprintln!("não consegui criar {}: {e}", dir.display());
            let _ = slint::quit_event_loop();
            return;
        }
        let path = dir.join(paths::capture_name("png"));

        let t = Instant::now();
        match clipo_image::save_png(&cropped, &path) {
            Ok(()) => println!("salvo        {} ({})", path.display(), ms(t)),
            Err(e) => eprintln!("gravação falhou: {e}"),
        }

        let t = Instant::now();
        match Clipboard::new().and_then(|mut c| c.copy_image(&cropped)) {
            Ok(()) => println!("copiado      área de transferência ({})", ms(t)),
            Err(e) => eprintln!("clipboard falhou: {e}"),
        }

        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("captura");
        match clipo_platform::notify(
            "Captura salva",
            &format!("{name} · {} × {}", cropped.width, cropped.height),
        ) {
            Ok(()) => println!("notificado"),
            Err(e) => eprintln!("notificação falhou: {e}"),
        }

        // On Wayland the clipboard is served by this process, so quitting now
        // would empty it. The real app is a tray daemon and stays alive; here,
        // the loop simply ends and the copy goes with it — which is exactly the
        // difference `Capabilities::clipboard_outlives_process` records.
        let _ = slint::quit_event_loop();
    })?;

    // NOT run_event_loop(): the callback hides the window, which would end that
    // loop before quit_event_loop is ever reached.
    slint::run_event_loop_until_quit()?;
    Ok(())
}
