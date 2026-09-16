//! Reading text out of a capture.
//!
//! This is the one place the Linux port genuinely costs something. Windows has
//! `Windows.Media.Ocr` — on-device, multilingual, free, and zero bytes of
//! binary. Linux has no equivalent to borrow, so the engine has to be carried:
//! `ocrs`, a neural recogniser on the `rten` runtime.
//!
//! # The models are downloaded, not bundled
//!
//! Two files, roughly fifteen megabytes together. Compiling them in would
//! multiply the binary's size for a feature most sessions never touch, so they
//! are fetched once on first use and kept in the platform's cache directory —
//! the correct home for exactly this: regenerable data whose loss costs a
//! download rather than the user's work, and which a cleaner may delete.
//!
//! So the first extraction needs a network, and [`models_ready`] exists so the
//! caller can say that rather than appearing to hang.
//!
//! # Screen text is the easy case
//!
//! Whatever a recogniser's general accuracy, this one only ever sees rendered
//! text: crisp edges, high contrast, no perspective, no motion blur, no paper
//! grain. That is the best case for any engine, and the reason a small model is
//! enough here where it would not be for photographed documents.


/// A line of recognised text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub text: String,
}

/// Everything read from one image.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Text {
    /// Every line joined with newlines — what goes on the clipboard.
    pub full_text: String,
    pub lines: Vec<Line>,
}

impl Text {
    /// Whether the recogniser found anything at all.
    ///
    /// Empty is not a failure: a screenshot of a photograph has no text in it,
    /// and telling the user that is different from telling them something
    /// broke.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.full_text.trim().is_empty()
    }

    /// Character and word counts, for the result window's footer.
    #[must_use]
    pub fn counts(&self) -> (usize, usize) {
        (
            self.full_text.chars().count(),
            self.full_text.split_whitespace().count(),
        )
    }
}

#[derive(Debug, thiserror::Error)]
pub enum OcrError {
    #[error("text extraction is not available in this build")]
    Unsupported,
    #[error("could not fetch the text-recognition models: {0}")]
    Models(String),
    #[error("could not read the image: {0}")]
    Image(String),
    #[error("text recognition failed: {0}")]
    Failed(String),
}

/// Assemble lines into the single string the clipboard gets.
///
/// Blank lines are dropped rather than preserved: the recogniser emits one per
/// region it inspected, including the ones that held nothing, and pasting a
/// dozen empty lines is not what anyone asked for.
#[must_use]
pub fn join_lines(lines: &[Line]) -> String {
    lines
        .iter()
        .map(|l| l.text.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(not(windows))]
mod imp {
    use super::{join_lines, Line, OcrError, Text};
    use clipo_core::CapturedImage;

    /// Where the ocrs project publishes its models.
    const DETECTION_URL: &str =
        "https://ocrs-models.s3-accelerate.amazonaws.com/text-detection.rten";
    const RECOGNITION_URL: &str =
        "https://ocrs-models.s3-accelerate.amazonaws.com/text-recognition.rten";

    const DETECTION_FILE: &str = "text-detection.rten";
    const RECOGNITION_FILE: &str = "text-recognition.rten";

    fn model_dir() -> std::path::PathBuf {
        clipo_platform::paths::cache().join("models")
    }

    /// Fetch a model unless it is already cached.
    ///
    /// Downloaded to a temporary name and renamed into place, so an interrupted
    /// transfer leaves no half-file — which would otherwise load as a corrupt
    /// model and be reported as a recognition failure rather than as what it is.
    fn ensure_model(url: &str, name: &str) -> Result<std::path::PathBuf, OcrError> {
        let dir = model_dir();
        let path = dir.join(name);
        if path.is_file() {
            return Ok(path);
        }

        std::fs::create_dir_all(&dir).map_err(|e| OcrError::Models(e.to_string()))?;
        tracing::info!(%url, "downloading a text-recognition model (first use only)");
        let bytes = clipo_net::download(url).map_err(|e| OcrError::Models(e.to_string()))?;

        let staged = dir.join(format!("{name}.partial"));
        std::fs::write(&staged, &bytes).map_err(|e| OcrError::Models(e.to_string()))?;
        std::fs::rename(&staged, &path).map_err(|e| OcrError::Models(e.to_string()))?;
        Ok(path)
    }

    /// Whether both models are already on disk.
    ///
    /// The caller uses this to warn that a first extraction will download
    /// fifteen megabytes, instead of leaving the user watching nothing happen.
    #[must_use]
    pub fn models_ready() -> bool {
        let dir = model_dir();
        dir.join(DETECTION_FILE).is_file() && dir.join(RECOGNITION_FILE).is_file()
    }

    /// Read the text in `img`.
    ///
    /// Blocking, and slow enough to matter — hundreds of milliseconds on a
    /// full-screen capture, plus a download the very first time. Call it from a
    /// worker thread.
    pub fn extract(img: &CapturedImage) -> Result<Text, OcrError> {
        if img.width == 0 || img.height == 0 {
            return Err(OcrError::Image("empty capture".into()));
        }

        let detection = ensure_model(DETECTION_URL, DETECTION_FILE)?;
        let recognition = ensure_model(RECOGNITION_URL, RECOGNITION_FILE)?;

        let engine = ocrs::OcrEngine::new(ocrs::OcrEngineParams {
            detection_model: Some(
                rten::Model::load_file(&detection).map_err(|e| OcrError::Models(e.to_string()))?,
            ),
            recognition_model: Some(
                rten::Model::load_file(&recognition)
                    .map_err(|e| OcrError::Models(e.to_string()))?,
            ),
            ..Default::default()
        })
        .map_err(|e| OcrError::Failed(e.to_string()))?;

        // Bound rather than inlined: ImageSource borrows the buffer, so a
        // temporary would be freed before the engine ever reads it.
        let rgb = to_rgb(img);
        let source = ocrs::ImageSource::from_bytes(&rgb, (img.width, img.height))
            .map_err(|e| OcrError::Image(e.to_string()))?;
        let input = engine
            .prepare_input(source)
            .map_err(|e| OcrError::Image(e.to_string()))?;
        let text = engine
            .get_text(&input)
            .map_err(|e| OcrError::Failed(e.to_string()))?;

        let lines: Vec<Line> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(|l| Line { text: l.to_owned() })
            .collect();
        Ok(Text {
            full_text: join_lines(&lines),
            lines,
        })
    }

    /// BGRA to tightly-packed RGB, which is what the engine takes.
    ///
    /// Dropping alpha is correct rather than lossy: the recogniser works on
    /// luminance, and a transparent pixel has no text in it either way.
    fn to_rgb(img: &CapturedImage) -> Vec<u8> {
        let mut rgb = Vec::with_capacity((img.width as usize) * (img.height as usize) * 3);
        for px in img.bgra.as_chunks::<4>().0 {
            rgb.extend_from_slice(&[px[2], px[1], px[0]]);
        }
        rgb
    }
}

#[cfg(windows)]
mod imp {
    use super::{OcrError, Text};
    use clipo_core::CapturedImage;

    /// Windows reads text with `Windows.Media.Ocr`, which `clipo-capture` still
    /// owns. It moves in here when `main.rs` composes the seam — and when it
    /// does, this crate keeps the system engine rather than carrying a model:
    /// it is free, on-device, and covers more languages than a fifteen-megabyte
    /// download could.
    pub const fn extract(_img: &CapturedImage) -> Result<Text, OcrError> {
        Err(OcrError::Unsupported)
    }

    /// Nothing to download.
    #[must_use]
    pub const fn models_ready() -> bool {
        true
    }
}

pub use imp::{extract, models_ready};

/// Read the text in an image file.
pub fn extract_from_file(path: &std::path::Path) -> Result<Text, OcrError> {
    let img = clipo_image::decode_to_bgra(path).map_err(|e| OcrError::Image(e.to_string()))?;
    extract(&img)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> Line {
        Line { text: text.to_owned() }
    }

    #[test]
    fn joining_drops_the_regions_that_held_nothing() {
        // The recogniser emits a line per region it inspected, empty ones
        // included; pasting a dozen blank lines is not what was asked for.
        let lines = [line("first"), line("   "), line(""), line("second")];
        assert_eq!(join_lines(&lines), "first\nsecond");
    }

    #[test]
    fn joining_trims_each_line_but_keeps_inner_spacing() {
        // Leading and trailing whitespace is noise from the crop; the spacing
        // between words is what the screen actually showed.
        assert_eq!(join_lines(&[line("  hello   world  ")]), "hello   world");
    }

    #[test]
    fn nothing_recognised_is_empty_rather_than_an_error() {
        assert!(Text::default().is_empty());
        assert!(Text { full_text: "  \n ".into(), lines: vec![] }.is_empty());
        assert!(!Text { full_text: "a".into(), lines: vec![line("a")] }.is_empty());
    }

    #[test]
    fn the_counts_are_characters_and_not_bytes() {
        let text = Text {
            full_text: "olá mundo\nsegunda linha".into(),
            lines: vec![line("olá mundo"), line("segunda linha")],
        };
        let (chars, words) = text.counts();
        // "olá" is three characters and four bytes. A byte count would
        // overstate every capture that is not plain English.
        assert_eq!(chars, 23);
        assert!(text.full_text.len() > chars, "the byte length differs, which is the point");
        assert_eq!(words, 4);
    }

    #[test]
    fn an_empty_text_counts_nothing() {
        assert_eq!(Text::default().counts(), (0, 0));
    }

    #[test]
    fn an_empty_capture_is_refused_before_any_download() {
        use clipo_core::CapturedImage;
        // Otherwise a zero-sized image would pull fifteen megabytes of models
        // before failing on something knowable up front.
        let empty = CapturedImage { width: 0, height: 0, bgra: Vec::new() };
        assert!(matches!(extract(&empty), Err(OcrError::Image(_) | OcrError::Unsupported)));
    }
}
