//! Tray detection and a real notification, for a human on a real desktop.
//!
//! ```sh
//! cargo run -p clipo-platform --example desk
//! ```

use clipo_platform::{notify, tray_support};

fn main() {
    println!("--- bandeja ---");
    let support = tray_support();
    println!("  {support:?}");
    match support.advice() {
        Some(advice) => {
            println!("  o app diria ao usuário:");
            println!("    {advice}");
        }
        None => println!("  nada a avisar — um ícone apareceria"),
    }

    println!("\n--- notificação ---");
    match notify(
        "Captura salva",
        "clipo-1788436501.png · 1023 × 653 — copiada para a área de transferência",
    ) {
        Ok(()) => println!("  enviada — deve ter aparecido no canto da tela"),
        Err(e) => println!("  FALHOU: {e}"),
    }
}
