//! In-process capture of this app's own window, native views included. Fails on empty or blank images.

use crate::gfx::{self, CGRect};

/// Saves the app window as PNG. Returns `(width_px, content)` or an error, including for all-transparent
/// output (what `CGWindowListCreateImage` returns for an occluded or locked session).
pub fn window_png(window_number: isize, path: &str) -> Result<(usize, String), String> {
    // SAFETY: CoreGraphics calls; CGRectNull asks for the window's own bounds. kCGWindowListOptionIncludingWindow = 1<<3,
    // kCGWindowImageBoundsIgnoreFraming = 1<<0.
    unsafe {
        let null_rect = CGRect {
            x: f64::INFINITY,
            y: f64::INFINITY,
            w: 0.0,
            h: 0.0,
        };
        let img = gfx::CGWindowListCreateImage(null_rect, 1 << 3, window_number as u32, 1);
        if img.is_null() {
            return Err("CGWindowListCreateImage returned null".into());
        }
        let (w, h, rgba) = gfx::cg_to_rgba(img);
        let c = gfx::content(&rgba);
        if w == 0 || h == 0 || gfx::is_blank(c) {
            gfx::CGImageRelease(img);
            return Err(format!("blank capture {w}x{h}: {c:?}"));
        }
        let ok = gfx::write_png(img, path);
        gfx::CGImageRelease(img);
        if ok {
            Ok((w, format!("{c:?}")))
        } else {
            Err("png write failed".into())
        }
    }
}
