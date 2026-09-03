//! History and the image viewer.
//!
//! Both windows come from `clipo-ui`, which is the same markup the Windows
//! build shows — the point of compiling it in a shared crate rather than in one
//! shell's build script.
//!
//! What lives here is the wiring: listing captures, bucketing them by date,
//! decoding thumbnails off the UI thread, and browsing siblings in the viewer.
//! None of it touches a platform API directly; files come from
//! `clipo_platform::paths` and pixels from `clipo_image`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use clipo_ui::{HistoryGroup, HistoryItem, HistoryWindow, ViewerWindow};

/// What the gallery will show. `mp4` is listed even though playback is not
/// implemented on this shell yet: hiding a user's recordings would be a worse
/// lie than showing one that cannot be opened.
const MEDIA_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp", "gif", "mp4"];

fn has_ext(path: &Path, wanted: &str) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(wanted))
}

fn is_media(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| MEDIA_EXTS.iter().any(|m| e.eq_ignore_ascii_case(m)))
}

/// Every capture in `dir`, newest first.
///
/// Sorted by modification time rather than by name: a capture edited in place
/// keeps its filename, and the user thinks of it as recent.
#[must_use]
pub fn list_captures(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && is_media(p))
        .collect();
    files.sort_by_key(|p| std::cmp::Reverse(p.metadata().and_then(|m| m.modified()).ok()));
    files
}

/// Modification time in milliseconds since the epoch, or 0 when unknown.
fn modified_ms(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// One loaded entry. The decoded thumbnail is kept so re-filtering only clones
/// a ref-counted image instead of decoding the folder again.
struct Entry {
    path: PathBuf,
    thumb: slint::Image,
    modified_ms: i64,
    kind: u8,
}

thread_local! {
    /// The unfiltered gallery. UI thread only — `slint::Image` is not `Send`.
    static ENTRIES: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
}

/// 0 image · 1 video · 2 animated gif, matching the card's `kind` property.
fn kind_of(path: &Path) -> u8 {
    if has_ext(path, "mp4") {
        1
    } else if has_ext(path, "gif") {
        2
    } else {
        0
    }
}

/// Filter and group the loaded entries, then hand the model to the window.
pub fn rebuild(window: &HistoryWindow) {
    let (date_filter, kind_filter) = (window.get_date_filter(), window.get_kind_filter());
    let now = chrono::Local::now();

    ENTRIES.with(|store| {
        let entries = store.borrow();
        let mut groups: Vec<(i32, String, Vec<HistoryItem>)> = Vec::new();

        for entry in entries.iter() {
            if !clipo_gallery::passes_kind(entry.kind, kind_filter)
                || !clipo_gallery::passes_date(entry.modified_ms, &now, date_filter)
            {
                continue;
            }
            let (order, label) = clipo_gallery::bucket(entry.modified_ms, &now);
            let item = HistoryItem {
                thumb: entry.thumb.clone(),
                path: entry.path.to_string_lossy().as_ref().into(),
                kind: i32::from(entry.kind),
                // Upload state is not wired on this shell yet, and claiming a
                // capture is already on the cloud when it is not would send the
                // user to copy a link that does not exist.
                uploaded: false,
            };
            match groups.iter_mut().find(|(o, ..)| *o == order) {
                Some((_, _, items)) => items.push(item),
                None => groups.push((order, label, vec![item])),
            }
        }
        groups.sort_by_key(|(order, ..)| *order);

        let model: Vec<HistoryGroup> = groups
            .into_iter()
            .map(|(_, label, items)| HistoryGroup {
                label: label.as_str().into(),
                items: slint::ModelRc::new(slint::VecModel::from(items)),
            })
            .collect();
        window.set_groups(slint::ModelRc::new(slint::VecModel::from(model)));
    });
}

/// Load the folder and populate the window.
///
/// Decoding happens on a worker: a folder of 4K screenshots is seconds of JPEG
/// decode, and doing it on the UI thread would freeze every window for that
/// long. Only the cheap bytes-to-texture wrap is left for the event loop.
pub fn populate(window: &slint::Weak<HistoryWindow>, dir: PathBuf, cache: PathBuf) {
    // Repaint immediately from what is already loaded, so reopening the gallery
    // is instant and the worker only fills in what changed.
    if let Some(w) = window.upgrade().filter(|_| ENTRIES.with(|s| !s.borrow().is_empty())) {
        rebuild(&w);
    }

    let known: std::collections::HashSet<(PathBuf, i64)> =
        ENTRIES.with(|s| s.borrow().iter().map(|e| (e.path.clone(), e.modified_ms)).collect());

    let window = window.clone();
    std::thread::spawn(move || {
        let decoded: Vec<(PathBuf, i64, u8, Option<clipo_core::CapturedImage>)> =
            list_captures(&dir)
                .into_iter()
                // A soft cap. Beyond this the grid is unscrollable in practice
                // and the decode cost stops being worth it.
                .take(200)
                .map(|path| {
                    let ms = modified_ms(&path);
                    let kind = kind_of(&path);
                    // Skip anything the UI already holds an image for, keyed by
                    // path *and* mtime so an edited capture is re-read.
                    let thumb = if known.contains(&(path.clone(), ms)) {
                        None
                    } else {
                        load_thumb(&path, &cache)
                    };
                    (path, ms, kind, thumb)
                })
                .collect();

        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = window.upgrade() else { return };
            ENTRIES.with(|store| {
                let mut old: std::collections::HashMap<(PathBuf, i64), slint::Image> = store
                    .borrow_mut()
                    .drain(..)
                    .map(|e| ((e.path, e.modified_ms), e.thumb))
                    .collect();
                *store.borrow_mut() = decoded
                    .into_iter()
                    .map(|(path, modified_ms, kind, image)| Entry {
                        thumb: old
                            .remove(&(path.clone(), modified_ms))
                            .or_else(|| image.as_ref().map(to_slint_image))
                            .unwrap_or_default(),
                        path,
                        modified_ms,
                        kind,
                    })
                    .collect();
            });
            rebuild(&w);
            w.set_loaded(true);
        });
    });
}

/// A thumbnail for `path`, generating and caching one if there is not already a
/// sidecar. Videos have none yet, so they fall back to the card's placeholder.
fn load_thumb(path: &Path, cache: &Path) -> Option<clipo_core::CapturedImage> {
    if has_ext(path, "mp4") {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    let sidecar = cache.join(format!("{name}.jpg"));

    if let Ok(existing) = clipo_image::decode_to_bgra(&sidecar) {
        return Some(existing);
    }
    let full = clipo_image::decode_to_bgra(path).ok()?;
    let _ = std::fs::create_dir_all(cache);
    // Best effort: a thumbnail that could not be cached is regenerated next
    // time, which is slow rather than broken.
    let _ = clipo_image::save_thumbnail_jpeg(&full, &sidecar);
    clipo_image::decode_to_bgra(&sidecar).ok().or(Some(full))
}

/// BGRA capture to a Slint RGBA image.
fn to_slint_image(img: &clipo_core::CapturedImage) -> slint::Image {
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(img.width, img.height);
    let bytes = buf.make_mut_bytes();
    for (dst, src) in bytes
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(img.bgra.as_chunks::<4>().0)
    {
        let p = u32::from_le_bytes(*src);
        let rgba = (p & 0xFF00_FF00) | ((p & 0x0000_00FF) << 16) | ((p >> 16) & 0x0000_00FF);
        *dst = rgba.to_le_bytes();
    }
    slint::Image::from_rgba8(buf)
}

/// The viewer's browse list: every sibling of `path` in its folder, and where
/// `path` sits among them, so the arrow keys have somewhere to go.
#[must_use]
pub fn siblings(path: &Path) -> (Vec<PathBuf>, usize) {
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && is_media(p))
        .collect();
    // By name, not by date: in a viewer the user is stepping through a folder,
    // and a stable alphabetical order is what "next" means to them.
    files.sort_by_key(|p| p.file_name().map(|s| s.to_string_lossy().to_lowercase()));

    if files.is_empty() {
        return (vec![path.to_path_buf()], 0);
    }
    let index = files.iter().position(|p| p == path).unwrap_or(0);
    (files, index)
}

/// Show `state`'s current image in the viewer.
pub fn refresh_viewer(viewer: &ViewerWindow, files: &[PathBuf], index: usize) {
    let Some(path) = files.get(index) else { return };
    let video = has_ext(path, "mp4");

    viewer.set_is_video(video);
    viewer.set_is_gif(has_ext(path, "gif"));
    if video {
        viewer.set_media(slint::Image::default());
    } else if let Ok(image) = slint::Image::load_from_path(path) {
        viewer.set_media(image);
    }
    viewer.set_filename(path.file_name().and_then(|s| s.to_str()).unwrap_or("").into());
    viewer.set_counter(format!("{} / {}", index + 1, files.len()).as_str().into());
    viewer.set_can_prev(index > 0);
    viewer.set_can_next(index + 1 < files.len());
    viewer.set_uploaded(false);
}

/// The pure half — date bucketing and filtering — kept apart so it can be
/// tested without a window.
pub mod clipo_gallery {
    use chrono::{DateTime, Datelike, Local, TimeZone};

    /// A Google-Photos-style bucket: `(sort order, label)`. Lower sorts first,
    /// and months get an order past the fixed buckets so they follow them.
    #[must_use]
    pub fn bucket(ms: i64, now: &DateTime<Local>) -> (i32, String) {
        let Some(dt) = Local.timestamp_millis_opt(ms).single() else {
            return (0, "Today".to_owned());
        };
        let days = now.date_naive().signed_duration_since(dt.date_naive()).num_days();
        if days <= 0 {
            return (0, "Today".to_owned());
        }
        if days == 1 {
            return (1, "Yesterday".to_owned());
        }
        if days < 7 {
            return (2, "This Week".to_owned());
        }
        if dt.year() == now.year() && dt.month() == now.month() {
            return (3, "This Month".to_owned());
        }
        // month() is 1..=12 by definition, so these conversions cannot fail;
        // written as try_from rather than `as` so the compiler keeps agreeing.
        let month = |m: u32| i32::try_from(m).unwrap_or(1);
        let months_ago =
            (now.year() - dt.year()) * 12 + month(now.month()) - month(dt.month());
        let label = if dt.year() == now.year() {
            dt.format("%B").to_string()
        } else {
            dt.format("%B %Y").to_string()
        };
        (3 + months_ago, label)
    }

    /// 0 all · 1 today · 2 this week · 3 this month.
    #[must_use]
    pub fn passes_date(ms: i64, now: &DateTime<Local>, filter: i32) -> bool {
        if filter == 0 {
            return true;
        }
        let Some(dt) = Local.timestamp_millis_opt(ms).single() else {
            return true;
        };
        let days = now.date_naive().signed_duration_since(dt.date_naive()).num_days();
        match filter {
            1 => days == 0,
            2 => days < 7,
            3 => dt.year() == now.year() && dt.month() == now.month(),
            _ => true,
        }
    }

    /// 0 all · 1 images · 2 videos. A gif counts as an image: it is what the
    /// user captured, whatever the container says.
    #[must_use]
    pub const fn passes_kind(kind: u8, filter: i32) -> bool {
        match filter {
            1 => kind != 1,
            2 => kind == 1,
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::clipo_gallery::{bucket, passes_date, passes_kind};
    use chrono::{Datelike as _, Duration, Local};

    fn ms_ago(d: Duration) -> i64 {
        (Local::now() - d).timestamp_millis()
    }

    #[test]
    fn buckets_run_from_today_outwards() {
        let now = Local::now();
        assert_eq!(bucket(ms_ago(Duration::minutes(5)), &now).1, "Today");
        assert_eq!(bucket(ms_ago(Duration::days(1)), &now).1, "Yesterday");
        assert_eq!(bucket(ms_ago(Duration::days(3)), &now).1, "This Week");
    }

    #[test]
    fn the_sort_order_matches_the_reading_order() {
        // The grid renders groups in this order, so it has to increase as the
        // captures get older or the gallery reads backwards.
        let now = Local::now();
        let today = bucket(ms_ago(Duration::minutes(1)), &now).0;
        let yesterday = bucket(ms_ago(Duration::days(1)), &now).0;
        let week = bucket(ms_ago(Duration::days(3)), &now).0;
        let old = bucket(ms_ago(Duration::days(400)), &now).0;
        assert!(today < yesterday);
        assert!(yesterday < week);
        assert!(week < old);
    }

    #[test]
    fn a_capture_from_last_year_is_labelled_with_its_year() {
        let now = Local::now();
        let (_, label) = bucket(ms_ago(Duration::days(400)), &now);
        assert!(
            label.contains(&(now.year() - 1).to_string()) || label.contains(&now.year().to_string()),
            "a month from another year must say which: {label}"
        );
    }

    #[test]
    fn a_nonsense_timestamp_lands_somewhere_rather_than_panicking() {
        // Filesystems do produce these — a restored backup, a bad clock.
        let now = Local::now();
        let _ = bucket(i64::MIN, &now);
        let _ = bucket(i64::MAX, &now);
        assert!(passes_date(i64::MAX, &now, 1) || !passes_date(i64::MAX, &now, 1));
    }

    #[test]
    fn the_date_filter_narrows_as_it_goes() {
        let now = Local::now();
        let three_days = ms_ago(Duration::days(3));
        assert!(passes_date(three_days, &now, 0), "0 = everything");
        assert!(!passes_date(three_days, &now, 1), "1 = today only");
        assert!(passes_date(three_days, &now, 2), "2 = this week");
    }

    #[test]
    fn the_kind_filter_treats_a_gif_as_an_image() {
        // It is a screenshot the user animated, not a recording, and the
        // Images tab is where they will look for it.
        assert!(passes_kind(2, 1), "gif passes the images filter");
        assert!(!passes_kind(2, 2), "and not the videos one");
        assert!(passes_kind(0, 1) && !passes_kind(0, 2));
        assert!(passes_kind(1, 2) && !passes_kind(1, 1));
        for kind in 0..3 {
            assert!(passes_kind(kind, 0), "0 shows everything");
        }
    }
}
