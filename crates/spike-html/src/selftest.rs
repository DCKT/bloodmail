//! `spike-html --selftest`: everything that can be checked without an on-screen window.
//! WebKit runs with no window (or an NSWindow that is never shown), activation policy Prohibited, and a local TCP listener
//! detects any connection a blocked load or a cancelled navigation would still make.

use std::cell::Cell;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSPasteboard,
    NSPasteboardTypeString, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSDate, NSPoint, NSRect, NSRunLoop, NSSize, NSTimer};
use serde_json::{Value, json};

use crate::driver::{ms, on_ui};
use crate::events::{k, modded, on_main, post_key};
use crate::metrics::{self, log};
use crate::offscreen as off;
use crate::pool::{self, Doc, Pool, Scroll, SlotState};
use crate::{fixtures, sanitize, snap};

static DONE: AtomicBool = AtomicBool::new(false);

define_class!(
    /// Stands in for Rune's content view: first responder that counts the keys it receives.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneView"]
    #[ivars = Cell<u32>]
    struct KeyRecorder;

    impl KeyRecorder {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts(&self) -> bool {
            true
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, _e: &objc2_app_kit::NSEvent) {
            self.ivars().set(self.ivars().get() + 1);
        }
    }
);

thread_local! {
    static WINDOW: std::cell::RefCell<Option<(Retained<NSWindow>, Retained<KeyRecorder>)>> = const { std::cell::RefCell::new(None) };
}

pub fn main() {
    let mtm = MainThreadMarker::new().expect("main thread");
    crate::events::DIRECT_TO_WINDOW.store(true, std::sync::atomic::Ordering::SeqCst);
    NSApplication::sharedApplication(mtm)
        .setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    // A repeating timer keeps the run loop non-empty so it services the main queue.
    let _timer = unsafe {
        NSTimer::scheduledTimerWithTimeInterval_repeats_block(1.0, true, &RcBlock::new(|_t| {}))
    };
    let out =
        std::env::var("RM_OUT").unwrap_or_else(|_| "target/app/spike-html/selftest.json".into());
    let worker = std::thread::spawn(move || {
        let r = run();
        DONE.store(true, Ordering::SeqCst);
        r
    });
    while !DONE.load(Ordering::SeqCst) {
        NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.01));
    }
    let r = worker.join().expect("selftest thread");
    let fails: Vec<_> = r["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["pass"] == json!(false))
        .collect();
    println!("{}", serde_json::to_string_pretty(&r["checks"]).unwrap());
    metrics::dump(&out, r.clone());
    println!(
        "\nselftest: {} checks, {} failed -> {out}",
        r["checks"].as_array().unwrap().len(),
        fails.len()
    );
    std::process::exit(i32::from(!fails.is_empty()));
}

struct Checks(Vec<Value>);

impl Checks {
    fn add(&mut self, name: &str, pass: bool, detail: impl Into<Value>) {
        let detail = detail.into();
        eprintln!("[{}] {name}: {detail}", if pass { "PASS" } else { "FAIL" });
        self.0
            .push(json!({"name": name, "pass": pass, "detail": detail}));
    }
}

fn server() -> (u16, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let h2 = hits.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            h2.fetch_add(1, Ordering::SeqCst);
            let _ = s.set_read_timeout(Some(Duration::from_millis(300)));
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let _ = s.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    (port, hits)
}

/// Builds a pool on the main thread once the rule list is available (or failed to compile: then it is not safe).
fn make_pool(
    docs: Vec<Doc>,
    id: &'static str,
    rules_json: &'static str,
    size: usize,
    mode: u8,
) -> bool {
    let (tx, rx) = mpsc::channel();
    on_main(move || {
        let mtm = MainThreadMarker::new().unwrap();
        crate::rules::load(mtm, id, rules_json, move |l| {
            let p = Pool::new(mtm, docs, l, size, mode, (600.0, 400.0));
            let safe = p.is_safe();
            pool::set_current(Some(p));
            let _ = tx.send(safe);
        });
    });
    rx.recv_timeout(Duration::from_secs(15)).unwrap_or(false)
}

fn wait(cond: impl Fn() -> bool, timeout_ms: u64) -> bool {
    let end = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < end {
        if cond() {
            return true;
        }
        ms(10);
    }
    cond()
}

fn with_pool<R: Send + 'static>(f: impl FnOnce(&Rc<Pool>) -> R + Send + 'static) -> R {
    on_ui(move || f(&pool::current().expect("pool")))
}

use std::rc::Rc;

/// Window that never appears on screen, with a key-counting content view and the pool attached to a child container.
fn attach_window() {
    on_ui(|| {
        let mtm = MainThreadMarker::new().unwrap();
        let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(600.0, 400.0));
        // SAFETY: main-thread AppKit setup.
        let w = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc(),
                rect,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { w.setReleasedWhenClosed(false) };
        let rec: Retained<KeyRecorder> = unsafe {
            objc2::msg_send![super(mtm.alloc::<KeyRecorder>().set_ivars(Cell::new(0))), initWithFrame: rect]
        };
        w.setContentView(Some(&rec));
        let container = NSView::initWithFrame(mtm.alloc(), rect);
        rec.addSubview(&container);
        pool::current().unwrap().attach(container);
        w.makeFirstResponder(Some(&rec));
        WINDOW.with(|x| *x.borrow_mut() = Some((w, rec)));
    });
}

fn recorded_keys() -> u32 {
    on_ui(|| WINDOW.with(|x| x.borrow().as_ref().map_or(0, |(_, r)| r.ivars().get())))
}

fn responder() -> String {
    on_ui(|| {
        pool::current()
            .map(|p| p.first_responder_name())
            .unwrap_or_default()
    })
}

fn js(js: &'static str) -> String {
    let (tx, rx) = mpsc::channel();
    on_main(move || {
        let tx2 = tx.clone();
        match pool::current() {
            Some(p) if p.shown_web().is_some() => p.eval_shown(js, move |r| {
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

fn raw(prefix: &str) -> String {
    fixtures::raw()
        .into_iter()
        .find(|(k, _)| k.starts_with(prefix))
        .unwrap()
        .1
}

fn median_max(mut v: Vec<f64>) -> Value {
    if v.is_empty() {
        return json!({"n": 0});
    }
    v.sort_by(f64::total_cmp);
    json!({"n": v.len(), "median": v[v.len() / 2], "max": v[v.len() - 1]})
}

fn run() -> Value {
    let mut c = Checks(vec![]);
    let cids = sanitize::load_cids(&fixtures::dir());
    let (port, hits) = server();
    let host = format!("http://127.0.0.1:{port}");

    // Rule list: compile (or look up) once, then look up again: the second is the warm-launch cost.
    assert!(off::load_rules(sanitize::rules_id(), sanitize::BLOCK_RULES));
    let t = Instant::now();
    let again = off::load_rules(sanitize::rules_id(), sanitize::BLOCK_RULES);
    c.add(
        "rule list lookup works",
        again,
        json!({"second_load_ms": metrics::ms_since(t)}),
    );

    // 1. Content JS off, app JS on.
    let script =
        "<html><body><script>document.title='page-script-ran'</script><p id=p>x</p></body></html>";
    let mut jsres = vec![];
    for js_on in [false, true] {
        let i = off::create(js_on, false, (400.0, 300.0), 0);
        off::load(i, script.into());
        off::wait_loaded(i);
        jsres.push((
            off::eval_on(i, "document.title"),
            off::eval_on(i, "1+1"),
            off::eval_on(i, "document.getElementById('p').tagName"),
        ));
        off::free(i);
    }
    c.add(
        "content JS off: page script does not run",
        jsres[0].0.is_empty(),
        json!({"title": jsres[0].0}),
    );
    c.add(
        "app evaluateJavaScript works with content JS off",
        jsres[0].1 == "2" && jsres[0].2 == "P",
        json!(format!("{:?}", jsres[0])),
    );
    c.add(
        "control: with content JS on the page script runs",
        jsres[1].0 == "page-script-ran",
        json!({"title": jsres[1].0}),
    );

    // 2. Remote loads: which layer blocks.
    let vectors = format!(
        r#"<style>@import url({host}/import.css);body{{background-image:url({host}/bg.png)}}@font-face{{font-family:X;src:url({host}/f.woff)}}p{{font-family:X}}</style>
<p style="cursor:url({host}/c.png),auto;list-style-image:url({host}/l.png)">t</p><img src="{host}/img.png"><img src="//127.0.0.1:{port}/pr.png"><div style="background:url({host}/inline.png)">b</div>"#
    );
    let mut remote = serde_json::Map::new();
    for (csp, rules) in [(false, false), (true, false), (false, true), (true, true)] {
        hits.store(0, Ordering::SeqCst);
        let i = off::create(false, rules, (600.0, 400.0), 0);
        // The sanitizer always runs and keeps these http(s) URLs; `csp` and `rules` switch the two WebKit layers
        // independently, so each is tested alone. The last row is the real pipeline.
        let html = sanitize::prepare(&vectors, &cids, csp).html;
        off::load(i, html);
        off::wait_loaded(i);
        ms(1500);
        remote.insert(
            format!("csp={csp},rules={rules}"),
            json!(hits.load(Ordering::SeqCst)),
        );
        off::free(i);
    }
    let get = |k: &str| remote[k].as_u64().unwrap();
    c.add(
        "remote loads: baseline (no protection) reaches the listener, so the test can see leaks",
        get("csp=false,rules=false") > 0,
        Value::Object(remote.clone()),
    );
    c.add(
        "remote loads: CSP alone blocks",
        get("csp=true,rules=false") == 0,
        json!(get("csp=true,rules=false")),
    );
    c.add(
        "remote loads: rule list alone blocks",
        get("csp=false,rules=true") == 0,
        json!(get("csp=false,rules=true")),
    );
    c.add(
        "remote loads: both layers block",
        get("csp=true,rules=true") == 0,
        json!(get("csp=true,rules=true")),
    );

    // 3. Hostile fixture and cid images in a real WebView.
    let i = off::create(false, true, (600.0, 600.0), 0);
    off::load(i, sanitize::prepare(&raw("10"), &cids, true).html);
    off::wait_loaded(i);
    let dom = off::eval_on(
        i,
        "document.querySelectorAll('script,form,iframe,object,embed,input').length + '/' + document.title",
    );
    c.add(
        "hostile fixture: no script/form/iframe/object/embed/input in the DOM",
        dom == "0/",
        json!(dom),
    );
    off::load(i, sanitize::prepare(&raw("05"), &cids, true).html);
    off::wait_loaded(i);
    ms(300);
    let imgs = off::eval_on(
        i,
        "Array.from(document.images).map(i=>i.complete+':'+i.naturalWidth+'x'+i.naturalHeight).join(',')",
    );
    c.add(
        "cid images render",
        imgs == "true:240x120,true:480x200",
        json!(imgs),
    );
    off::free(i);

    // 4. Pool with links, meta refresh and JS navigation, all aimed at the listener.
    let linkdoc = sanitize::prepare(
        &format!(
            r#"<p>hi</p><a href="{host}/clicked">go</a><a href="mailto:a@b.c">mail</a><a href="javascript:alert(1)">js</a>"#
        ),
        &cids,
        true,
    );
    let mk = |name: &str, p: sanitize::Prepared| Doc {
        name: name.into(),
        plain: sanitize::plain(&p.html),
        html: p.html,
        links: p.links,
    };
    let docs = vec![
        mk("links", linkdoc),
        mk("second", sanitize::prepare("<p>second</p>", &cids, true)),
    ];
    assert!(make_pool(
        docs,
        sanitize::rules_id(),
        sanitize::BLOCK_RULES,
        2,
        2
    ));
    attach_window();
    assert!(wait(|| with_pool(|p| p.all_ready()), 8000), "pool warm");
    with_pool(|p| p.open(0, Instant::now()));
    assert!(wait(|| with_pool(|p| p.shown_fixture() == Some(0)), 5000));
    ms(300);
    let tokens = js(
        "document.querySelectorAll('a[href]').length + '|' + Array.from(document.querySelectorAll('a[href]')).map(a=>a.href).join(',')",
    );
    c.add(
        "document holds inert rm-link tokens, javascript: link removed",
        tokens == "2|rm-link:0,rm-link:1",
        json!(tokens),
    );
    hits.store(0, Ordering::SeqCst);
    js("document.querySelectorAll('a[href]')[0].click(); 1");
    ms(2000);
    let opened = with_pool(|p| p.opened_links.borrow().clone());
    c.add(
        "clicking a link makes 0 connections to its host",
        hits.load(Ordering::SeqCst) == 0,
        json!({"connections": hits.load(Ordering::SeqCst)}),
    );
    c.add(
        "link click is looked up by token and handed to the opener",
        opened == [format!("{host}/clicked")],
        json!(opened),
    );
    js("document.querySelectorAll('a[href]')[1].click(); 1");
    ms(500);
    c.add(
        "mailto link also resolves",
        with_pool(|p| p.opened_links.borrow().len()) == 2,
        json!(with_pool(|p| p.opened_links.borrow().clone())),
    );
    js(Box::leak(
        format!("location.href='{host}/js-nav'; 1").into_boxed_str(),
    ));
    ms(1500);
    c.add(
        "JS location change makes 0 connections",
        hits.load(Ordering::SeqCst) == 0,
        json!(hits.load(Ordering::SeqCst)),
    );
    let cancelled0 = with_pool(|p| p.stats.borrow().cancelled_navigations);
    // Post-sanitize meta refresh: what a sanitizer bypass or a bug would let through.
    let meta = format!(
        r#"<html><head><meta http-equiv="refresh" content="0;url={host}/meta"></head><body>refresh</body></html>"#
    );
    with_pool(move |p| {
        let slot = p.slot_of(0).unwrap();
        p.load_raw_for_test(slot, meta);
    });
    ms(2500);
    c.add("meta refresh after sanitizing makes 0 connections", hits.load(Ordering::SeqCst) == 0, json!({"connections": hits.load(Ordering::SeqCst), "cancelled_navigations_added": with_pool(|p| p.stats.borrow().cancelled_navigations) - cancelled0}));

    // 5. Pool: stale navigations, failures, process termination.
    let s0 = with_pool(|p| p.stats.borrow().clone());
    with_pool(|p| {
        let slot = p.slot_of(0).unwrap();
        p.load_raw_for_test(slot, "<p>first</p>".into());
        p.load_raw_for_test(slot, "<p>second wins</p>".into());
    });
    ms(800);
    let body = js("document.body.innerText");
    let s1 = with_pool(|p| p.stats.borrow().clone());
    c.add("two quick loads in one slot: only the last navigation counts, no stale callback marks it ready", body.contains("second wins") && s1.finished - s0.finished == 1, json!({"body": body, "finished_delta": s1.finished - s0.finished, "stale_ignored_delta": s1.stale_ignored - s0.stale_ignored}));
    let pid = with_pool(|p| p.web_pids().first().copied());
    if let Some(pid) = pid {
        // SAFETY: SIGKILL to our own WebContent child.
        unsafe { kill(pid as i32, 9) };
        let recovered = wait(
            || with_pool(|p| p.stats.borrow().terminated >= 1 && p.all_ready()),
            8000,
        );
        c.add("WebContent process killed: delegate notified and the slot reloads", recovered, json!({"killed_pid": pid, "stats": format!("{:?}", with_pool(|p| p.stats.borrow().clone()))}));
    } else {
        c.add(
            "WebContent process killed: delegate notified and the slot reloads",
            false,
            "no web pid (SPI missing)",
        );
    }

    // 6. Never load into the visible slot: shown is fixture 0; prefetching fixture 1 must use the other slot.
    with_pool(|p| p.open(0, Instant::now()));
    wait(|| with_pool(|p| p.shown_fixture() == Some(0)), 5000);
    with_pool(|p| p.prefetch(&[1]));
    c.add(
        "prefetch never loads into the visible slot",
        with_pool(|p| p.slot_of(1) != p.slot_of(0) && p.shown_fixture() == Some(0)),
        json!(with_pool(|p| (p.slot_of(0), p.slot_of(1)))),
    );
    c.add(
        "drag types unregistered",
        with_pool(|p| p.web(0).registeredDraggedTypes().count() == 0),
        json!(null),
    );

    // 7. Focus: Rune's view keeps first responder, keys all reach it.
    on_ui(|| {
        WINDOW.with(|w| {
            w.borrow()
                .as_ref()
                .map(|(w, r)| w.makeFirstResponder(Some(r)))
        })
    });
    let before = recorded_keys();
    on_ui(|| {
        let p = pool::current().unwrap();
        let w = p.container_window().unwrap();
        w.makeFirstResponder(Some(&p.web(0)));
    });
    ms(100);
    let after_attempt = responder();
    let refused = with_pool(|p| p.stats.borrow().refused);
    c.add("webview cannot keep first responder: becomeFirstResponder is refused and Rune's view gets focus back", after_attempt == "RuneView" && refused >= 1, json!({"responder": after_attempt, "refused": refused}));
    for key in [
        k("j", 38),
        modded(
            "\u{4}",
            "d",
            2,
            objc2_app_kit::NSEventModifierFlags::Control,
        ),
        k(" ", 49),
        k("\u{F701}", 125),
        k("\u{1b}", 53),
        k("\t", 48),
    ] {
        post_key(key);
        ms(40);
    }
    let got = recorded_keys() - before;
    c.add(
        "j, C-d, Space, Down, Escape, Tab all reach Rune's view",
        got == 6,
        json!({"keys_received": got, "of": 6}),
    );
    let reclaims = with_pool(|p| p.stats.borrow().clone());
    log(json!({"ev": "focus_stats", "stats": format!("{reclaims:?}")}));

    // 8. Native scrolling, selection and copy on an unfocused view (long fixture).
    assert!(make_pool(
        fixtures::docs(),
        sanitize::rules_id(),
        sanitize::BLOCK_RULES,
        2,
        2
    ));
    attach_window();
    wait(|| with_pool(|p| p.all_ready()), 8000);
    with_pool(|p| p.open(3, Instant::now()));
    assert!(wait(
        || with_pool(|p| p.shown_fixture() == Some(3) && p.slot_state(3) == Some(SlotState::Ready)),
        5000
    ));
    c.0.extend(scroll_checks().0);
    c.0.extend(copy_checks().0);

    // 9. Fail closed: rule list unavailable (invalid rules), plain text only.
    let evil = format!(
        r#"<p>Plain <b>text</b></p><img src="{host}/leak.png"><a href="{host}/leak">link</a><script>1</script>"#
    );
    let p = sanitize::prepare(&evil, &cids, true);
    let docs = vec![Doc {
        name: "x".into(),
        plain: sanitize::plain(&evil),
        html: p.html,
        links: p.links,
    }];
    let safe = make_pool(docs, "rm-bad-rules", "[{not json", 2, 2);
    attach_window();
    hits.store(0, Ordering::SeqCst);
    wait(|| with_pool(|p| p.all_ready()), 8000);
    with_pool(|p| p.open(0, Instant::now()));
    wait(|| with_pool(|p| p.shown_fixture() == Some(0)), 5000);
    ms(1200);
    let dom = js(
        "document.querySelectorAll('a,img').length + '/' + document.body.innerText.includes('Plain text')",
    );
    c.add(
        "rule list compile failure: pool is not safe and shows plain text only",
        !safe && dom == "0/true" && hits.load(Ordering::SeqCst) == 0,
        json!({"safe": safe, "dom": dom, "connections": hits.load(Ordering::SeqCst)}),
    );

    // 10. Open latency without a window: key to shown and key to painted, pool of 2 and 3, prefetch on.
    let mut lat = serde_json::Map::new();
    for size in [2usize, 3] {
        let docs = fixtures::docs();
        assert!(make_pool(
            docs,
            sanitize::rules_id(),
            sanitize::BLOCK_RULES,
            size,
            2
        ));
        attach_window();
        wait(|| with_pool(|p| p.all_ready()), 8000);
        let mark = metrics::events().len();
        let n = with_pool(|p| p.doc_count());
        for i in 0..n {
            with_pool(move |p| p.prefetch(&(i..n).take(3).collect::<Vec<_>>()));
            ms(400);
            let t0 = Instant::now();
            with_pool(move |p| p.open(i, t0));
            ms(500);
            with_pool(|p| p.hide_all());
            ms(50);
        }
        let ev: Vec<Value> = metrics::events().into_iter().skip(mark).collect();
        let col = |name: &str, key: &str, warm: Option<bool>| -> Vec<f64> {
            ev.iter()
                .filter(|e| e["ev"] == name && warm.is_none_or(|w| e["warm"] == json!(w)))
                .filter_map(|e| e[key].as_f64())
                .collect()
        };
        let painted_ok = ev
            .iter()
            .filter(|e| e["ev"] == "open_painted" && e["ok"] == json!(true))
            .count();
        lat.insert(format!("pool{size}"), json!({
            "warm_key_to_shown_ms": median_max(col("open_shown", "key_to_shown_ms", Some(true))),
            "cold_key_to_shown_ms": median_max(col("open_shown", "key_to_shown_ms", Some(false))),
            "key_to_painted_ms": median_max(col("open_painted", "key_to_painted_ms", None)),
            "painted_ok": painted_ok, "opens": n,
        }));
        let m = metrics::memory(metrics::baseline(), &with_pool(|p| p.web_pids()));
        lat.insert(format!("pool{size}_mem"), m);
    }
    let all_painted = lat
        .values()
        .filter_map(|v| v.get("painted_ok"))
        .all(|n| n.as_u64().unwrap_or(0) > 0);
    c.add(
        "open latency measured windowless (key to shown, key to painted snapshot)",
        all_painted,
        Value::Object(lat.clone()),
    );

    // 10b. Declarative shadow roots in WebKit: no JS needed to attach them, and email CSS stays inside.
    {
        let mk = |id: &str, html: &str| html::MessageInput {
            id: id.into(),
            from: "Alex <a@example.com>".into(),
            body: html::Body::Ready {
                text: None,
                html: Some(html.into()),
            },
            ..Default::default()
        };
        let doc = html::ThreadDoc::build(
            &html::ThreadInput {
                subject: "S".into(),
                messages: vec![
                    mk(
                        "a",
                        "<style>* { color: rgb(255,0,0) } summary { display: none }</style><p id=p>one</p>",
                    ),
                    mk("b", "<p id=p>two</p>"),
                ],
            },
            &html::Options {
                theme: html::Theme::Dark,
                ..Default::default()
            },
        );
        let i = off::create(false, true, (600.0, 600.0), 0);
        off::load(i, doc.html);
        off::wait_loaded(i);
        ms(200);
        let r = off::eval_str(
            i,
            "(()=>{const b=[...document.querySelectorAll('.rm-body')];\
             const col=(e)=>getComputedStyle(e).color;\
             const p=b.map(x=>x.shadowRoot&&x.shadowRoot.querySelector('p'));\
             return JSON.stringify({roots:b.map(x=>!!x.shadowRoot).join(),\
              email_red:p[0]&&col(p[0]),other:p[1]&&col(p[1]),\
              header:col(document.querySelector('.rm-from')),\
              summary_display:getComputedStyle(document.querySelector('summary')).display,\
              email_bg:getComputedStyle(b[1].shadowRoot.querySelector('.rm-email')).backgroundColor,\
              scripts:document.scripts.length})})()"
                .into(),
        );
        let v: Value = serde_json::from_str(&r).unwrap_or(json!({}));
        c.add(
            "shadow roots: attached without JS, email CSS cannot reach chrome or other messages, email stays light in a dark thread",
            v["roots"] == "true,true"
                && v["email_red"] == "rgb(255, 0, 0)"
                && v["other"] != "rgb(255, 0, 0)"
                && v["header"] != "rgb(255, 0, 0)"
                && v["summary_display"] == "flex"
                && v["email_bg"] == "rgb(255, 255, 255)"
                && v["scripts"] == 0,
            v,
        );
        off::free(i);
    }

    // 10c. A hostile `:host` rule must not cover or displace our header (the clip wrapper), and the email's own
    // body/html rules must apply inside its shadow root.
    {
        let variants = [
            ":host{position:fixed!important;inset:0!important;z-index:2147483647!important;contain:none!important;overflow:visible!important;background:#fff!important}",
            ":host{margin-top:-120px!important;position:relative!important;z-index:9!important;background:#ff0!important}",
            ":host{transform:translateY(-140px)!important;position:absolute!important;top:-200px!important;z-index:99!important}",
            ":host{box-shadow:0 -200px 0 200px red!important;position:relative!important;z-index:5!important}",
        ];
        let mut rows = vec![];
        let mut ok = true;
        for (n, v) in variants.iter().enumerate() {
            let evil = format!(
                "<style>{v}</style><div style=\"position:fixed;top:0;left:0;width:100vw;height:100vh;z-index:99999\">cover</div><p>x</p>"
            );
            let doc = html::ThreadDoc::build(
                &html::ThreadInput {
                    subject: "S".into(),
                    messages: vec![
                        html::MessageInput {
                            id: "a".into(),
                            from: "Alex <a@example.com>".into(),
                            to: "me@example.com".into(),
                            unread: true,
                            body: html::Body::Ready {
                                text: None,
                                html: Some(evil),
                            },
                            ..Default::default()
                        },
                        html::MessageInput {
                            id: "b".into(),
                            from: "Sam <s@example.com>".into(),
                            body: html::Body::Ready {
                                text: Some("hi".into()),
                                html: None,
                            },
                            ..Default::default()
                        },
                    ],
                },
                &html::Options::default(),
            );
            let i = off::create(false, true, (640.0, 800.0), 0);
            off::load(i, doc.html);
            off::wait_loaded(i);
            ms(200);
            let r = off::eval_str(
                i,
                "(()=>{const hit=(el)=>{const r=el.getBoundingClientRect();const t=document.elementFromPoint(r.x+r.width/2,r.y+r.height/2);\
                 return !!t&&!!t.closest('summary,.rm-head')&&!t.closest('.rm-body')};\
                 const m=document.querySelector('.rm-msg');\
                 const host=m.querySelector('.rm-body').getBoundingClientRect(),clip=m.querySelector('.rm-clip').getBoundingClientRect();\
                 return JSON.stringify({from:hit(m.querySelector('.rm-from')),row:hit(m.querySelector('.rm-head .rm-row')),\
                 inside:host.top>=clip.top-1&&host.bottom<=clip.bottom+1||host.height===0})})()"
                    .into(),
            );
            let v: Value = serde_json::from_str(&r).unwrap_or(json!({}));
            ok &= v["from"] == true && v["row"] == true;
            rows.push(json!({"variant": n, "result": v}));
            off::free(i);
        }
        c.add(
            "hostile :host rules (fixed overlay, negative margin, transform, shadow) cannot cover our header rows",
            ok,
            json!(rows),
        );

        let fixture_bg = |prefix: &str| -> Value {
            let doc = html::ThreadDoc::build(
                &html::ThreadInput {
                    subject: "S".into(),
                    messages: vec![html::MessageInput {
                        id: "a".into(),
                        from: "a@example.com".into(),
                        cids: cids.clone(),
                        body: html::Body::Ready {
                            text: None,
                            html: Some(raw(prefix)),
                        },
                        ..Default::default()
                    }],
                },
                &html::Options::default(),
            );
            let i = off::create(false, true, (640.0, 800.0), 0);
            off::load(i, doc.html);
            off::wait_loaded(i);
            ms(200);
            let r = off::eval_str(
                i,
                "(()=>{const e=document.querySelector('.rm-body').shadowRoot.querySelector('.rm-email');const s=getComputedStyle(e);\
                 return JSON.stringify({bg:s.backgroundColor,mt:s.marginTop,pad:s.paddingTop})})()"
                    .into(),
            );
            off::free(i);
            serde_json::from_str(&r).unwrap_or(json!({}))
        };
        let n01 = fixture_bg("01");
        let n07 = fixture_bg("07");
        c.add(
            "email body rules apply in the shadow root: 01 keeps #f4f4f4 and margin 0, 07 its own background and padding",
            n01["bg"] == "rgb(244, 244, 244)"
                && n01["mt"] == "0px"
                && (n07["bg"] == "rgb(255, 255, 255)" || n07["bg"] == "rgb(16, 20, 24)")
                && n07["pad"] == "24px",
            json!({"01": n01, "07": n07}),
        );
    }

    // 10d. The CSS scrub holds with both WebKit layers off (no CSP, no rule list): token-fusion, FF/CR newline
    // and escape vectors reach no listener, and `<!--` in a style does not eat the first rule.
    {
        let one = |html: String| {
            html::ThreadDoc::build(
                &html::ThreadInput {
                    subject: "S".into(),
                    messages: vec![html::MessageInput {
                        id: "a".into(),
                        from: "a@example.com".into(),
                        body: html::Body::Ready {
                            text: None,
                            html: Some(html),
                        },
                        ..Default::default()
                    }],
                },
                &html::Options::default(),
            )
            .html
        };
        let no_csp = |h: String| {
            h.replace(
                &format!(
                    "<meta http-equiv=\"Content-Security-Policy\" content=\"{}\">",
                    html::CSP
                ),
                "",
            )
        };
        let vectors = [
            format!("<style>.v{{background:u@import x;rl({host}/c1.png)}}</style><p class=v>x</p>"),
            format!(
                "<style>.v{{content:\"x\x0c}}.v{{background:url({host}/c2.png)}}</style><p class=v>x</p>"
            ),
            format!("<p style=\"content:&quot;x&#13;;background:url({host}/c3.png)\">x</p>"),
            format!(
                "<style>\\75 @import x;rl({host}/c4.png) @@import x;import \"{host}/c5.css\";</style><p>x</p>"
            ),
            format!("<style>p{{background:image-set(\"{host}/c6.png\" 1x)}}</style><p>x</p>"),
        ];
        hits.store(0, Ordering::SeqCst);
        let i = off::create(false, false, (600.0, 400.0), 0);
        for v in &vectors {
            off::load(i, no_csp(one(v.clone())));
            off::wait_loaded(i);
            ms(400);
        }
        let leaked = hits.load(Ordering::SeqCst);
        off::free(i);
        c.add(
            "css scrub alone (no CSP, no rule list): fusion, FF/CR and escape vectors fetch nothing",
            leaked == 0,
            json!({"requests": leaked, "vectors": vectors.len()}),
        );

        let i = off::create(false, true, (600.0, 400.0), 0);
        off::load(
            i,
            one("<style><!--\np{color:rgb(255,0,0)}\n--></style><p>x</p>".into()),
        );
        off::wait_loaded(i);
        ms(200);
        let r = off::eval_str(
            i,
            "getComputedStyle(document.querySelector('.rm-body').shadowRoot.querySelector('p')).color".into(),
        );
        off::free(i);
        c.add(
            "<!-- --> around a style keeps its first rule",
            r == "rgb(255, 0, 0)",
            json!(r),
        );
    }

    // 11. Option A.
    let a = snap::run(false);
    let blank_free = a["renders"].as_array().unwrap().iter().all(|r| {
        r["tiles"].as_array().unwrap().iter().all(|t| {
            t["transparent_frac"].as_f64().unwrap_or(1.0) == 0.0
                && t["bytes"].as_u64().unwrap_or(0) > 0
        })
    });
    c.add("option A renders every variant with no transparent or empty tiles (one webview reused per variant)", blank_free, json!({"views_created": a["views_created"]}));

    json!({"checks": c.0, "latency": lat, "option_a": a})
}

unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

fn scroll_checks() -> Checks {
    let mut c = Checks(vec![]);
    ms(500);
    let y0: f64 = js("window.scrollY").parse().unwrap_or(-1.0);
    for _ in 0..5 {
        with_pool(|p| p.scroll(Scroll::LineDown));
        ms(60);
    }
    ms(200);
    let y1: f64 = js("window.scrollY").parse().unwrap_or(-1.0);
    with_pool(|p| p.scroll(Scroll::Bottom));
    ms(500);
    let (y2, max): (f64, f64) = (
        js("window.scrollY").parse().unwrap_or(-1.0),
        js("document.documentElement.scrollHeight - window.innerHeight")
            .parse()
            .unwrap_or(-2.0),
    );
    with_pool(|p| p.scroll(Scroll::LineUp));
    ms(300);
    let y3: f64 = js("window.scrollY").parse().unwrap_or(-1.0);
    with_pool(|p| p.scroll(Scroll::Top));
    ms(500);
    let y4: f64 = js("window.scrollY").parse().unwrap_or(-1.0);
    c.add(
        "native scrollLineDown x5 scrolls an unfocused view",
        y1 > y0,
        json!({"y0": y0, "y1": y1, "per_line": (y1 - y0) / 5.0}),
    );
    c.add(
        "native scrollToEndOfDocument reaches the bottom",
        (y2 - max).abs() <= 2.0,
        json!({"y": y2, "max": max}),
    );
    c.add(
        "native scrollLineUp, scrollToBeginningOfDocument",
        y3 < y2 && y4 == 0.0,
        json!({"after_up": y3, "top": y4}),
    );
    c
}

fn copy_checks() -> Checks {
    let mut c = Checks(vec![]);
    let saved_items = on_ui(crate::clip::save);
    on_ui(|| {
        let pb = NSPasteboard::generalPasteboard();
        pb.clearContents();
        // SAFETY: valid static NSString constant.
        unsafe { pb.setString_forType(&pool::ns("SENTINEL"), NSPasteboardTypeString) };
    });
    with_pool(|p| p.select_all());
    ms(300);
    let sel_len: usize = js("window.getSelection().toString().length")
        .parse()
        .unwrap_or(0);
    with_pool(|p| p.copy());
    ms(300);
    let got = on_ui(|| {
        // SAFETY: valid static NSString constant.
        unsafe { NSPasteboard::generalPasteboard().stringForType(NSPasteboardTypeString) }
            .map(|s| s.to_string())
            .unwrap_or_default()
    });
    c.add(
        "selectAll: and copy: work on an unfocused view",
        sel_len > 100 && got != "SENTINEL" && got.len() > 100,
        json!({"selection_len": sel_len, "pasteboard_len": got.len()}),
    );
    on_ui(crate::clip::restore);
    let after = on_ui(crate::clip::count);
    c.add(
        "clipboard restored (all items)",
        after == saved_items,
        json!({"items_before": saved_items, "items_after": after}),
    );
    c
}

#[allow(dead_code)]
fn _ensure_slotstate_used(_: SlotState) {}
