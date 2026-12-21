//! CoreGraphics helpers: CGImage/NSImage to RGBA, PNG writing, and a blankness check for evidence images.

use std::ffi::c_void;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_app_kit::NSImage;
use objc2_foundation::NSString;

#[repr(C)]
pub struct CGRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

unsafe extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
    fn CGColorSpaceRelease(c: *mut c_void);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        w: usize,
        h: usize,
        bpc: usize,
        bpr: usize,
        cs: *mut c_void,
        info: u32,
    ) -> *mut c_void;
    fn CGContextDrawImage(c: *mut c_void, rect: CGRect, img: *mut c_void);
    fn CGContextRelease(c: *mut c_void);
    pub fn CGImageGetWidth(i: *mut c_void) -> usize;
    pub fn CGImageGetHeight(i: *mut c_void) -> usize;
    pub fn CGImageRelease(i: *mut c_void);
    pub fn CGWindowListCreateImage(rect: CGRect, opt: u32, wid: u32, img_opt: u32) -> *mut c_void;
}

/// Draws a CGImage into an RGBA8 buffer (premultiplied, which equals straight for opaque pages).
///
/// # Safety
/// `cg` must be a valid CGImage.
pub unsafe fn cg_to_rgba(cg: *mut c_void) -> (usize, usize, Vec<u8>) {
    // SAFETY: caller guarantees `cg`; the context only writes into `buf`.
    unsafe {
        let (w, h) = (CGImageGetWidth(cg), CGImageGetHeight(cg));
        let mut buf = vec![0u8; w * h * 4];
        let cs = CGColorSpaceCreateDeviceRGB();
        let ctx = CGBitmapContextCreate(buf.as_mut_ptr().cast(), w, h, 8, w * 4, cs, 1);
        CGContextDrawImage(
            ctx,
            CGRect {
                x: 0.0,
                y: 0.0,
                w: w as f64,
                h: h as f64,
            },
            cg,
        );
        CGContextRelease(ctx);
        CGColorSpaceRelease(cs);
        (w, h, buf)
    }
}

/// Writes a CGImage as PNG.
///
/// # Safety
/// `cg` must be a valid CGImage.
pub unsafe fn write_png(cg: *mut c_void, path: &str) -> bool {
    // SAFETY: standard NSBitmapImageRep PNG encoding.
    unsafe {
        let rep: Retained<AnyObject> =
            msg_send![msg_send![class!(NSBitmapImageRep), alloc], initWithCGImage: cg];
        let data: Option<Retained<AnyObject>> = msg_send![&*rep, representationUsingType: 4usize, properties: std::ptr::null::<AnyObject>()];
        match data {
            Some(d) => msg_send![&*d, writeToFile: &*NSString::from_str(path), atomically: true],
            None => false,
        }
    }
}

pub fn nsimage_to_rgba(img: &NSImage, png: Option<&str>) -> (usize, usize, Vec<u8>) {
    // SAFETY: the CGImage is borrowed from the NSImage for the duration of the call.
    unsafe {
        let cg: *mut c_void = msg_send![img, CGImageForProposedRect: std::ptr::null::<c_void>(), context: std::ptr::null::<AnyObject>(), hints: std::ptr::null::<AnyObject>()];
        if let Some(p) = png {
            write_png(cg, p);
        }
        cg_to_rgba(cg)
    }
}

/// Whole-window capture as RGBA: `(width_px, pixels)`.
pub fn capture_window(window_number: u32) -> Option<(usize, Vec<u8>)> {
    // SAFETY: CGRectNull asks for the window's own bounds; the image is released before returning.
    unsafe {
        let null_rect = CGRect {
            x: f64::INFINITY,
            y: f64::INFINITY,
            w: 0.0,
            h: 0.0,
        };
        let img = CGWindowListCreateImage(null_rect, 1 << 3, window_number, 1);
        if img.is_null() {
            return None;
        }
        let (w, _h, rgba) = cg_to_rgba(img);
        CGImageRelease(img);
        (w > 0).then_some((w, rgba))
    }
}

/// What an evidence image contains.
#[derive(Debug, Clone, Copy)]
pub struct Content {
    /// Share of pixels with alpha > 0.
    pub opaque_frac: f64,
    /// More than one distinct pixel value.
    pub varied: bool,
}

pub fn content(rgba: &[u8]) -> Content {
    let n = (rgba.len() / 4).max(1);
    let opaque = rgba.chunks(4).filter(|p| p[3] != 0).count();
    let first = rgba.get(..4);
    let varied = first.is_some_and(|f| rgba.chunks(4).any(|p| p != f));
    Content {
        opaque_frac: opaque as f64 / n as f64,
        varied,
    }
}

/// A usable evidence image has visible pixels and more than one colour.
pub fn is_blank(c: Content) -> bool {
    c.opaque_frac < 0.01 || !c.varied
}

/// Coarse look of a region: 16x16 mean luma plus whether the region has any contrast.
pub struct Sig {
    pub cells: Vec<u8>,
    pub varied: bool,
}

/// `crop` is `(x, y, w, h)` in pixels of an RGBA buffer `w_px` wide, top-left origin; it is clamped to the buffer.
pub fn sig(rgba: &[u8], w_px: usize, crop: (usize, usize, usize, usize)) -> Sig {
    const N: usize = 16;
    let h_px = rgba.len() / 4 / w_px.max(1);
    let (x0, y0) = (crop.0.min(w_px), crop.1.min(h_px));
    let (cw, ch) = (crop.2.min(w_px - x0).max(1), crop.3.min(h_px - y0).max(1));
    let mut sum = [0u64; N * N];
    let mut cnt = [0u64; N * N];
    let (mut lo, mut hi) = (255u32, 0u32);
    for y in 0..ch {
        let row = ((y0 + y) * w_px + x0) * 4;
        let cy = y * N / ch;
        for x in 0..cw {
            let p = &rgba[row + x * 4..row + x * 4 + 3];
            let l = (u32::from(p[0]) * 3 + u32::from(p[1]) * 6 + u32::from(p[2])) / 10;
            lo = lo.min(l);
            hi = hi.max(l);
            let i = cy * N + x * N / cw;
            sum[i] += u64::from(l);
            cnt[i] += 1;
        }
    }
    Sig {
        cells: (0..N * N).map(|i| (sum[i] / cnt[i].max(1)) as u8).collect(),
        varied: hi.saturating_sub(lo) > 8,
    }
}

/// Mean absolute difference of two signatures, 0 to 255.
pub fn sig_diff(a: &Sig, b: &Sig) -> f64 {
    let t: u32 = a
        .cells
        .iter()
        .zip(&b.cells)
        .map(|(x, y)| u32::from(x.abs_diff(*y)))
        .sum();
    f64::from(t) / a.cells.len().max(1) as f64
}
