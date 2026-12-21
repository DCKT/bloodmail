//! Spike S2: how the reader pane shows an email's original HTML.
//! C: hosted WKWebViews (`pool`, `driver`); A: offscreen render + `takeSnapshot` + `Pixels` tiles (`snap`).
//! `--selftest` runs the windowless checks, `--overlays` the headless Rune overlay report.

mod clip;
mod driver;
mod events;
mod fixtures;
mod gfx;
mod keys;
mod metrics;
mod offscreen;
mod pool;
mod rules;
pub(crate) use html::sanitize;

mod selftest;
mod shot;
mod snap;
mod state;
mod view;

use std::cell::RefCell;
use std::sync::Mutex;
use std::time::Instant;

use objc2::MainThreadMarker;
use rune::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use rune::{App, AppHandle, AppSpec, NativeView};
use serde_json::json;
use state::State;

pub struct Config {
    pub pool: usize,
    pub prefetch: bool,
    /// 0: the webview may take first responder (control); 2: never, Rune reclaims.
    pub focus_mode: u8,
    pub auto: Option<String>,
    pub out: String,
}

pub fn cfg() -> &'static Config {
    static C: std::sync::OnceLock<Config> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        let e = |k: &str| std::env::var(k).ok();
        Config {
            pool: e("RM_POOL").and_then(|v| v.parse().ok()).unwrap_or(3),
            prefetch: e("RM_PREFETCH").is_none_or(|v| v != "0"),
            focus_mode: if e("RM_FOCUS").is_some_and(|v| v == "accept") {
                0
            } else {
                2
            },
            auto: e("RM_AUTO"),
            out: e("RM_OUT").unwrap_or_else(|| "target/app/spike-html/out.json".into()),
        }
    })
}

thread_local! {
    static SLOT: RefCell<Option<NativeView>> = const { RefCell::new(None) };
    static DOCS: RefCell<Option<Vec<pool::Doc>>> = const { RefCell::new(None) };
}

/// The one `NativeView` slot, created on the UI thread by `State::default` and shared with the pool glue.
pub fn host_slot() -> NativeView {
    SLOT.with(|s| s.borrow_mut().get_or_insert_with(NativeView::new).clone())
}

/// Initial overlay for the headless `--overlays` check: "", "toast" or "palette".
pub static INIT: Mutex<String> = Mutex::new(String::new());

pub static HANDLE: Mutex<Option<AppHandle<State>>> = Mutex::new(None);

pub fn update(f: impl FnOnce(&mut State, &mut rune::Tx) + Send + 'static) {
    if let Some(h) = HANDLE.lock().unwrap().as_ref() {
        h.update(f);
    }
}

/// Adds the pool's views to Rune's container once the container is in the window.
pub fn attach_if_needed() {
    let Some(p) = pool::current() else { return };
    let slot = host_slot();
    if p.is_attached() || !slot.in_window() {
        return;
    }
    if let Ok(wh) = slot.window_handle()
        && let RawWindowHandle::AppKit(h) = wh.as_raw()
    {
        // SAFETY: Rune hands out its container NSView; main thread only.
        if let Some(v) = unsafe {
            objc2::rc::Retained::retain(h.ns_view.as_ptr().cast::<objc2_app_kit::NSView>())
        } {
            p.attach(v);
            metrics::log(json!({"ev": "pool_attached"}));
        }
    }
}

/// Creates the pool at startup (not from a presented frame: Rune does not present while occluded).
fn start_pool() {
    let Some(mtm) = MainThreadMarker::new() else {
        metrics::log(json!({"ev": "start_pool_off_main_thread"}));
        return;
    };
    let c = cfg();
    rules::load(
        mtm,
        sanitize::rules_id(),
        sanitize::BLOCK_RULES,
        move |list| {
            let docs = DOCS.with(|d| d.borrow_mut().take()).unwrap_or_default();
            let p = pool::Pool::new(mtm, docs, list, c.pool, c.focus_mode, (400.0, 300.0));
            *p.on_shown.borrow_mut() = Some(Box::new(|_, t0| {
                update(move |s: &mut State, tx| {
                    s.shown_n += 1;
                    tx.after_presented::<State>(move |_, out, _| {
                        let at = match out {
                            rune::PresentedOutcome::Presented(Some(i)) => {
                                Some(metrics::ms_between(t0, i))
                            }
                            _ => None,
                        };
                        metrics::log(
                            json!({"ev": "open_rune_frame_presented", "key_to_presented_ms": at}),
                        );
                    });
                });
            }));
            metrics::log(
                json!({"ev": "pool_ready_safe", "safe": p.is_safe(), "size": c.pool.max(2)}),
            );
            pool::set_current(Some(p));
        },
    );
}

fn main() {
    metrics::start();
    metrics::baseline();
    if std::env::args().any(|a| a == "--overlays") {
        overlays();
        return;
    }
    if std::env::args().any(|a| a == "--selftest") {
        selftest::main();
        return;
    }
    let t = Instant::now();
    let docs = fixtures::docs();
    metrics::log(json!({
        "ev": "sanitize_all", "fixtures": docs.len(), "ms": metrics::ms_since(t),
        "bytes_out": docs.iter().map(|d| d.html.len()).sum::<usize>(),
    }));
    DOCS.with(|d| *d.borrow_mut() = Some(docs));
    let spec = AppSpec::<State>::new(
        "rune-mail spike S2",
        (1100.0, 700.0),
        State::default,
        view::view,
    );
    let app = App::new(spec)
        .on_key_capture(keys::capture)
        .on_frame_presented(|_| driver::on_frame());
    *HANDLE.lock().unwrap() = Some(app.handle());
    let handle = app.handle();
    app.on_ready(move |_w| {
        start_pool();
        driver::on_ready(handle.clone());
    })
    .run();
}

/// Headless: what Rune reports for the hosted view with no overlay, a toast, and a modal palette.
fn overlays() {
    for init in ["", "toast", "palette"] {
        *INIT.lock().unwrap() = init.into();
        let spec = AppSpec::<State>::new("overlays", (1100.0, 700.0), State::default, view::view);
        let mut rt = App::new(spec).headless_runtime((1100.0, 700.0), rune::Env::default());
        rt.frame(0.0);
        rt.frame(0.1);
        let desc: Vec<_> = rt
            .native_views()
            .iter()
            .map(|d| json!({"rect_px": d.rect, "placement": format!("{:?}", d.placement), "inert": d.inert, "occluders": d.occluders.iter().map(|o| o.rect).collect::<Vec<_>>()}))
            .collect();
        println!(
            "overlay={init:?} native_views={}",
            serde_json::Value::Array(desc)
        );
    }
}
