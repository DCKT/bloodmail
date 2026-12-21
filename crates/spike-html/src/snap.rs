//! Option A: offscreen WKWebView (one reused per variant), `takeSnapshot` tiles of at most 4096 pt (8192 px at 2x), RGBA for `Pixels`.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2_app_kit::NSImage;
use objc2_foundation::{NSError, NSNumber, NSPoint, NSRect, NSSize};
use objc2_web_kit::WKSnapshotConfiguration;
use rune::Pixels;
use serde_json::{Value, json};

use crate::driver::{ms, on_ui};
use crate::gfx;
use crate::metrics::{self, log, ms_since};
use crate::offscreen::{self as off, create, eval_str, free, load, wait_loaded, with_main};
use crate::state::{State, Tile};
use crate::{fixtures, pool, sanitize};

const WIDTH: f64 = 640.0;
const TILE_PT: f64 = 4096.0;

struct Tile1 {
    w: usize,
    h: usize,
    rgba: Vec<u8>,
    snap_ms: f64,
    conv_ms: f64,
}

fn snapshot(view: usize, y: f64, h: f64, png: Option<String>) -> Tile1 {
    let (tx, rx) = mpsc::channel();
    let t = Instant::now();
    crate::events::on_main(move || {
        let mtm = MainThreadMarker::new().unwrap();
        with_main(view, |o| {
            // SAFETY: main-thread WebKit call; the block runs on the main thread.
            unsafe {
                let cfg = WKSnapshotConfiguration::new(mtm);
                cfg.setRect(NSRect::new(NSPoint::new(0.0, y), NSSize::new(WIDTH, h)));
                cfg.setSnapshotWidth(Some(&NSNumber::new_f64(WIDTH * 2.0)));
                let block = RcBlock::new(move |img: *mut NSImage, err: *mut NSError| {
                    let snap_ms = ms_since(t);
                    let tc = Instant::now();
                    if img.is_null() || !err.is_null() {
                        let _ = tx.send(Tile1 {
                            w: 0,
                            h: 0,
                            rgba: vec![],
                            snap_ms,
                            conv_ms: 0.0,
                        });
                        return;
                    }
                    let (w, h, rgba) = gfx::nsimage_to_rgba(&*img, png.as_deref());
                    let _ = tx.send(Tile1 {
                        w,
                        h,
                        rgba,
                        snap_ms,
                        conv_ms: ms_since(tc),
                    });
                });
                o.web
                    .takeSnapshotWithConfiguration_completionHandler(Some(&cfg), &block);
            }
        });
    });
    rx.recv_timeout(Duration::from_secs(20)).unwrap_or(Tile1 {
        w: 0,
        h: 0,
        rgba: vec![],
        snap_ms: -1.0,
        conv_ms: 0.0,
    })
}

/// Bands of 128 px that are one flat colour (blank candidates) and the share of fully transparent pixels.
fn analyze(t: &Tile1) -> (usize, usize, f64) {
    let band = 128 * t.w * 4;
    let (mut flat, mut bands) = (0, 0);
    for c in t.rgba.chunks(band.max(4)) {
        bands += 1;
        if c.chunks(4).all(|p| p == &c[..4]) {
            flat += 1;
        }
    }
    let transparent =
        t.rgba.chunks(4).filter(|p| p[3] == 0).count() as f64 / (t.rgba.len() / 4).max(1) as f64;
    (flat, bands, transparent)
}

fn render(view: usize, variant: &str, prefix: &str, keep: bool) -> (Value, Vec<Tile1>) {
    let cids = sanitize::load_cids(&fixtures::dir());
    let (_, html) = fixtures::raw()
        .into_iter()
        .find(|(k, _)| k.starts_with(prefix))
        .unwrap();
    let doc = sanitize::prepare(&html, &cids, true).html;
    on_ui(move || {
        with_main(view, |o| {
            // A reused view keeps the previous page's height; reset it so a short page is not measured as tall.
            let sz = NSSize::new(WIDTH, 800.0);
            if let Some(w) = &o.window {
                w.setContentSize(sz);
            } else {
                o.web.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), sz));
            }
        });
    });
    let t0 = Instant::now();
    load(view, doc);
    wait_loaded(view);
    let load_ms = ms_since(t0);
    let mut height: f64 = eval_str(view, "document.documentElement.scrollHeight".into())
        .parse()
        .unwrap_or(800.0);
    on_ui(move || {
        with_main(view, |o| {
            let sz = NSSize::new(WIDTH, height);
            if let Some(w) = &o.window {
                w.setContentSize(sz);
            } else {
                o.web.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), sz));
            }
        });
    });
    ms(400);
    height = eval_str(view, "document.documentElement.scrollHeight".into())
        .parse()
        .unwrap_or(height);
    let mut tiles = vec![];
    let (mut y, mut n) = (0.0, 0);
    let t1 = Instant::now();
    while y < height {
        let h = (height - y).min(TILE_PT);
        let png = keep.then(|| format!("target/app/spike-html/a-{prefix}-{variant}-t{n}.png"));
        tiles.push(snapshot(view, y, h, png));
        y += h;
        n += 1;
    }
    let total_ms = ms_since(t1);
    let mut info = vec![];
    let mut bytes = 0;
    for t in &tiles {
        let (flat, bands, tr) = analyze(t);
        bytes += t.rgba.len();
        info.push(json!({"px": format!("{}x{}", t.w, t.h), "snapshot_ms": t.snap_ms, "convert_ms": t.conv_ms, "bytes": t.rgba.len(), "flat_bands_of_128px": flat, "bands": bands, "transparent_frac": tr}));
    }
    let r = json!({"variant": variant, "fixture": prefix, "page_height_pt": height, "load_ms": load_ms, "all_tiles_ms": total_ms, "total_bytes": bytes, "tiles": info});
    (r, tiles)
}

fn mem_of(view: usize, baseline: &[u32]) -> Value {
    let pid = on_ui(move || with_main(view, |o| pool::web_pid(&o.web)));
    metrics::memory(baseline, &pid.into_iter().collect::<Vec<_>>())
}

/// Windowless A: one webview per variant, reused for every render, then freed.
/// `include_shown`: also the variant that orders a borderless window front off-screen (needs a desktop session).
pub fn run(include_shown: bool) -> Value {
    assert!(off::load_rules(sanitize::rules_id(), sanitize::BLOCK_RULES));
    let baseline = metrics::webkit_pids();
    let mut out = vec![];
    let mut memory = vec![];
    let mut all = vec![];
    for (variant, window) in [
        ("window_shown_offscreen", 2u8),
        ("window_never_shown", 1),
        ("no_window", 0),
    ] {
        if window == 2 && !include_shown {
            continue;
        }
        let view = create(false, true, (WIDTH, 800.0), window);
        let m0 = mem_of(view, &baseline);
        for f in ["04", "01"] {
            let (r, _) = render(
                view,
                variant,
                f,
                window == 2 || !include_shown && window == 1,
            );
            log(json!({"ev": "snap", "r": r}));
            out.push(r);
        }
        if window == 2 || !include_shown && window == 1 {
            for f in 1..=12 {
                let p: &'static str = Box::leak(format!("{f:02}").into_boxed_str());
                let (r, _) = render(view, variant, p, false);
                all.push(json!({"fixture": p, "height_pt": r["page_height_pt"], "load_ms": r["load_ms"], "snap_ms": r["all_tiles_ms"], "bytes": r["total_bytes"]}));
            }
        }
        let m1 = mem_of(view, &baseline);
        memory.push(json!({"variant": variant, "before": m0, "after_renders": m1}));
        free(view);
    }
    json!({"renders": out, "all_fixtures": all, "memory": memory, "views_created": if include_shown { 3 } else { 2 }})
}

/// In the real window: render the long email, show the tiles in Rune, scroll across the tile seam, validated screenshot.
pub fn run_window() -> Value {
    let base = run(true);
    assert!(off::load_rules(sanitize::rules_id(), sanitize::BLOCK_RULES));
    let view = create(false, true, (WIDTH, 800.0), 2);
    let (_, tiles) = render(view, "display", "04", false);
    free(view);
    let px: Vec<Tile> = tiles
        .iter()
        .filter(|t| t.w > 0)
        .map(|t| Tile {
            px: Pixels::from_rgba(t.w as u32, t.h as u32, t.rgba.clone()),
            w: t.w as u32,
            h: t.h as u32,
        })
        .collect();
    crate::update(move |s: &mut State, tx| {
        s.tiles = px;
        s.pane = crate::state::Pane::Reader;
        tx.scroll_to_y("a-scroll", 3900.0);
    });
    ms(1000);
    let ok = crate::driver::shot_pub("a-tiles-seam");
    json!({"base": base, "seam_screenshot_ok": ok})
}
