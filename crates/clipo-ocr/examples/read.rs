//! Read the text in an image, for a human to check against what it says.
//!
//! ```sh
//! cargo run -p clipo-ocr --example read -- shot.png
//! ```
//!
//! The first run downloads about fifteen megabytes of models.

fn main() {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_target(false)
        .init();

    let Some(path) = std::env::args().nth(1).map(std::path::PathBuf::from) else {
        eprintln!("usage: read <image>");
        return;
    };
    if !clipo_ocr::models_ready() {
        println!("primeira execução: baixando os modelos (~15 MB)…");
    }

    let t = std::time::Instant::now();
    match clipo_ocr::extract_from_file(&path) {
        Ok(text) if text.is_empty() => println!("nenhum texto encontrado"),
        Ok(text) => {
            let (chars, words) = text.counts();
            println!(
                "{} linhas, {words} palavras, {chars} caracteres em {:.0} ms\n",
                text.lines.len(),
                t.elapsed().as_secs_f64() * 1000.0
            );
            println!("{}", text.full_text);
        }
        Err(e) => println!("falhou: {e}"),
    }
}
