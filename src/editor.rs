//! Annotation editor — the Slint half.
//!
//! Everything that is pure pixel maths, shape geometry or glyph rasterisation
//! now lives in the `clipo-image` crate: it builds on any OS, carries the unit
//! tests, and is what the Windows and Linux shells will share whole. What is
//! left here is only the code that touches a Slint window.
//!
//! The blanket re-export below is deliberate — `main.rs` reaches the whole
//! editor API through `editor::`, so moving the maths out stays invisible to it.
use crate::{show_remembered, to_slint_image, EditorWindow};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

pub use clipo_image::*;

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
        if b.as_ref().map(|(v, _)| *v) != Some(st.bg_base_ver) {
            if let Some(base) = st.base.as_ref() {
                *b = Some((st.bg_base_ver, bg_blur_miniature(base)));
            }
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

pub fn open_editor(editor: &slint::Weak<EditorWindow>, state: &Rc<RefCell<EditorState>>, path: PathBuf) {
    let Ok(base) = clipo_capture::decode_to_bgra(&path) else { return };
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
        let maximized = crate::settings::load_settings().editor_maximized;
        e.set_is_maximized(maximized);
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
        show_remembered(&e, 1000.0, 690.0, maximized);
    }
}
