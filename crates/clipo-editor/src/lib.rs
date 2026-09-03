//! The annotation editor: everything between a mouse event and a re-render.
//!
//! The pixel work lives in `clipo-image` — compositing, backgrounds, shadows,
//! shape geometry, hit-testing, glyph rasterisation — and has been shared since
//! it was extracted. What is here is the other half: which callback does what,
//! how a drag becomes a shape, what undo puts back.
//!
//! It used to sit in `main.rs`, which is why only the Windows shell could open
//! an editor. Moving it needed almost no change: for all its length it referred
//! to nothing platform-specific, only a thumbnail path and a JPEG encoder.
//!
//! # Presentation is the caller's
//!
//! [`open_editor`] takes a `present` closure rather than showing the window
//! itself. Windows restores the editor to its remembered size and position;
//! Wayland gives a client no way to place a window at all. That difference does
//! not belong in the editor, so the editor does not know about it.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub use clipo_image::*;
use clipo_ui::{to_slint_image, EditorWindow};
use slint::ComponentHandle as _;

/// Sidecar thumbnail path for a capture, in the platform's cache directory.
///
/// The gallery generates the same file; agreeing on where it goes is what stops
/// the editor invalidating a thumbnail the gallery then regenerates.
fn thumb_path(src: &Path) -> PathBuf {
    let dir = clipo_platform::paths::cache().join("thumbs");
    let _ = std::fs::create_dir_all(&dir);
    let name = src.file_name().and_then(|s| s.to_str()).unwrap_or("thumb");
    dir.join(format!("{name}.jpg"))
}

pub fn wire_editor(editor_w: &EditorWindow, editor_state: &Rc<RefCell<EditorState>>) {
    editor_w.on_dismiss({
        let w = editor_w.as_weak();
        move || { if let Some(w) = w.upgrade() { let _ = w.hide(); } }
    });
    editor_w.on_add_shape({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move |kind, x1, y1, x2, y2, cw, ch, color, stroke, zoom, filled| {
            {
                let mut st = state.borrow_mut();
                // Map both ends to screenshot pixels (handles fit/zoom + bg padding).
                let Some((px1, py1, ds)) = map_shot(&st, x1, y1, cw, ch, zoom) else { return };
                let Some((px2, py2, _)) = map_shot(&st, x2, y2, cw, ch, zoom) else { return };
                if (px1 - px2).abs() < 3.0 && (py1 - py2).abs() < 3.0 { return; }
                // Slider stroke is in screen px; divide by the display scale so it
                // stays resolution-independent on the full-res image.
                st.shapes.push(Shape {
                    kind,
                    x1: px1, y1: py1, x2: px2, y2: py2,
                    r: color.red(), g: color.green(), b: color.blue(),
                    width: (stroke / ds).max(1.0),
                    filled,
                    text: String::new(),
                    points: Vec::new(),
                    font: 0,
                });
                st.redo.clear();
                st.sel = None;
            }
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_add_text({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move |x, y, cw, ch, text, color, font_px, font, zoom| {
            if text.trim().is_empty() {
                return;
            }
            {
                let mut st = state.borrow_mut();
                let Some((px, py, ds)) = map_shot(&st, x, y, cw, ch, zoom) else { return };
                st.shapes.push(Shape {
                    kind: 6,
                    x1: px, y1: py, x2: px, y2: py,
                    r: color.red(), g: color.green(), b: color.blue(),
                    width: (font_px / ds).max(6.0),
                    filled: false,
                    text: text.to_string(),
                    points: Vec::new(),
                    font,
                });
                st.redo.clear();
                st.sel = None;
            }
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_add_badge({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move |x, y, cw, ch, color, stroke, zoom| {
            {
                let mut st = state.borrow_mut();
                let Some((px, py, ds)) = map_shot(&st, x, y, cw, ch, zoom) else { return };
                // Auto-numbered in creation order; radius tracks the stroke slider.
                let n = st.shapes.iter().filter(|s| s.kind == 9).count() + 1;
                let radius = (stroke * 3.0 / ds).max(12.0);
                st.shapes.push(Shape {
                    kind: 9,
                    x1: px, y1: py, x2: px, y2: py,
                    r: color.red(), g: color.green(), b: color.blue(),
                    width: radius,
                    filled: false,
                    text: n.to_string(),
                    points: Vec::new(),
                    font: 0,
                });
                st.redo.clear();
                st.sel = None;
            }
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_pen_start({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move |x, y, cw, ch, color, stroke, zoom| {
            {
                let mut st = state.borrow_mut();
                let Some((px, py, ds)) = map_shot(&st, x, y, cw, ch, zoom) else { return };
                st.pen_draft.clear();
                st.pen_draft.push(px);
                st.pen_draft.push(py);
                st.pen_rgb = (color.red(), color.green(), color.blue());
                st.pen_w = (stroke / ds).max(1.0);
                st.sel = None;
            }
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_pen_extend({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move |x, y, cw, ch, zoom| {
            {
                let mut st = state.borrow_mut();
                let Some((px, py, _)) = map_shot(&st, x, y, cw, ch, zoom) else { return };
                let n = st.pen_draft.len();
                // Drop near-duplicate samples so the polyline stays light.
                if n >= 2 && (px - st.pen_draft[n - 2]).hypot(py - st.pen_draft[n - 1]) < 1.5 {
                    return;
                }
                st.pen_draft.push(px);
                st.pen_draft.push(py);
            }
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_pen_commit({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move || {
            {
                let mut st = state.borrow_mut();
                if st.pen_draft.len() >= 4 {
                    let pts = std::mem::take(&mut st.pen_draft);
                    let (r, g, b) = st.pen_rgb;
                    let w = st.pen_w;
                    let (x1, y1) = (pts[0], pts[1]);
                    st.shapes.push(Shape {
                        kind: 10,
                        x1, y1, x2: x1, y2: y1,
                        r, g, b,
                        width: w,
                        filled: false,
                        text: String::new(),
                        points: pts,
                        font: 0,
                    });
                    st.redo.clear();
                } else {
                    st.pen_draft.clear();
                }
                st.sel = None;
            }
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_pick_move({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move |x, y, cw, ch, zoom| {
            {
                let mut st = state.borrow_mut();
                let Some((ix, iy, ds)) = map_shot(&st, x, y, cw, ch, zoom) else { return };
                let thresh = 12.0 / ds.max(0.001);
                // Pressing a handle of the current selection starts a resize.
                let on_handle = st
                    .sel
                    .and_then(|i| st.shapes.get(i))
                    .cloned()
                    .and_then(|s| hit_handle(&s, ix, iy, thresh).map(|h| (s, h)));
                if let Some((s, h)) = on_handle {
                    st.drag_handle = h as i32;
                    st.drag_orig = Some(s);
                    st.drag_from = (ix, iy);
                } else {
                    let sel = hit_test(&st.shapes, ix, iy);
                    st.sel = sel;
                    st.drag_handle = -1;
                    st.drag_from = (ix, iy);
                    st.drag_orig = sel.map(|i| st.shapes[i].clone());
                }
            }
            if let Some(e) = editor.upgrade() {
                update_sel_props(&e, &state.borrow());
            }
        }
    });
    editor_w.on_drag_move({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move |x, y, cw, ch, zoom| {
            {
                let mut st = state.borrow_mut();
                let (Some(i), Some(orig)) = (st.sel, st.drag_orig.clone()) else { return };
                let Some((ix, iy, _)) = map_shot(&st, x, y, cw, ch, zoom) else { return };
                if st.drag_handle < 0 {
                    let dx = ix - st.drag_from.0;
                    let dy = iy - st.drag_from.1;
                    // Freehand: translate every point with the stroke.
                    let points = if orig.kind == 10 {
                        orig.points.iter().enumerate().map(|(k, v)| if k % 2 == 0 { v + dx } else { v + dy }).collect()
                    } else {
                        orig.points.clone()
                    };
                    st.shapes[i] = Shape {
                        x1: orig.x1 + dx,
                        y1: orig.y1 + dy,
                        x2: orig.x2 + dx,
                        y2: orig.y2 + dy,
                        points,
                        ..orig
                    };
                } else {
                    st.shapes[i] = resize_shape(orig, st.drag_handle, ix, iy);
                }
            }
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_delete_selected({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move || {
            {
                let mut st = state.borrow_mut();
                let Some(i) = st.sel.filter(|&i| i < st.shapes.len()) else { return };
                st.shapes.remove(i);
                st.sel = None;
                st.drag_orig = None;
            }
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_undo({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move || {
            {
                let mut st = state.borrow_mut();
                if let Some(s) = st.shapes.pop() {
                    st.redo.push(s);
                }
                st.sel = None;
            }
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_redo({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move || {
            {
                let mut st = state.borrow_mut();
                if let Some(s) = st.redo.pop() {
                    st.shapes.push(s);
                }
            }
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_bg_off({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move || {
            {
                let mut st = state.borrow_mut();
                if st.base.is_none() {
                    return;
                }
                st.bg_preset = BG_NONE;
            }
            if let Some(e) = editor.upgrade() {
                e.set_bg_on(false);
                e.set_bg_preset(BG_NONE);
            }
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_pick_bg_preset({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move |id| {
            {
                let mut st = state.borrow_mut();
                if st.base.is_none() {
                    return;
                }
                st.bg_preset = id;
            }
            if let Some(e) = editor.upgrade() {
                e.set_bg_on(true);
                e.set_bg_preset(id);
            }
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_set_bg_padding({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move |px| {
            state.borrow_mut().bg_padding = px.max(0) as u32;
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_set_bg_radius({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move |px| {
            state.borrow_mut().bg_radius = px.max(0) as u32;
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_set_bg_shadow({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move |on| {
            state.borrow_mut().bg_shadow = on;
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_set_bg_strength({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move |v| {
            state.borrow_mut().bg_shadow_strength = v.clamp(0.0, 100.0) as u32;
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_set_bg_aspect({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move |id| {
            state.borrow_mut().bg_aspect = id;
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_reset_bg({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move || {
            {
                let mut st = state.borrow_mut();
                st.bg_preset = BG_NONE;
                st.bg_custom = (99, 102, 241);
                st.bg_padding = 32;
                st.bg_radius = 16;
                st.bg_shadow = true;
                st.bg_shadow_strength = 60;
                st.bg_aspect = 0;
            }
            if let Some(e) = editor.upgrade() {
                e.set_bg_on(false);
                e.set_bg_preset(BG_NONE);
                e.set_bg_color(slint::Color::from_rgb_u8(99, 102, 241));
                e.set_bg_pad_idx(2);
                e.set_bg_rad_idx(2);
                e.set_bg_shadow(true);
                e.set_bg_shadow_strength(60.0);
                e.set_bg_aspect(0);
            }
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_crop_apply({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move |rxw, ryw, rww, rhw, sw, sh, zoom| {
            {
                let mut st = state.borrow_mut();
                let Some((x1, y1, _)) = map_shot(&st, rxw, ryw, sw, sh, zoom) else { return };
                let Some((x2, y2, _)) = map_shot(&st, rxw + rww, ryw + rhw, sw, sh, zoom) else { return };
                let rw = (x1 - x2).abs().round() as u32;
                let rh = (y1 - y2).abs().round() as u32;
                if rw < 8 || rh < 8 { return; }
                crop_base(&mut st, x1.min(x2).floor() as u32, y1.min(y2).floor() as u32, rw, rh);
            }
            if let Some(e) = editor.upgrade() {
                e.set_zoom(1.0);
                e.set_crop_armed(false);
            }
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_resize_to({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move |w, h| {
            if w < 1.0 || h < 1.0 {
                return;
            }
            {
                let mut st = state.borrow_mut();
                resize_to(&mut st, w.round() as u32, h.round() as u32);
            }
            if let Some(e) = editor.upgrade() {
                e.set_zoom(1.0);
            }
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_bg_solid({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move |c, sync_hsv| {
            let Some(e) = editor.upgrade() else { return };
            {
                let mut st = state.borrow_mut();
                if st.base.is_none() {
                    return;
                }
                apply_solid(&mut st, &e, c.red(), c.green(), c.blue(), sync_hsv);
            }
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_bg_hex_commit({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move |hex| {
            let Some((r, g, b)) = parse_hex(&hex) else { return };
            let Some(e) = editor.upgrade() else { return };
            {
                let mut st = state.borrow_mut();
                if st.base.is_none() {
                    return;
                }
                apply_solid(&mut st, &e, r, g, b, true);
            }
            editor_rerender(&editor, &state);
        }
    });
    editor_w.on_bg_open_picker({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move || {
            let (r, g, b) = state.borrow().bg_custom;
            let (h, s, v) = rgb_to_hsv(r, g, b);
            let hex = format!("#{r:02X}{g:02X}{b:02X}");
            if let Some(e) = editor.upgrade() {
                e.set_bg_hue(h);
                e.set_bg_sat(s);
                e.set_bg_val(v);
                e.set_bg_color(slint::Color::from_rgb_u8(r, g, b));
                e.set_bg_hex(hex.into());
            }
        }
    });
    editor_w.on_save({
        let editor = editor_w.as_weak();
        let state = editor_state.clone();
        move || {
            {
                let st = state.borrow();
                if let (Some(img), Some(path)) = (compose(&st), st.path.as_ref()) {
                    if let Err(e) = save_png(&img, path) {
                        tracing::error!(path = %path.display(), error = %e, "save edited capture");
                    }
                    let _ = save_thumbnail_jpeg(&img, &thumb_path(path)); // regenerated on demand
                }
            }
            if let Some(e) = editor.upgrade() {
                let _ = e.hide();
            }
        }
    });
    editor_w.on_copy({
        let state = editor_state.clone();
        move || {
            let st = state.borrow();
            if let Some(img) = compose(&st)
                && let Err(e) = clipo_platform::copy_image(&img)
            {
                tracing::warn!(error = %e, "copy edited capture to clipboard");
            }
        }
    });
}

/// Apply a solid backdrop colour (the custom "+" swatch + picker). `sync_hsv`
/// also moves the picker cursor (palette/hex picks); the HSV drag passes false
/// since it owns hue/sat/val.
pub fn apply_solid(st: &mut EditorState, e: &EditorWindow, r: u8, g: u8, b: u8, sync_hsv: bool) {
    st.bg_custom = (r, g, b);
    st.bg_preset = BG_CUSTOM;
    let hex = format!("#{r:02X}{g:02X}{b:02X}");
    e.set_bg_on(true);
    e.set_bg_preset(BG_CUSTOM);
    e.set_bg_color(slint::Color::from_rgb_u8(r, g, b));
    e.set_bg_hex(hex.into());
    if sync_hsv {
        let (h, s, v) = rgb_to_hsv(r, g, b);
        e.set_bg_hue(h);
        e.set_bg_sat(s);
        e.set_bg_val(v);
    }
}

/// Push the selected shape's geometry (screenshot px) to the UI so it can draw
/// the selection box + handles, or clear it when nothing is selected.
pub fn update_sel_props(e: &EditorWindow, st: &EditorState) {
    match st.sel.and_then(|i| st.shapes.get(i)) {
        Some(s) => {
            e.set_sel_active(true);
            e.set_sel_kind(s.kind);
            e.set_sel_x1(s.x1);
            e.set_sel_y1(s.y1);
            e.set_sel_x2(s.x2);
            e.set_sel_y2(s.y2);
        }
        None => e.set_sel_active(false),
    }
}

pub fn editor_rerender(editor: &slint::Weak<EditorWindow>, state: &Rc<RefCell<EditorState>>) {
    let st = state.borrow();
    if st.base.is_none() {
        return;
    }
    let Some(e) = editor.upgrade() else { return };
    // The displayed `source` is ONLY the annotated base — the background frame
    // is composited live by the GPU scene graph (Rectangle + drop-shadow), so
    // background tweaks never re-rasterize or re-upload. The full bake happens
    // only on save/copy (`compose`).
    let annotated = rasterize_annotations(&st);
    e.set_source(to_slint_image(&annotated));
    // The blur preset is the only one needing a (cheap, cached) bitmap backdrop.
    if st.bg_preset == BG_BLUR {
        let mut b = st.bg_blur.borrow_mut();
        if b.as_ref().map(|(v, _)| *v) != Some(st.bg_base_ver)
            && let Some(base) = st.base.as_ref()
        {
            *b = Some((st.bg_base_ver, bg_blur_miniature(base)));
        }
        if let Some((_, m)) = b.as_ref() {
            e.set_bg_blur_image(to_slint_image(m));
        }
    }
    // Mirror the background px geometry into the UI (drives the GPU frame layout).
    e.set_bg_padding(st.bg_padding as i32);
    e.set_bg_radius(st.bg_radius as i32);
    if let Some(b) = st.base.as_ref() {
        e.set_base_w(b.width as i32);
        e.set_base_h(b.height as i32);
        e.set_rz_w(b.width.to_string().into());
        e.set_rz_h(b.height.to_string().into());
    }
    update_sel_props(&e, &st);
}

pub fn open_editor(
    editor: &slint::Weak<EditorWindow>,
    state: &Rc<RefCell<EditorState>>,
    path: PathBuf,
    present: impl FnOnce(&EditorWindow),
) {
    let Ok(base) = decode_to_bgra(&path) else { return };
    {
        let mut st = state.borrow_mut();
        st.base = Some(base);
        st.shapes.clear();
        st.redo.clear();
        st.sel = None;
        st.bg_preset = BG_NONE;
        st.bg_custom = (99, 102, 241);
        st.bg_padding = 32;
        st.bg_radius = 16;
        st.bg_shadow = true;
        st.bg_shadow_strength = 60;
        st.bg_aspect = 0;
        st.bg_base_ver += 1;
        *st.base_px.borrow_mut() = None;
        *st.bg_blur.borrow_mut() = None;
        *st.bg_fill_cache.borrow_mut() = None;
    *st.bg_shadow_cache.borrow_mut() = None;
        st.path = Some(path);
    }
    editor_rerender(editor, state);
    if let Some(e) = editor.upgrade() {
        // Reopen in the last window/maximized state; reset zoom + background.
        e.set_zoom(1.0);
        e.set_bg_on(false);
        e.set_bg_preset(BG_NONE);
        e.set_bg_color(slint::Color::from_rgb_u8(99, 102, 241));
        e.set_bg_pad_idx(2);
        e.set_bg_rad_idx(2);
        e.set_bg_shadow(true);
        e.set_bg_shadow_strength(60.0);
        e.set_bg_aspect(0);
        e.set_bg_open(false);
        e.set_bg_cp_open(false);
        e.set_text_editing(false);
        e.set_text_buffer("".into());
        present(&e);
    }
}
