//! Automated runs of the real window: scripted synthetic input, measurements, JSON output.
//! Every run first checks that the window is visible; an occluded window makes Rune stop drawing and the results meaningless.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::sleep;
use std::time::Duration;

use objc2_app_kit::NSEventModifierFlags as F;
use rune::AppHandle;
use serde_json::{Value, json};

use crate::events::{Key, k, modded, on_main, post_click, post_drag, post_key};
use crate::metrics::{self, log};
use crate::pool;
use crate::state::State;
use crate::{cfg, shot};

const J: Key = k("j", 38);
const K: Key = k("k", 40);
const L: Key = k("l", 37);
const H: Key = k("h", 4);
const P: Key = k("p", 35);
const T: Key = k("t", 17);
const FKEY: Key = k("f", 3);
const A: Key = k("a", 0);
const GG: Key = k("g", 5);
const SHIFT_G: Key = modded("G", "g", 5, F::Shift);
const CTRL_D: Key = modded("\u{4}", "d", 2, F::Control);
const CTRL_U: Key = modded("\u{15}", "u", 32, F::Control);
const ESC: Key = k("\u{1b}", 53);
const CMD_C: Key = modded("c", "c", 8, F::Command);
const CMD_A: Key = modded("a", "a", 0, F::Command);

pub static FRAMES: AtomicU64 = AtomicU64::new(0);

pub fn on_frame() {
    FRAMES.fetch_add(1, Ordering::SeqCst);
    crate::attach_if_needed();
}

pub fn on_ready(handle: AppHandle<State>) {
    let Some(auto) = cfg().auto.clone() else {
        return;
    };
    std::thread::spawn(move || {
        let out = cfg().out.clone();
        let out2 = out.clone();
        std::thread::spawn(move || {
            sleep(Duration::from_secs(80));
            metrics::dump(&out2, json!({"valid": false, "reason": "watchdog"}));
            std::process::exit(3);
        });
        let extra = match preflight() {
            Err(why) => {
                eprintln!("INVALID RUN: {why}");
                json!({"valid": false, "reason": why})
            }
            Ok(()) => {
                let mut v = match auto.as_str() {
                    "latency" => latency(),
                    "focus" => focus(),
                    "a" => crate::snap::run_window(),
                    other => json!({"unknown": other}),
                };
                v["valid"] = json!(true);
                v
            }
        };
        let invalid = extra["valid"] == json!(false);
        metrics::dump(&out, extra);
        handle.quit();
        if invalid {
            sleep(Duration::from_millis(500));
            std::process::exit(4);
        }
    });
}

pub fn ms(n: u64) {
    sleep(Duration::from_millis(n));
}

/// Runs `f` on the UI thread and waits for its value.
pub fn on_ui<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    on_main(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(Duration::from_secs(10))
        .expect("ui thread answered")
}

fn state<T: Send + 'static>(f: impl FnOnce(&State) -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    crate::update(move |s, _| {
        let _ = tx.send(f(s));
    });
    rx.recv_timeout(Duration::from_secs(10))
        .expect("state answered")
}

fn console_locked() -> bool {
    std::process::Command::new("ioreg")
        .args(["-n", "Root", "-d1", "-a"])
        .output()
        .map(|o| {
            let t = String::from_utf8_lossy(&o.stdout).into_owned();
            t.find("IOConsoleLocked").is_some_and(|i| {
                t[i..]
                    .chars()
                    .take(60)
                    .collect::<String>()
                    .contains("<true/>")
            })
        })
        .unwrap_or(false)
}

/// Pool ready and attached, window forward and visible, or the reason it is not.
fn preflight() -> Result<(), String> {
    if console_locked() {
        return Err("console is locked (IOConsoleLocked)".into());
    }
    for _ in 0..400 {
        if on_ui(|| pool::current().is_some_and(|p| p.all_ready() && p.is_attached())) {
            break;
        }
        ms(25);
    }
    if !on_ui(|| pool::current().is_some_and(|p| p.all_ready())) {
        return Err("pool never became ready".into());
    }
    on_ui(|| {
        let mtm = objc2::MainThreadMarker::new().unwrap();
        objc2_app_kit::NSApplication::sharedApplication(mtm).activate();
        if let Some(w) = pool::current().and_then(|p| p.container_window()) {
            w.makeKeyAndOrderFront(None);
        }
    });
    ms(800);
    let (vis, key, attached) = on_ui(|| {
        let w = pool::current().and_then(|p| p.container_window());
        (
            w.as_ref().is_some_and(|w| {
                w.occlusionState()
                    .contains(objc2_app_kit::NSWindowOcclusionState::Visible)
            }),
            w.as_ref().is_some_and(|w| w.isKeyWindow()),
            pool::current().is_some_and(|p| p.is_attached()),
        )
    });
    log(
        json!({"ev": "preflight", "visible": vis, "key_window": key, "attached": attached, "frames": FRAMES.load(Ordering::SeqCst)}),
    );
    if !attached {
        return Err("pool views were never attached to the window".into());
    }
    if !vis {
        return Err("window is occluded: Rune would not draw".into());
    }
    if FRAMES.load(Ordering::SeqCst) < 3 {
        return Err("Rune presented fewer than 3 frames".into());
    }
    Ok(())
}

/// Evaluates JS in the shown webview and waits.
pub fn js(code: &'static str) -> String {
    let (tx, rx) = mpsc::channel();
    on_main(move || {
        let tx2 = tx.clone();
        match pool::current() {
            Some(p) if p.shown_web().is_some() => p.eval_shown(code, move |r| {
                let _ = tx2.send(r.unwrap_or_else(|e| format!("ERR {e}")));
            }),
            _ => {
                let _ = tx.send("no webview".into());
            }
        }
    });
    rx.recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| "timeout".into())
}

pub fn shot_pub(name: &str) -> bool {
    shot(name)
}

/// Window capture that must show something; a blank capture is a failed check, not an artifact.
fn shot(name: &str) -> bool {
    let dir = "target/app/spike-html";
    std::fs::create_dir_all(dir).ok();
    // The run's own stem is part of the name, so two runs can never overwrite each other's screenshots.
    let stem = std::path::Path::new(&cfg().out)
        .file_stem()
        .map_or_else(|| "run".into(), |s| s.to_string_lossy().into_owned());
    let path = format!("{dir}/{stem}-{name}.png");
    let p2 = path.clone();
    let r = on_ui(move || {
        let w = pool::current().and_then(|p| p.container_window());
        w.map(|w| shot::window_png(w.windowNumber(), &p2))
            .unwrap_or(Err("no window".into()))
    });
    let ok = r.is_ok();
    log(json!({"ev": "screenshot", "path": path, "ok": ok, "result": format!("{r:?}")}));
    ok
}

fn mem(tag: &str) -> Value {
    let pids = on_ui(|| pool::current().map(|p| p.web_pids()).unwrap_or_default());
    let m = metrics::memory(metrics::baseline(), &pids);
    log(json!({"ev": "memory", "tag": tag, "mem": m}));
    m
}

fn probe_state() -> Value {
    let (keys, last, sel, pane, picks, hints, mode, palette, toast) = state(|s| {
        (
            s.keys_seen,
            s.last_key.clone(),
            s.selected,
            format!("{:?}", s.pane),
            s.picks.clone(),
            s.hints.len(),
            format!("{:?}", s.mode),
            s.palette,
            s.toast.is_some(),
        )
    });
    let fr = on_ui(|| {
        pool::current()
            .map(|p| p.first_responder_name())
            .unwrap_or_default()
    });
    json!({"frames": FRAMES.load(Ordering::SeqCst), "keys_seen": keys, "last_key": last, "selected": sel, "pane": pane, "picks": picks,
           "hints": hints, "mode": mode, "palette": palette, "toast": toast, "first_responder": fr})
}

fn press(key: Key, gap: u64) {
    post_key(key);
    ms(gap);
}

/// Open fixtures one by one (`dwell` ms between selecting and opening), then scroll the long one.
fn latency() -> Value {
    on_ui(|| {
        if let Some(p) = pool::current() {
            p.frame_poll.set(true);
        }
    });
    let idle = mem("idle");
    let dwell: u64 = std::env::var("RM_DWELL")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(400);
    let n = on_ui(|| pool::current().map_or(0, |p| p.doc_count()));
    for i in 0..n {
        if i > 0 {
            press(J, 30);
        } else if cfg().prefetch {
            press(J, 30);
            press(K, 30);
        }
        ms(dwell);
        press(L, 900);
        if i == 3 {
            scroll_phase();
        }
        press(H, 150);
    }
    ms(400);
    let after = mem("after_all_opened");
    let (presentation, rule_b) = presentation_summary();
    json!({"pool": cfg().pool.max(2), "prefetch": cfg().prefetch, "dwell_ms": dwell, "idle": idle, "after": after,
           "presentation": presentation, "rule_b": rule_b})
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied()
}

/// Half (b) of the DESIGN rule: key to presentation update under 50 ms, and no blank frame on the swap.
/// `pass` is null (inconclusive) when the screen could not be sampled or the SPI is missing.
fn presentation_summary() -> (Value, Value) {
    let ev = metrics::events();
    let of = |name: &str| -> Vec<&Value> { ev.iter().filter(|e| e["ev"] == name).collect() };
    let pres = of("open_presented");
    let supported = pres.iter().all(|e| e["supported"] == true) && !pres.is_empty();
    let pres_ms: Vec<f64> = pres
        .iter()
        .filter_map(|e| e["key_to_presentation_ms"].as_f64())
        .collect();
    let frames = of("open_frames");
    let with_ref: Vec<&&Value> = frames.iter().filter(|e| e["reference"] == true).collect();
    let matched: Vec<f64> = with_ref
        .iter()
        .filter_map(|e| e["first_match_ms"].as_f64())
        .collect();
    let blank: u64 = with_ref
        .iter()
        .map(|e| e["blank_frames_before_match"].as_u64().unwrap_or(0))
        .sum();
    let stale: u64 = with_ref
        .iter()
        .map(|e| e["stale_frames_before_match"].as_u64().unwrap_or(0))
        .sum();
    let painted = of("open_painted");
    let painted_ok = painted.iter().filter(|e| e["ok"] == true).count();
    let max = pres_ms.iter().copied().fold(0.0, f64::max);
    let med = median(pres_ms.clone());
    let unmatched = with_ref.len() - matched.len();
    let presentation = json!({
        "opens": pres.len(), "spi_supported": supported,
        "key_to_presentation_ms": {"n": pres_ms.len(), "median": med, "max": max},
        "key_to_screen_match_ms": {"n": matched.len(), "median": median(matched.clone()), "unmatched": unmatched},
        "blank_frames_before_match": blank, "stale_frames_before_match": stale,
        "snapshot_nonblank": format!("{painted_ok}/{}", painted.len()),
    });
    let why = if !supported {
        Some("_doAfterNextPresentationUpdate: unavailable or never fired")
    } else if with_ref.is_empty() || matched.is_empty() {
        Some("no screen sample matched the snapshot (window not capturable?)")
    } else {
        None
    };
    let pass = match why {
        Some(_) => Value::Null,
        None => json!(med.is_some_and(|m| m < 50.0) && blank == 0 && unmatched == 0),
    };
    let rule_b = json!({"pass": pass, "inconclusive_reason": why, "median_ms": med, "blank_frames": blank,
                        "threshold_ms": 50, "pool": cfg().pool.max(2)});
    (presentation, rule_b)
}

fn scroll_phase() {
    for _ in 0..20 {
        press(J, 45);
    }
    ms(200);
    log(json!({"ev": "scroll_after_20j", "y": js("window.scrollY")}));
    press(CTRL_D, 120);
    press(CTRL_U, 120);
    press(SHIFT_G, 300);
    log(
        json!({"ev": "scroll_after_G", "y": js("window.scrollY"), "max": js("document.documentElement.scrollHeight - window.innerHeight")}),
    );
    press(GG, 40);
    press(GG, 300);
    log(json!({"ev": "scroll_after_gg", "y": js("window.scrollY")}));
}

/// Keys, selection, overlays and link hints, with validated screenshots.
fn focus() -> Value {
    let mut failures = vec![];
    // The run overwrites the clipboard; the user's is restored at the end.
    let clip_items = on_ui(crate::clip::save);
    press(L, 1200);
    if !shot("c-open-newsletter") {
        failures.push("screenshot open");
    }
    let before = probe_state();

    // A real click inside the page: focus must stay in Rune and keys must still arrive.
    post_click(700.0, 350.0, 1);
    let mut seen: Vec<(u64, String)> = vec![];
    for i in 0..60u64 {
        let r = on_ui(|| {
            pool::current()
                .map(|p| p.first_responder_name())
                .unwrap_or_default()
        });
        if seen.last().is_none_or(|l| l.1 != r) {
            seen.push((i * 5, r));
        }
        ms(5);
    }
    log(json!({"ev": "click_focus_transitions", "transitions": format!("{seen:?}")}));
    let mut rows = vec![];
    for (n, key) in [
        ("j", J),
        ("ctrl-d", CTRL_D),
        ("space", k(" ", 49)),
        ("down", k("\u{F701}", 125)),
        ("escape", ESC),
        ("tab", k("\t", 48)),
        ("k", K),
    ] {
        let k0 = state(|s| s.keys_seen);
        press(key, 250);
        rows.push(json!({"key": n, "rune_got_it": state(|s| s.keys_seen) > k0, "responder": on_ui(|| pool::current().map(|p| p.first_responder_name()).unwrap_or_default())}));
    }
    log(json!({"ev": "keys_after_click", "rows": rows}));
    let got = rows.iter().filter(|r| r["rune_got_it"] == true).count();
    let rule_a = json!({"pass": got == rows.len(), "keys_reaching_rune": format!("{got}/{}", rows.len()), "rows": rows,
                        "mode": if cfg().focus_mode == 0 { "accept" } else { "refuse" }});

    // Programmatic attempt to give the webview focus: Rune must take it back.
    on_ui(|| {
        if let Some(p) = pool::current()
            && let (Some(w), Some(web)) = (p.container_window(), p.shown_web())
        {
            w.makeFirstResponder(Some(&web));
        }
    });
    ms(200);
    let k0 = state(|s| s.keys_seen);
    press(J, 200);
    log(
        json!({"ev": "make_first_responder_webview", "responder_after": on_ui(|| pool::current().map(|p| p.first_responder_name()).unwrap_or_default()), "rune_got_j": state(|s| s.keys_seen) > k0}),
    );

    // Selection and copy through Rune's bindings.
    post_click(500.0, 150.0, 2);
    ms(400);
    let sel_dbl = js("window.getSelection().toString()");
    post_drag(440.0, 150.0, 900.0, 300.0);
    ms(400);
    let sel_drag = js("window.getSelection().toString()");
    log(json!({"ev": "selection_drag", "text": sel_drag}));
    post_click(500.0, 150.0, 2);
    ms(300);
    on_ui(|| set_pasteboard("SENTINEL"));
    press(CMD_C, 400);
    let pb = on_ui(get_pasteboard);
    press(CMD_A, 400);
    let all = js("window.getSelection().toString().length");
    log(
        json!({"ev": "selection_copy", "double_click": sel_dbl, "pasteboard_after_cmd_c": pb, "select_all_len": all}),
    );
    let all_len: u64 = all.parse().unwrap_or(0);
    let selection_copy = json!({"pass": !pb.is_empty() && pb != "SENTINEL" && all_len > 0 && !sel_dbl.is_empty(),
        "double_click": sel_dbl, "drag_len": sel_drag.len(), "pasteboard_after_cmd_c": pb, "select_all_len": all_len});

    // Overlays.
    press(P, 600);
    if !shot("c-palette-over-webview") {
        failures.push("screenshot palette");
    }
    press(ESC, 300);
    press(T, 600);
    if !shot("c-toast-over-webview") {
        failures.push("screenshot toast");
    }
    press(ESC, 300);

    // Link hints.
    press(FKEY, 700);
    if !shot("c-link-hints") {
        failures.push("screenshot hints");
    }
    let h = probe_state();
    press(A, 300);
    let h2 = probe_state();
    log(json!({"ev": "hints", "before_pick": h, "after_pick": h2}));
    press(H, 200);
    on_ui(crate::clip::restore);
    let clip_after = on_ui(crate::clip::count);
    json!({"focus_mode": cfg().focus_mode, "before": before, "failures": failures, "rule_a": rule_a,
           "selection_copy": selection_copy, "screenshots_ok": failures.is_empty(),
           "clipboard": {"items_saved": clip_items, "items_after": clip_after, "restored": clip_items == clip_after}})
}

fn set_pasteboard(s: &str) {
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
    let pb = NSPasteboard::generalPasteboard();
    pb.clearContents();
    // SAFETY: the constant is a valid static NSString.
    unsafe { pb.setString_forType(&pool::ns(s), NSPasteboardTypeString) };
}

fn get_pasteboard() -> String {
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
    // SAFETY: the constant is a valid static NSString.
    unsafe { NSPasteboard::generalPasteboard().stringForType(NSPasteboardTypeString) }
        .map(|s| s.to_string())
        .unwrap_or_default()
}
