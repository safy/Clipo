//! Regression check: notify, capture, notify — in that order.
//!
//! This sequence used to hang forever with no error. Each function built its
//! own Tokio runtime, and zbus caches a session connection against whichever
//! runtime opened it; the first call dropped its runtime, killing the task
//! driving that cached connection, and the next call waited on it for good.
//!
//! Run it whenever the async plumbing changes. It must reach the end.
//!
//! ```sh
//! cargo run -p clipo-platform --example notify_after_grab
//! ```

use clipo_platform::{paths, FileTokenStore, GrabTarget, Screens};

fn main() {
    println!("notify antes de qualquer captura:");
    match clipo_platform::notify("Clipo", "antes") {
        Ok(()) => println!("  ok"),
        Err(e) => println!("  FALHOU: {e}"),
    }

    let screens = Screens::new(Box::new(FileTokenStore(
        paths::config().join("screencast-token"),
    )));
    match screens.grab(GrabTarget::FullVirtual) {
        Ok(f) => println!("\ncaptura ok ({}x{}), runtime do Screens agora vivo", f.width, f.height),
        Err(e) => println!("\ncaptura falhou: {e}"),
    }

    println!("notify depois da captura:");
    match clipo_platform::notify("Clipo", "depois") {
        Ok(()) => println!("  ok"),
        Err(e) => println!("  FALHOU: {e}"),
    }
    println!("cheguei ao fim sem abortar");
}
