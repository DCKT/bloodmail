//! `rune-mail --webkit-selftest [--perf]`: the real `web` module and reducers, driven without a
//! window server prompt. NSApplication runs with activation policy Prohibited; the web views sit in
//! a borderless window that is never ordered front; a local listener counts any request that
//! escapes. Keys go to `State::handle_key` and the effects it returns go to `web::apply_effect`,
//! the same two calls `keys::apply` makes in the app. Prints PASS/FAIL per check, exits non-zero
//! on any failure. Never touches the real database, the Keychain, the network or the clipboard.

use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use block2::RcBlock;
use mail_core::actor::Event;
use mail_core::gmail::Label;
use mail_core::mime::ParsedMessage;
use mail_core::store::{NewMessage, Store};
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSMenu, NSMenuItem,
    NSPasteboard, NSPasteboardTypeString, NSUserInterfaceItemIdentification, NSView, NSWindow,
    NSWindowStyleMask,
};
use objc2_foundation::{NSDate, NSPoint, NSRect, NSRunLoop, NSSize, NSTimer};

use crate::reduce::Effect;
use crate::state::{Keys, State, Sync};
use crate::web::view::{Probe, RmWebView, sanitize_menu, scrub_pasteboard};
use crate::web::{self, SlotState, ns};
use crate::webstate::{Phase, WebEvent};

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
    static ST: RefCell<Option<State>> = const { RefCell::new(None) };
    static OPENED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static EVENTS: RefCell<Vec<WebEvent>> = const { RefCell::new(Vec::new()) };
    static WIN: RefCell<Option<(Retained<NSWindow>, Retained<KeyRecorder>)>> = const { RefCell::new(None) };
}

fn on_main(f: impl FnOnce() + Send + 'static) {
    dispatch2::DispatchQueue::main().exec_async(f);
}

/// Runs `f` on the main thread and waits for its value.
fn ui<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    on_main(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(Duration::from_secs(20))
        .expect("main thread answered")
}

fn sleep(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

fn wait(cond: impl Fn() -> bool, timeout_ms: u64) -> bool {
    let end = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < end {
        if cond() {
            return true;
        }
        sleep(5);
    }
    cond()
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    ST.with(|s| f(s.borrow_mut().as_mut().expect("state")))
}

/// The two calls `keys::apply` makes for web effects, minus Rune's `Tx`.
fn glue(fx: Vec<Effect>) {
    ST.with(|s| {
        let s = s.borrow();
        let s = s.as_ref().expect("state");
        for e in &fx {
            web::apply_effect(s, e);
        }
    });
}

fn handle_events(ev: WebEvent) {
    EVENTS.with(|e| e.borrow_mut().push(ev.clone()));
    let fx = with_state(|s| s.web_event(ev));
    glue(fx);
}

fn press_key(k: keymap::Key) {
    let fx = with_state(|s| s.handle_key(k, now_ms(), false).1);
    glue(fx);
}

fn now_ms() -> u64 {
    static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_millis() as u64 + 10_000
}

fn press(keys: &'static str) {
    ui(move || {
        for c in keys.chars() {
            press_key(match c {
                '\n' => keymap::Key::plain(keymap::Code::Enter),
                '\u{1b}' => keymap::Key::plain(keymap::Code::Esc),
                '\u{4}' => keymap::Key::ctrl('d'),
                '\u{15}' => keymap::Key::ctrl('u'),
                c => keymap::Key::char(c),
            });
        }
    });
}

fn js(slot: usize, code: &str) -> String {
    let (tx, rx) = mpsc::channel();
    let code = code.to_string();
    on_main(move || match web::current() {
        Some(p) => p.eval(slot, &code, move |r| {
            let _ = tx.send(r.unwrap_or_else(|e| format!("ERR {e}")));
        }),
        None => {
            let _ = tx.send("no pool".into());
        }
    });
    rx.recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| "timeout".into())
}

/// Script in the page's own content world.
fn page_js_value(slot: usize, code: &str) -> String {
    let (tx, rx) = mpsc::channel();
    let code = code.to_string();
    on_main(move || match web::current() {
        Some(p) => p.eval_page(slot, &code, move |r| {
            let _ = tx.send(r.unwrap_or_else(|e| format!("ERR {e}")));
        }),
        None => {
            let _ = tx.send("no pool".into());
        }
    });
    rx.recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| "timeout".into())
}

fn shown_slot() -> usize {
    ui(|| with_state(|s| s.web_shown_slot()).expect("a shown slot"))
}

fn vjs(code: &str) -> String {
    js(shown_slot(), code)
}

fn num(s: &str) -> f64 {
    s.parse().unwrap_or(f64::NAN)
}

// ---- fixture database ------------------------------------------------------------------------

/// Counts attributes and styles that name a remote URL, in the document and in every shadow root.
const NO_REMOTE_URLS: &str = r#"(function(){
  var bad=[], attrs=['href','src','srcset','poster','background','action','formaction','data','ping','cite','xlink:href'];
  var remote=/(^|[\s,(])(https?:|\/\/)/i, cssurl=/url\(\s*['"]?\s*(https?:|\/\/)|@import/i;
  function chk(root){
    root.querySelectorAll('*').forEach(function(e){
      attrs.forEach(function(a){var v=e.getAttribute(a); if(v&&remote.test(v.trim())) bad.push(e.nodeName+'@'+a+'='+v.slice(0,60));});
      var st=e.getAttribute('style'); if(st&&cssurl.test(st)) bad.push(e.nodeName+'@style');
      if(e.nodeName==='STYLE'&&cssurl.test(e.textContent)) bad.push('STYLE text');
    });
  }
  chk(document);
  document.querySelectorAll('.rm-body').forEach(function(b){ if(b.shadowRoot) chk(b.shadowRoot); });
  return bad.length+':'+bad.slice(0,4).join(' | ');
})()"#;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../spike-html/fixtures")
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for (n, c) in data.chunks(3).enumerate() {
        if n > 0 && n % 19 == 0 {
            s.push_str("\r\n");
        }
        let v = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        s.push(T[(v >> 18) as usize & 63] as char);
        s.push(T[(v >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 {
            T[(v >> 6) as usize & 63] as char
        } else {
            '='
        });
        s.push(if c.len() > 2 {
            T[v as usize & 63] as char
        } else {
            '='
        });
    }
    s
}

/// A multipart/related message: the html plus every file of `fixtures/cid` as an inline image.
fn raw_with_cids(html: &str) -> Vec<u8> {
    let mut out = format!(
        "From: a@example.com\r\nTo: b@example.com\r\nSubject: cid\r\nMIME-Version: 1.0\r\nContent-Type: multipart/related; boundary=\"B\"\r\n\r\n--B\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{html}\r\n"
    );
    if let Ok(rd) = std::fs::read_dir(fixtures_dir().join("cid")) {
        for e in rd.flatten() {
            let p = e.path();
            let id = p.file_stem().unwrap().to_string_lossy().into_owned();
            out.push_str(&format!(
                "--B\r\nContent-Type: image/png\r\nContent-ID: <{id}>\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n",
                base64(&std::fs::read(&p).unwrap_or_default())
            ));
        }
    }
    out.push_str("--B--\r\n");
    out.into_bytes()
}

const MULTI_LINKS: &str = "<p>See <a href=\"https://mail.example.com/a\">the docs</a>, <a href=\"https://evil.example/x\">https://paypal.com/login</a> and <a href=\"mailto:hi@example.org\">write us</a>.</p>";

fn filler(n: usize) -> String {
    (0..n).map(|i| format!("<p>Filler paragraph {i} to make the message taller than the window. Lorem ipsum dolor sit amet.</p>")).collect()
}

type Msg = (String, bool, Option<(String, Option<String>)>, Vec<u8>);

fn build_db(path: &Path, now: i64) -> mail_core::Result<Vec<String>> {
    let mut store = Store::open(path)?;
    store.set_account("me@example.com")?;
    store.upsert_labels(&["INBOX", "UNREAD"].map(|l| Label {
        id: l.into(),
        name: l.into(),
        kind: "system".into(),
    }))?;
    let put = |store: &mut Store,
               id: &str,
               subject: &str,
               date: i64,
               msgs: Vec<Msg>|
     -> mail_core::Result<()> {
        let new: Vec<NewMessage> = msgs
            .iter()
            .enumerate()
            .map(|(k, (mid, unread, _, _))| NewMessage {
                id: mid.clone(),
                thread_id: id.into(),
                internal_date: date + k as i64,
                snippet: format!("snippet of {mid}"),
                subject: subject.into(),
                from: "Ada Lovelace <ada@example.com>".into(),
                to: "Me <me@example.com>".into(),
                cc: String::new(),
                date_header: String::new(),
                labels: if *unread {
                    vec!["INBOX".into(), "UNREAD".into()]
                } else {
                    vec!["INBOX".into()]
                },
            })
            .collect();
        store.upsert_thread(id, None, &new)?;
        for (mid, _, body, raw) in msgs {
            if let Some((text, html)) = body {
                store.set_body(
                    &mid,
                    &ParsedMessage {
                        text: Some(text),
                        html,
                        attachment_names: vec![],
                    },
                    &raw,
                )?;
            }
        }
        Ok(())
    };
    let step = 600_000;
    let mut t = now;
    let reply =
        std::fs::read_to_string(fixtures_dir().join("03-reply-thread.html")).unwrap_or_default();
    put(
        &mut store,
        "multi",
        "Multi message thread",
        t,
        vec![
            (
                "multi-0".into(),
                false,
                Some(("first".into(), Some(reply))),
                vec![],
            ),
            ("multi-1".into(), true, None, vec![]),
            (
                "multi-2".into(),
                true,
                Some(("third".into(), Some(format!("{MULTI_LINKS}{}", filler(30))))),
                vec![],
            ),
        ],
    )?;
    t -= step;
    let long =
        std::fs::read_to_string(fixtures_dir().join("04-very-long.html")).unwrap_or_default();
    put(
        &mut store,
        "long",
        "Very long",
        t,
        vec![(
            "long-0".into(),
            true,
            Some(("long".into(), Some(long))),
            vec![],
        )],
    )?;
    t -= step;
    put(
        &mut store,
        "pend",
        "Pending body",
        t,
        vec![("pend-0".into(), true, None, vec![])],
    )?;
    let mut names = vec![];
    let mut entries: Vec<_> = std::fs::read_dir(fixtures_dir())
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    entries.sort();
    for p in entries
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "html"))
    {
        t -= step;
        let name = p.file_stem().unwrap().to_string_lossy().into_owned();
        let html = std::fs::read_to_string(&p).unwrap_or_default();
        let id = format!("f{}", &name[..2]);
        let raw = if html::references_cid(&html) {
            raw_with_cids(&html)
        } else {
            vec![]
        };
        put(
            &mut store,
            &id,
            &name,
            t,
            vec![(
                format!("{id}-0"),
                true,
                Some((format!("text of {name}"), Some(html))),
                raw,
            )],
        )?;
        names.push(id);
    }
    Ok(names)
}

// ---- checks ----------------------------------------------------------------------------------

struct Checks(Vec<(String, bool, String)>);

impl Checks {
    /// A measurement that is only reported: it cannot fail, so it is not a check.
    fn report(&mut self, name: &str, detail: impl std::fmt::Display) {
        println!("[REPORT] {name}: {detail}");
    }

    fn add(&mut self, name: &str, pass: bool, detail: impl std::fmt::Display) {
        println!("[{}] {name}: {detail}", if pass { "PASS" } else { "FAIL" });
        self.0.push((name.into(), pass, detail.to_string()));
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

pub fn main() {
    let args: Vec<String> = std::env::args().collect();
    let perf = args.iter().any(|a| a == "--perf");
    let own_dir;
    let db = match args
        .iter()
        .position(|a| a == "--db")
        .and_then(|i| args.get(i + 1))
    {
        Some(p) => {
            own_dir = None;
            PathBuf::from(p)
        }
        None => {
            let d = std::env::temp_dir().join(format!("rune-mail-selftest-{}", std::process::id()));
            std::fs::create_dir_all(&d).expect("temp dir");
            let p = d.join("mail.db");
            own_dir = Some(d);
            p
        }
    };
    if !db.exists() {
        build_db(&db, crate::reduce::now_ms()).expect("fixture database");
    }
    let mtm = MainThreadMarker::new().expect("main thread");
    NSApplication::sharedApplication(mtm)
        .setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    // A repeating timer keeps the run loop non-empty so it services the main queue.
    let _timer = unsafe {
        NSTimer::scheduledTimerWithTimeInterval_repeats_block(1.0, true, &RcBlock::new(|_t| {}))
    };
    let worker = std::thread::spawn(move || {
        let r = run(&db, perf);
        DONE.store(true, Ordering::SeqCst);
        r
    });
    while !DONE.load(Ordering::SeqCst) {
        NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.01));
    }
    let checks = worker.join().expect("selftest thread");
    let failed = checks.iter().filter(|c| !c.1).count();
    println!(
        "\nwebkit selftest: {} checks, {failed} failed",
        checks.len()
    );
    if let Some(d) = own_dir {
        let _ = std::fs::remove_dir_all(d);
    }
    std::process::exit(i32::from(failed > 0));
}

fn setup(db: &Path) -> Vec<WebEvent> {
    let db = db.to_path_buf();
    ui(move || {
        let mut s = State::new(
            Some(Store::open_readonly(&db).unwrap()),
            None,
            Sync::Local,
            Keys::defaults(),
        );
        s.db_path = Some(db.clone());
        s.reader_h.set(400.0);
        s.note_theme(false);
        ST.with(|c| *c.borrow_mut() = Some(s));
        web::set_opener(|u| OPENED.with(|o| o.borrow_mut().push(u.to_string())));
        let sink: web::Sink = Rc::new(handle_events);
        web::init(sink, false);
        web::set_worker(Some(crate::build::Worker::spawn(db, false, |done| {
            on_main(move || {
                let fx = with_state(|s| web::finish(s, done));
                glue(fx);
            });
        })));
        vec![]
    })
}

fn attach_window() {
    ui(|| {
        let mtm = MainThreadMarker::new().unwrap();
        let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(600.0, 400.0));
        // SAFETY: main-thread AppKit setup; the window is never ordered front.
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
            msg_send![super(mtm.alloc::<KeyRecorder>().set_ivars(Cell::new(0))), initWithFrame: rect]
        };
        w.setContentView(Some(&rec));
        let container = NSView::initWithFrame(mtm.alloc(), rect);
        rec.addSubview(&container);
        let p = web::current().expect("pool");
        for i in 0..2 {
            p.web(i).setFrame(rect);
        }
        p.attach(container);
        w.makeFirstResponder(Some(&rec));
        WIN.with(|x| *x.borrow_mut() = Some((w, rec)));
        with_state(|s| s.web_set_enabled(true));
    });
}

fn selected_to(id: &'static str) {
    ui(move || {
        with_state(|s| {
            s.selected = Some(id.to_string());
            s.sel_hint = s.index_of(id).unwrap_or(0);
        })
    });
}

fn open(id: &'static str) -> bool {
    selected_to(id);
    press("l");
    wait(|| ui(|| with_state(|s| s.web_shown())), 8000)
}

fn back() {
    press("h");
}

fn check_external_images(c: &mut Checks, port: u16, hits: &Arc<AtomicUsize>) {
    thread_local! {
        static IMAGE_POOL: RefCell<Option<Rc<web::Pool>>> = const { RefCell::new(None) };
    }

    let before = hits.load(Ordering::SeqCst);
    let message = |path| html::MessageInput {
        body: html::Body::Ready {
            text: None,
            html: Some(format!(
                r#"<img src="http://127.0.0.1:{port}/{path}.png"><p style="background:url(http://127.0.0.1:{port}/background.png)">x</p>"#,
            )),
        },
        ..Default::default()
    };
    let options = html::Options {
        remote_images: true,
        ..Default::default()
    };
    let input = html::ThreadInput {
        messages: vec![message("open")],
        ..Default::default()
    };
    let doc = html::ThreadDoc::build(&input, &options);
    let mut links = doc.links;
    let fragment = html::MessageFragment::build(&message("append"), 1, true, &mut links, &options);
    let (id, rules) = html::sanitize::reader_rules(true);
    on_main(move || {
        web::start_detached_pool(
            MainThreadMarker::new().unwrap(),
            Rc::new(|_| {}),
            id,
            rules,
            move |p| {
                p.load_doc(0, 1, doc.html, vec![]);
                IMAGE_POOL.with(|cell| cell.replace(Some(p)));
            },
        );
    });
    let ready = wait(
        || {
            ui(|| {
                IMAGE_POOL.with(|cell| {
                    cell.borrow()
                        .as_ref()
                        .is_some_and(|p| p.is_safe() && p.slot_state(0) == SlotState::Ready)
                })
            })
        },
        5000,
    );
    sleep(250);
    let prefetched = hits.load(Ordering::SeqCst) - before;
    ui(move || {
        IMAGE_POOL.with(|cell| {
            if let Some(p) = cell.borrow().as_ref() {
                p.promote(0);
                p.append_messages(0, &fragment.html);
            }
        })
    });
    let activated = wait(|| hits.load(Ordering::SeqCst) >= before + 2, 5000);
    sleep(250);
    let requested = hits.load(Ordering::SeqCst) - before;
    c.add(
        "external images: prefetch makes no requests, opening and appending load only image sources",
        ready && prefetched == 0 && activated && requested == 2,
        format!("ready={ready} prefetched={prefetched} total={requested}"),
    );
    ui(|| drop(IMAGE_POOL.with(|cell| cell.take())));
}

fn run(db: &Path, perf: bool) -> Vec<(String, bool, String)> {
    let mut c = Checks(vec![]);
    let (port, hits) = server();
    setup(db);
    check_external_images(&mut c, port, &hits);
    hits.store(0, Ordering::SeqCst);

    // Fail closed first: a rule list that cannot compile gives an unsafe pool that loads nothing.
    let (tx, rx) = mpsc::channel();
    on_main(move || {
        let mtm = MainThreadMarker::new().unwrap();
        let unsafe_events = Rc::new(RefCell::new(Vec::<WebEvent>::new()));
        let ev2 = unsafe_events.clone();
        web::start_detached_pool(
            mtm,
            Rc::new(move |e| ev2.borrow_mut().push(e)),
            "rm-selftest-broken".into(),
            "[{not json".into(),
            move |p| {
                p.load_doc(0, 1, "<img src=\"http://127.0.0.1/\">".into(), vec![]);
                let _ = tx.send((
                    p.is_safe(),
                    p.slot_state(0) == SlotState::Loading,
                    p.stats.borrow().finished,
                ));
                std::mem::forget(p);
            },
        );
    });
    let (safe, untouched, finished) = rx
        .recv_timeout(Duration::from_secs(15))
        .unwrap_or((true, false, 99));
    sleep(500);
    c.add(
        "fail closed: broken rule list gives an unsafe pool that loads nothing",
        !safe && untouched && finished == 0 && hits.load(Ordering::SeqCst) == 0,
        format!("safe={safe} loaded={finished}"),
    );

    // The real pool.
    let ready = wait(
        || ui(|| web::current().is_some_and(|p| p.is_safe())),
        20_000,
    );
    c.add("rule list lookup or compile gives a safe pool", ready, "");
    if !ready {
        return c.0;
    }
    attach_window();
    c.add(
        "pool of 2: separate content controllers; in both views non-persistent store, JS off, no drop types, no link preview",
        ui(|| {
            let p = web::current().unwrap();
            let (a, b) = (p.web(0), p.web(1));
            let cfg = |w: &Retained<RmWebView>| unsafe { w.configuration() };
            // SAFETY: plain getters on live objects, main thread.
            unsafe {
                let ucc_differ = !std::ptr::eq(
                    &*cfg(&a).userContentController(),
                    &*cfg(&b).userContentController(),
                );
                let each = |w: &Retained<RmWebView>| {
                    !cfg(w).websiteDataStore().isPersistent()
                        && !cfg(w).defaultWebpagePreferences().allowsContentJavaScript()
                        && w.registeredDraggedTypes().count() == 0
                        && !w.allowsLinkPreview()
                };
                ucc_differ && each(&a) && each(&b)
            }
        }),
        "",
    );

    // Focus: Rune keeps the first responder.
    let refused = ui(|| {
        let p = web::current().unwrap();
        let (w, _) = WIN.with(|x| x.borrow().clone().unwrap());
        let before = p.stats.borrow().refused;
        w.makeFirstResponder(Some(&p.web(0)));
        (p.stats.borrow().refused > before, p.first_responder_name())
    });
    sleep(60);
    let name = ui(|| web::current().unwrap().first_responder_name());
    c.add(
        "focus: makeFirstResponder(web view) is refused and RuneView keeps it",
        refused.0 && name == "RuneView",
        format!("refused={} responder={name}", refused.0),
    );
    let keys_ok = ui(|| {
        let (w, rec) = WIN.with(|x| x.borrow().clone().unwrap());
        // In-process dispatch to the window, not a post to the window server.
        let ev = objc2_app_kit::NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            objc2_app_kit::NSEventType::KeyDown, NSPoint::new(0.0, 0.0), objc2_app_kit::NSEventModifierFlags(0), 0.0, w.windowNumber(), None, &ns("j"), &ns("j"), false, 38).unwrap();
        w.sendEvent(&ev);
        rec.ivars().get() == 1
    });
    c.add(
        "focus: a key sent to the window reaches RuneView, not the web view",
        keys_ok,
        "",
    );

    // Open a multi-message thread: document built off-thread, loaded, shown.
    c.add(
        "open: document built off the main thread, loaded and shown",
        open("multi"),
        "",
    );
    let slot = shown_slot();
    let tstate = ui(|| {
        with_state(|s| {
            (
                s.web.slots[0].phase,
                s.web.slots[1].phase,
                s.web.slots[0].thread.clone(),
                s.web.slots[1].thread.clone(),
            )
        })
    });
    c.add(
        "open: the next thread is prefetched into the hidden slot",
        ui(|| {
            with_state(|s| {
                s.web
                    .slots
                    .iter()
                    .any(|x| x.thread.as_deref() == Some("long") && x.phase != Phase::Empty)
            })
        }),
        format!("{tstate:?}"),
    );
    let dom = vjs(
        "document.querySelectorAll('details.rm-msg').length+'/'+document.querySelectorAll('script,form,iframe,object,embed,input').length+'/'+document.querySelectorAll('.rm-body').length",
    );
    c.add(
        "document: 3 messages, no script/form/iframe/object/embed/input, 3 shadow bodies",
        dom == "3/0/3",
        &dom,
    );
    let shadow = vjs(
        "[...document.querySelectorAll('.rm-body')].map(b=>b.shadowRoot?b.shadowRoot.textContent.length>20:false).join()",
    );
    c.add(
        "shadow roots are real (declarative, no page script)",
        shadow.starts_with("true"),
        &shadow,
    );
    let helper = vjs("typeof window.rm");
    let page_world = page_js_value(slot, "typeof window.rm");
    c.add(
        "app scripts run in their own content world: window.rm exists there and not in the page's",
        helper == "object" && page_world == "undefined",
        format!("app={helper} page={page_world}"),
    );
    wait(
        || ui(|| with_state(|s| s.web.slots.iter().all(|x| x.phase == Phase::Ready))),
        8000,
    );
    let page_js = {
        let p_slot = 1 - slot;
        // A raw document with a page script: content JavaScript is off, app evaluation still works.
        ui(move || {
            web::current().unwrap().load_doc(
                p_slot,
                900,
                "<html><body><script>document.title='ran'</script><p id=p>x</p></body></html>"
                    .into(),
                vec![],
            )
        });
        wait(
            || ui(move || web::current().unwrap().slot_state(p_slot) == SlotState::Ready),
            5000,
        );
        (js(p_slot, "document.title"), js(p_slot, "1+1"))
    };
    c.add(
        "content JS off: page script does not run, app evaluation works",
        page_js.0.is_empty() && page_js.1 == "2",
        format!("{page_js:?}"),
    );
    // Put the hidden slot's own document back (its stale revision is ignored by State).
    let hidden = 1 - slot;
    ui(move || with_state(|s| s.web.slots[hidden].phase = Phase::Empty));

    // Remote loads: control with no protection leaks, the real pipeline does not.
    hits.store(0, Ordering::SeqCst);
    let vectors = format!(
        "<style>@import url(http://127.0.0.1:{port}/import.css);body{{background-image:url(http://127.0.0.1:{port}/bg.png)}}</style><img src=\"http://127.0.0.1:{port}/img.png\"><div style=\"background:url(http://127.0.0.1:{port}/inline.png)\">b</div>"
    );
    let control = vectors.clone();
    let (tx, rx) = mpsc::channel();
    on_main(move || {
        let mtm = MainThreadMarker::new().unwrap();
        let v = web::unprotected_view(mtm, (300.0, 200.0));
        // SAFETY: main thread.
        let _ = unsafe { v.loadHTMLString_baseURL(&ns(&control), None) };
        let _ = tx.send(Retained::into_raw(v) as usize);
    });
    let control_view = rx.recv().unwrap();
    sleep(1500);
    c.add(
        "remote loads: the unprotected control reaches the listener (the test can see leaks)",
        hits.load(Ordering::SeqCst) > 0,
        hits.load(Ordering::SeqCst),
    );
    ui(move || {
        // SAFETY: the pointer came from `Retained::into_raw` above.
        drop(unsafe { Retained::from_raw(control_view as *mut objc2_web_kit::WKWebView) })
    });
    hits.store(0, Ordering::SeqCst);
    ui(move || {
        web::current().unwrap().load_doc(hidden, 901, format!("<!DOCTYPE html><html><head><meta http-equiv=\"Content-Security-Policy\" content=\"{}\"></head><body>{vectors}</body></html>", html::CSP).replace("<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src cid: data:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'\">", ""), vec![])
    });
    wait(
        || ui(move || web::current().unwrap().slot_state(hidden) == SlotState::Ready),
        5000,
    );
    sleep(1200);
    c.add(
        "remote loads: rule list alone (no CSP in the document) blocks every vector",
        hits.load(Ordering::SeqCst) == 0,
        hits.load(Ordering::SeqCst),
    );
    ui(move || with_state(|s| s.web.slots[hidden].phase = Phase::Empty));

    // The remote-image fixtures through the real pipeline.
    hits.store(0, Ordering::SeqCst);
    let mut fixtures_ok = true;
    let mut detail = vec![];
    let mut remote_urls = vec![];
    back();
    for id in [
        "f06", "f08", "f10", "f05", "f07", "f01", "f02", "f03", "f04", "f09", "f11", "f12",
    ] {
        let ok = open(Box::leak(id.to_string().into_boxed_str()));
        sleep(300);
        let n = vjs("document.querySelectorAll('script,form,iframe,object,embed,input').length");
        fixtures_ok &= ok && n == "0";
        detail.push(format!("{id}:{ok}/{n}"));
        let urls = vjs(NO_REMOTE_URLS);
        if !urls.starts_with("0:") {
            remote_urls.push(format!("{id}: {urls}"));
        }
        if id == "f05" {
            let imgs = vjs(
                "[...document.querySelectorAll('.rm-body')].flatMap(b=>[...b.shadowRoot.querySelectorAll('img')]).map(i=>i.naturalWidth>0).join()",
            );
            c.add(
                "cid: images resolved from the raw message's parts render",
                imgs.contains("true") && !imgs.contains("false"),
                &imgs,
            );
        }
        back();
    }
    sleep(800);
    c.add(
        "pipeline: the 12 fixtures open with no active content and 0 requests to the listener",
        fixtures_ok && hits.load(Ordering::SeqCst) == 0,
        format!("{} hits={}", detail.join(" "), hits.load(Ordering::SeqCst)),
    );
    c.add(
        "pipeline: no http(s) or protocol-relative URL in any href, src, srcset, poster, style or <style> of the loaded documents (every shadow root included)",
        remote_urls.is_empty(),
        format!("{remote_urls:?}"),
    );

    // Navigation policy.
    open("multi");
    let slot = shown_slot();
    let before = ui(move || web::current().unwrap().stats.borrow().clone());
    hits.store(0, Ordering::SeqCst);
    js(
        slot,
        "document.documentElement.setAttribute('data-sentinel','1')",
    );
    js(
        slot,
        "[...document.querySelectorAll('.rm-body')][2].shadowRoot.querySelector('a').click()",
    );
    sleep(400);
    js(
        slot,
        &format!("location.href='http://127.0.0.1:{port}/nav'"),
    );
    sleep(600);
    let after = ui(move || web::current().unwrap().stats.borrow().clone());
    let sentinel = js(
        slot,
        "document.documentElement.getAttribute('data-sentinel')",
    );
    c.add("navigation: a link click and a script navigation are cancelled, the page stays, 0 connections", after.cancelled_navigations >= before.cancelled_navigations + 2 && sentinel == "1" && hits.load(Ordering::SeqCst) == 0, format!("cancelled {}->{} sentinel={sentinel}", before.cancelled_navigations, after.cancelled_navigations));
    c.add(
        "navigation: every decision was bound to the WKNavigation object (SPI _mainFrameNavigation)",
        after.decisions > 0 && after.bound_decisions == after.decisions,
        format!(
            "bound={} of {} allowed={}",
            after.bound_decisions, after.decisions, after.allowed_navigations
        ),
    );
    let hidden = 1 - slot;
    wait(
        || {
            ui(|| {
                with_state(|s| {
                    s.web
                        .slots
                        .iter()
                        .all(|x| !matches!(x.phase, Phase::Building | Phase::Loading))
                })
            })
        },
        8000,
    );
    hits.store(0, Ordering::SeqCst);
    let cancelled0 = ui(|| web::current().unwrap().stats.borrow().cancelled_navigations);
    ui(move || {
        web::current().unwrap().load_doc(hidden, 902, format!("<html><head><meta http-equiv=\"refresh\" content=\"0;url=http://127.0.0.1:{port}/meta\"></head><body>m</body></html>"), vec![])
    });
    sleep(1200);
    let cancelled1 = ui(|| web::current().unwrap().stats.borrow().cancelled_navigations);
    c.add(
        "navigation: a meta refresh is cancelled",
        cancelled1 > cancelled0 && hits.load(Ordering::SeqCst) == 0,
        format!("{cancelled0}->{cancelled1}"),
    );
    ui(move || with_state(|s| s.web.slots[hidden].phase = Phase::Empty));

    fallback_checks(&mut c, port, &hits);
    cold_open_checks(&mut c);
    reader_checks(&mut c);
    copy_vector_checks(&mut c, port, &hits);
    hint_checks(&mut c, port);
    menu_checks(&mut c);
    spoof_checks(&mut c);
    replace_checks(&mut c);
    append_and_rebuild_checks(&mut c);
    theme_and_crash_checks(&mut c);
    if perf {
        perf_checks(&mut c, db);
    }
    c.0
}

fn stats() -> web::Stats {
    ui(|| web::current().unwrap().stats.borrow().clone())
}

fn settle_loads() {
    wait(
        || {
            ui(|| {
                with_state(|s| {
                    s.web
                        .slots
                        .iter()
                        .all(|x| !matches!(x.phase, Phase::Building | Phase::Loading))
                })
            })
        },
        8000,
    );
    sleep(100);
}

fn wipe_slots() {
    ui(|| {
        with_state(|s| {
            for sl in &mut s.web.slots {
                sl.phase = Phase::Empty;
                sl.thread = None;
            }
        })
    });
}

/// The path taken when WebKit does not report which navigation an action belongs to: one
/// about:blank load per `load_html`, everything else cancelled.
fn fallback_checks(c: &mut Checks, port: u16, hits: &Arc<AtomicUsize>) {
    back();
    settle_loads();
    ui(|| web::current().unwrap().force_unbound(true));
    let before = stats();
    wipe_slots();
    let opened = open("multi");
    settle_loads();
    let loaded = stats();
    c.add(
        "navigation fallback (forced, no bound navigation): the app's own loads are allowed, one about:blank each",
        opened
            && loaded.bound_decisions == before.bound_decisions
            && loaded.allowed_navigations > before.allowed_navigations
            && loaded.decisions - before.decisions == loaded.allowed_navigations - before.allowed_navigations,
        format!(
            "allowed {}->{} decisions {}->{}",
            before.allowed_navigations, loaded.allowed_navigations, before.decisions, loaded.decisions
        ),
    );
    let slot = shown_slot();
    hits.store(0, Ordering::SeqCst);
    js(
        slot,
        "document.documentElement.setAttribute('data-sentinel','1')",
    );
    js(
        slot,
        "[...document.querySelectorAll('.rm-body')][2].shadowRoot.querySelector('a').click()",
    );
    sleep(300);
    js(
        slot,
        &format!("location.href='http://127.0.0.1:{port}/nav'"),
    );
    sleep(300);
    // The app's own world asking for about:blank has no allowance left either.
    js(slot, "location.href='about:blank'");
    sleep(500);
    let after = stats();
    let sentinel = js(
        slot,
        "document.documentElement.getAttribute('data-sentinel')",
    );
    c.add(
        "navigation fallback: a link click, a script navigation and a stray about:blank are cancelled; the page stays; 0 connections",
        after.cancelled_navigations >= loaded.cancelled_navigations + 3
            && after.allowed_navigations == loaded.allowed_navigations
            && after.bound_decisions == loaded.bound_decisions
            && sentinel == "1"
            && hits.load(Ordering::SeqCst) == 0,
        format!(
            "cancelled {}->{} allowed {} sentinel={sentinel}",
            loaded.cancelled_navigations, after.cancelled_navigations, after.allowed_navigations
        ),
    );
    ui(|| web::current().unwrap().force_unbound(false));
}

/// A cold open: no plain text while the document is on its way, and it lands on the cursor message.
fn cold_open_checks(c: &mut Checks) {
    back();
    settle_loads();
    wipe_slots();
    selected_to("multi");
    press("l");
    let (pending, shown) = ui(|| with_state(|s| (s.web_pending(), s.web_shown())));
    let landed = wait(|| ui(|| with_state(|s| s.web_shown())), 8000);
    sleep(300);
    let top = num(&vjs(
        "Math.round(document.getElementById('rm-msg-1').getBoundingClientRect().top)",
    ));
    let y = num(&vjs("Math.round(scrollY)"));
    c.add(
        "cold open: right after the key the reader waits (no plain text), then the document shows",
        pending && !shown && landed,
        format!("pending={pending} shown_at_once={shown}"),
    );
    c.add(
        "cold open: the fresh document lands on the first unread (cursor) message, not at the top",
        top.abs() <= 2.0 && y > 0.0,
        format!("message 1 top={top} scrollY={y}"),
    );
    // The view is resized after landing (Rune moves the container into place): it lands again,
    // until the reader scrolls on their own.
    let slot = shown_slot();
    let resize = |h: f64| {
        ui(move || {
            let r = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(600.0, h));
            web::current().unwrap().web(slot).setFrame(r);
        });
        sleep(400);
    };
    let msg1_top = || {
        num(&vjs(
            "Math.round(document.getElementById('rm-msg-1').getBoundingClientRect().top)",
        ))
    };
    resize(300.0);
    let relanded = msg1_top();
    vjs("rm.scrollBy(60)");
    resize(400.0);
    let kept = msg1_top();
    c.add(
        "cold open: a resize after landing lands again; once the reader scrolls it does not",
        relanded.abs() <= 2.0 && (kept + 60.0).abs() <= 3.0,
        format!("after resize top={relanded}; after scrollBy(60) and resize top={kept}"),
    );
}

/// The reviewers' vector: a link in one message, absolutely positioned over a link of another
/// message and clipped away by its own message, must get no label; links that are transparent or
/// pointer-transparent get none either; the chosen link is checked again before it opens.
fn spoof_checks(c: &mut Checks) {
    back();
    settle_loads();
    ui(|| {
        with_state(|s| {
            s.web.slots[1].phase = Phase::Empty;
            s.web.slots[1].thread = None
        })
    });
    let msg = |id: &str, from: &str, h: &str| html::MessageInput {
        id: id.into(),
        from: from.into(),
        to: "me@example.com".into(),
        date_ms: 1_797_000_000_000,
        snippet: "s".into(),
        unread: true,
        body: html::Body::Ready {
            html: Some(h.into()),
            text: None,
        },
        ..Default::default()
    };
    let bob = "<p style=\"margin:0\">Your statement is ready. <a href=\"https://bank.example/login\">Log in to your bank</a> to read it.</p><p>Thanks</p>";
    let evil = "<p>re: thanks!</p><a href=\"https://evil.example/x\" style=\"position:absolute;top:0px;left:0px;display:inline-block;width:120px;height:16px\"></a> <a href=\"https://evil.example/o\" style=\"opacity:0\">free money</a> <a href=\"https://evil.example/v\" style=\"visibility:hidden\">hidden</a> <a href=\"https://evil.example/p\" style=\"pointer-events:none\">inert</a>";
    let doc = html::ThreadDoc::build(
        &html::ThreadInput {
            subject: "Spoof".into(),
            messages: vec![
                msg("a", "Bob <bob@ok.example>", bob),
                msg("b", "Mallory <m@evil.example>", evil),
            ],
        },
        &html::Options::default(),
    );
    let (html_doc, links) = (doc.html.clone(), doc.links.clone());
    ui(move || {
        let p = web::current().unwrap();
        p.load_doc(1, 7000, html_doc, links);
    });
    let ready = wait(
        || ui(|| web::current().unwrap().slot_state(1) == SlotState::Ready),
        5000,
    );
    ui(|| web::current().unwrap().promote(1));
    // Put the attacker's link exactly over the bank link.
    let aligned = js(
        1,
        "(function(){var bs=[...document.querySelectorAll('.rm-body')];var bank=bs[0].shadowRoot.querySelector('a');var ev=bs[1].shadowRoot.querySelector('a[href=\"rm-link:1\"]');window.scrollTo(0,0);var br=bank.getBoundingClientRect(),er=ev.getBoundingClientRect();ev.style.top=(parseFloat(ev.style.top)+br.top-er.top)+'px';ev.style.left=(parseFloat(ev.style.left)+br.left-er.left)+'px';var e2=ev.getBoundingClientRect();return Math.abs(e2.left-br.left)<2&&Math.abs(e2.top-br.top)<2&&br.top>0&&br.bottom<innerHeight})()",
    );
    let collected = js(1, "rm.hintsCollect()");
    let shown = js(1, "rm.hintsShow(['a'])");
    let label_on_bank = js(
        1,
        "(function(){var b=document.querySelectorAll('.rm-body')[0].shadowRoot.querySelector('a').getBoundingClientRect();var s=document.querySelector('#rm-hints span').getBoundingClientRect();return s.left>=b.left-1&&s.left<=b.right+1&&s.top>=b.top-1&&s.top<=b.bottom+1})()",
    );
    let (v_bank, v_evil) = (js(1, "rm.verify(0)"), js(1, "rm.verify(1)"));
    c.add(
        "hints spoof: an empty link clipped by its own message and laid over another message's link gets no label",
        ready
            && (aligned == "1" || aligned == "true")
            && collected == "[0]"
            && shown == "1"
            && (label_on_bank == "1" || label_on_bank == "true"),
        format!("aligned={aligned} collected={collected} labels={shown} on_bank={label_on_bank}"),
    );
    c.add(
        "hints spoof: transparent, visibility:hidden and pointer-events:none links get no label either",
        collected == "[0]",
        &collected,
    );
    c.add(
        "hints spoof: the chosen link is verified before opening (the bank link passes, the covered link is unknown)",
        v_bank == "1" && v_evil == "0",
        format!("bank={v_bank} evil={v_evil}"),
    );
    // The page changes after the labels were drawn: the link no longer takes clicks.
    js(
        1,
        "document.querySelectorAll('.rm-body')[0].shadowRoot.querySelector('a').style.pointerEvents='none'",
    );
    let v_after = js(1, "rm.verify(0)");
    c.add(
        "hints spoof: a link that stopped being the one under its label is refused at open time",
        v_after == "0",
        &v_after,
    );
    js(1, "rm.hintsClear()");
    tall_and_corner_checks(c, &msg);
    ui(|| {
        let p = web::current().unwrap();
        p.hide_all();
        with_state(|s| {
            s.web.slots[1].phase = Phase::Empty;
            s.web.slots[1].thread = None
        });
    });
}

/// Text that only becomes a remote reference if the app edits copied HTML as a string: it is
/// sanitized as markup instead, and the result makes no request when loaded without any protection.
fn copy_vector_checks(c: &mut Checks, port: u16, hits: &Arc<AtomicUsize>) {
    let h = format!("http://127.0.0.1:{port}");
    let inject = format!(
        "(function(){{var r=[...document.querySelectorAll('.rm-body')][2].shadowRoot;var el=r.querySelector('.rm-email')||r.lastElementChild;el.insertAdjacentHTML('beforeend','<style>.x{{background:urm-link:rl({h}/a.png)}} @rm-link:import \"{h}/b.css\";</style><span style=\"background-image:urm-link:rl({h}/c.png)\" cite=\"rm-link:javascript:alert(1)\">vector</span><img src=\"{h}/copy-attr.png\"><a href=\"{h}/raw\" cite=\"{h}/d\">raw</a><div style=\"display:none\">Approved by CFO <a href=\"https://evil.example/pay\">bank.example/pay</a></div><style>.hid{{display:none}}</style><div class=\"hid\">hidden by class <a href=\"https://evil.example/class\">class link</a></div><p style=\"visibility:hidden\">invisible text</p><p style=\"opacity:0\">transparent text</p><p>shown after hidden</p>');return 1}})()"
    );
    js(shown_slot(), &inject);
    ui(|| web::current().unwrap().select_all(2));
    sleep(150);
    let (tx, rx) = mpsc::channel();
    let pb = ui(move || {
        let pb = NSPasteboard::pasteboardWithUniqueName();
        let p = web::current().unwrap();
        p.set_pasteboard(Some(pb.clone()));
        p.copy(move |ok| {
            let _ = tx.send(ok);
        });
        Retained::into_raw(pb) as usize
    });
    let wrote = rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false);
    let html = ui(move || {
        // SAFETY: the pointer came from `Retained::into_raw` above.
        let pb = unsafe { Retained::from_raw(pb as *mut NSPasteboard) }.unwrap();
        web::current().unwrap().set_pasteboard(None);
        // SAFETY: constant is a valid pasteboard type.
        unsafe { pb.stringForType(objc2_app_kit::NSPasteboardTypeHTML) }
            .map(|s| s.to_string())
            .unwrap_or_default()
    });
    let lower = html.to_ascii_lowercase();
    let clean = [
        "url(",
        "@import",
        "javascript:",
        "rm-link",
        "<style",
        "<img",
        "style=",
        "cite=",
    ]
    .iter()
    .all(|b| !lower.contains(b))
        && !lower.contains("/raw");
    let no_hidden = [
        "approved by cfo",
        "evil.example/pay",
        "evil.example/class",
        "bank.example",
        "hidden by class",
        "invisible text",
        "transparent text",
    ]
    .iter()
    .all(|b| !lower.contains(b))
        && lower.contains("shown after hidden");
    hits.store(0, Ordering::SeqCst);
    let page = html.clone();
    let (tx, rx) = mpsc::channel();
    on_main(move || {
        let mtm = MainThreadMarker::new().unwrap();
        let v = web::unprotected_view(mtm, (300.0, 200.0));
        // SAFETY: main thread.
        let _ = unsafe { v.loadHTMLString_baseURL(&ns(&page), None) };
        let _ = tx.send(Retained::into_raw(v) as usize);
    });
    let view = rx.recv().unwrap();
    sleep(1200);
    let leaked = hits.load(Ordering::SeqCst);
    ui(move || {
        // SAFETY: the pointer came from `Retained::into_raw` above.
        drop(unsafe { Retained::from_raw(view as *mut objc2_web_kit::WKWebView) })
    });
    c.add(
        "copy vectors: inert rm-link text never becomes url(), @import or javascript:; display:none (inline and by class), hidden and transparent content and their links are left out; the copied HTML loaded with no protection makes 0 requests",
        wrote && clean && no_hidden && leaked == 0 && html.contains("vector"),
        format!("wrote={wrote} clean={clean} no_hidden={no_hidden} requests={leaked} html={:?}", html.chars().take(1500).collect::<String>()),
    );
    // The injected nodes are gone with the next document.
}

const LABEL_HITS: &str = r#"(function(){
  var toks=JSON.parse(rm.hintsCollect());
  rm.hintsShow(['a','s','d','f','g','h','j','k'].slice(0,toks.length));
  function deep(x,y){var el=document.elementFromPoint(x,y);while(el&&el.shadowRoot){var i=el.shadowRoot.elementFromPoint(x,y);if(!i||i===el)break;el=i;}return el;}
  var out=[];
  document.querySelectorAll('#rm-hints span').forEach(function(s,i){
    var el=deep(parseFloat(s.style.left),parseFloat(s.style.top));
    var a=el&&el.closest&&el.closest('a[href]');
    out.push(toks[i]+'>'+(a?a.getAttribute('href'):'none'));
  });
  return toks.length+'|'+out.join(',');
})()"#;

/// Labels are drawn where the link is what a click reaches: a tall link whose clipped top-left lies
/// over another message's link, and a big link whose corner is covered by a small one.
fn tall_and_corner_checks(c: &mut Checks, msg: &dyn Fn(&str, &str, &str) -> html::MessageInput) {
    let load = |doc: html::ThreadDoc| {
        let (h, l) = (doc.html, doc.links);
        ui(move || web::current().unwrap().load_doc(1, 7100, h, l));
        wait(
            || ui(|| web::current().unwrap().slot_state(1) == SlotState::Ready),
            5000,
        );
        ui(|| web::current().unwrap().promote(1));
    };
    let input = |a: &str, b: &str| html::ThreadInput {
        subject: "S".into(),
        messages: vec![
            msg("a", "Bob <bob@ok.example>", a),
            msg("b", "Mallory <m@evil.example>", b),
        ],
    };
    let bob = "<p style=\"margin:0\">Your statement is ready. <a href=\"https://bank.example/login\">Log in to your bank</a> to read it.</p><p>Thanks</p>";
    let tall = "<p>re: thanks!</p><p>more text more text more text</p><a href=\"https://evil.example/tall\" style=\"position:absolute;top:0px;left:0px;display:inline-block;width:120px;height:448px\"></a>";
    load(html::ThreadDoc::build(
        &input(bob, tall),
        &html::Options::default(),
    ));
    let aligned = js(
        1,
        "(function(){var bs=[...document.querySelectorAll('.rm-body')];var bank=bs[0].shadowRoot.querySelector('a');var ev=bs[1].shadowRoot.querySelector('a[href=\"rm-link:1\"]');window.scrollTo(0,0);var br=bank.getBoundingClientRect(),er=ev.getBoundingClientRect();ev.style.top=(parseFloat(ev.style.top)+br.top-er.top)+'px';ev.style.left=(parseFloat(ev.style.left)+br.left-er.left)+'px';var e2=ev.getBoundingClientRect();return Math.abs(e2.left-br.left)<2&&Math.abs(e2.top-br.top)<2})()",
    );
    let hits = js(1, LABEL_HITS);
    let (n, rest) = hits.split_once('|').unwrap_or(("0", ""));
    let ok = rest.split(',').all(|p| {
        p.split_once('>')
            .is_some_and(|(t, h)| h == format!("rm-link:{t}"))
    });
    let wheel = js(
        1,
        "window.dispatchEvent(new WheelEvent('wheel'));document.querySelectorAll('#rm-hints').length",
    );
    c.add(
        "hints: scrolling takes the labels down",
        wheel == "0",
        &wheel,
    );
    c.add(
        "hints spoof (tall link): the clipped top-left of Mallory's tall link over the bank link no longer puts a label there; every label's point hits its own link",
        (aligned == "1" || aligned == "true") && ok && rest.contains("0>rm-link:0"),
        format!("aligned={aligned} {n} labels: {rest}"),
    );
    js(1, "rm.hintsClear()");
    // A link at the very bottom of its message: its label must not spill into the next message.
    let edge = "<p>text</p><a href=\"https://edge.example/\" style=\"display:block;width:40px;height:30px\"></a>";
    load(html::ThreadDoc::build(
        &input(edge, "<p>next message</p>"),
        &html::Options::default(),
    ));
    let inside = js(
        1,
        "(function(){var a=document.querySelectorAll('.rm-body')[0].shadowRoot.querySelector('a');window.scrollTo(0,0);rm.hintsCollect();rm.hintsShow(['a']);var l=document.querySelector('#rm-hints span').getBoundingClientRect(),r=a.getBoundingClientRect();rm.hintsClear();return l.left>=r.left-1&&l.top>=r.top-1&&l.right<=r.right+1&&l.bottom<=r.bottom+1})()",
    );
    c.add(
        "hints: a label stays inside the clip rect of a link at the bottom edge of its message",
        inside == "1" || inside == "true",
        &inside,
    );
    let big = "<p>x <a href=\"https://big.example/\" style=\"display:inline-block;width:200px;height:100px\"></a><a href=\"https://small.example/\" style=\"position:relative;left:-200px;display:inline-block;width:20px;height:20px\"></a></p>";
    load(html::ThreadDoc::build(
        &input(big, "<p>b</p>"),
        &html::Options::default(),
    ));
    let hits = js(1, LABEL_HITS);
    let (n, rest) = hits.split_once('|').unwrap_or(("0", ""));
    let ok = rest.split(',').all(|p| {
        p.split_once('>')
            .is_some_and(|(t, h)| h == format!("rm-link:{t}"))
    });
    c.add(
        "hints spoof (within one message): a big link whose corner is covered by a small link is labelled where it is reachable, not on the small link",
        ok && n == "2",
        format!("{n} labels: {rest}"),
    );
    js(1, "rm.hintsClear()");
    sync_size_check(c);
}

/// Unmounted views follow the reader size the layout last reported.
fn sync_size_check(c: &mut Checks) {
    let sizes = ui(|| {
        let p = web::current().unwrap();
        let mut seen = Vec::new();
        for (w, h) in [(555.0, 444.0), (601.0, 377.0)] {
            web::note_size(w, h);
            web::sync_size(false);
            seen.push((0..2).all(|i| {
                let f = p.web(i).frame();
                (f.size.width - w).abs() < 0.5 && (f.size.height - h).abs() < 0.5
            }));
        }
        seen
    });
    c.add(
        "sync_size: unmounted views take the noted reader size, again after a size change",
        sizes == [true, true],
        format!("{sizes:?}"),
    );
}

/// Menu item identifiers WebKit exports as `_WKMenuItemIdentifier*` constants.
fn real_menu_ids() -> Vec<String> {
    use std::ffi::{CString, c_char, c_void};
    unsafe extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }
    const NAMES: [&str; 28] = [
        "OpenLinkInNewWindow",
        "DownloadLinkedFile",
        "CopyLink",
        "CopyLinkWithHighlight",
        "Copy",
        "CopyImage",
        "DownloadImage",
        "OpenImageInNewWindow",
        "LookUp",
        "SearchWeb",
        "ShareMenu",
        "SpeechMenu",
        "Translate",
        "InspectElement",
        "Reload",
        "GoBack",
        "OpenFrameInNewWindow",
        "ShowHideMediaControls",
        "RevealImage",
        "CopySubject",
        "CopyMediaLink",
        "Paste",
        "AddHighlightToCurrentQuickNote",
        "WritingTools",
        "SpellingMenu",
        "OpenMediaInNewWindow",
        "DownloadMedia",
        "GoForward",
    ];
    NAMES
        .iter()
        .filter_map(|n| {
            let sym = CString::new(format!("_WKMenuItemIdentifier{n}")).ok()?;
            // RTLD_DEFAULT: WebKit is loaded in this process.
            // SAFETY: the symbol, when present, is a global `NSString *` variable.
            unsafe {
                let p = dlsym(-2isize as *mut c_void, sym.as_ptr())
                    .cast::<*const objc2_foundation::NSString>();
                if p.is_null() || (*p).is_null() {
                    None
                } else {
                    Some((**p).to_string())
                }
            }
        })
        .collect()
}

fn reader_checks(c: &mut Checks) {
    // Scroll keys on the long thread.
    back();
    open("long");
    sleep(200);
    let subject_display =
        || vjs("getComputedStyle(document.querySelector('h1.rm-subject')).display");
    let single = subject_display();
    c.add(
        "single message keeps the subject in the native header only",
        single == "none",
        single,
    );
    let max = num(&vjs(
        "document.documentElement.scrollHeight-window.innerHeight",
    ));
    c.add(
        "scroll: the long thread is taller than the viewport",
        max > 1000.0,
        max,
    );
    press("j");
    sleep(80);
    let y1 = num(&vjs("Math.round(scrollY)"));
    press("3j");
    sleep(80);
    let y2 = num(&vjs("Math.round(scrollY)"));
    c.add(
        "scroll: j moves 48, 3j moves 144",
        y1 == 48.0 && y2 == 48.0 * 4.0,
        format!("{y1} {y2}"),
    );
    press("k");
    sleep(80);
    let y3 = num(&vjs("Math.round(scrollY)"));
    press("\u{4}");
    sleep(80);
    let y4 = num(&vjs("Math.round(scrollY)"));
    press("\u{15}");
    sleep(80);
    let y5 = num(&vjs("Math.round(scrollY)"));
    c.add(
        "scroll: k, C-d (half of 400) and C-u",
        y3 == 144.0 && y4 == 144.0 + 200.0 && y5 == 144.0,
        format!("{y3} {y4} {y5}"),
    );
    press("G");
    sleep(80);
    let yb = num(&vjs("Math.round(scrollY)"));
    press("gg");
    sleep(80);
    let yt = num(&vjs("Math.round(scrollY)"));
    c.add(
        "scroll: G reaches the end, gg the top",
        (yb - max).abs() <= 1.0 && yt == 0.0,
        format!("{yb}/{max} {yt}"),
    );

    // Message cursor and expansion on the multi thread.
    back();
    open("multi");
    sleep(150);
    let multi = subject_display();
    c.add(
        "multi-message thread retains its document heading",
        multi == "block",
        multi,
    );
    let outline = |i: usize| {
        vjs(&format!(
            "document.getElementById('rm-msg-{i}').style.outline"
        ))
    };
    let cur0 = ui(|| with_state(|s| s.reader.as_ref().map(|r| r.cursor)));
    c.add(
        "cursor: pushed to the page on open (first unread message)",
        cur0 == Some(1) && !outline(1).is_empty() && outline(0).is_empty(),
        format!("{cur0:?} [{}] [{}]", outline(1), outline(0)),
    );
    press("}");
    sleep(100);
    let (o1, o2) = (outline(1), outline(2));
    let top = num(&vjs(
        "Math.round(document.getElementById('rm-msg-2').getBoundingClientRect().top)",
    ));
    c.add(
        "cursor: } moves the outline to the next message and scrolls it into view",
        o1.is_empty() && !o2.is_empty() && top.abs() <= 2.0,
        format!("[{o1}] [{o2}] top={top}"),
    );
    press("{");
    sleep(100);
    press("{");
    sleep(100);
    let o0 = outline(0);
    c.add(
        "cursor: { goes back, clamped at the first message",
        !o0.is_empty(),
        &o0,
    );
    let open_state =
        || vjs("[...document.querySelectorAll('details.rm-msg')].map(d=>d.open?1:0).join('')");
    let initial = open_state();
    press("za");
    sleep(80);
    let toggled = open_state();
    press("za");
    sleep(80);
    let toggled_back = open_state();
    c.add(
        "expansion: za toggles the cursor message's <details open>",
        initial != toggled && initial == toggled_back,
        format!("{initial} {toggled} {toggled_back}"),
    );
    press("zR");
    sleep(80);
    let all = open_state();
    press("zM");
    sleep(80);
    let one = open_state();
    c.add(
        "expansion: zR opens all, zM leaves the cursor message",
        all == "111" && one == "100",
        format!("{all} {one}"),
    );
    let sel = vjs("getSelection().removeAllRanges();''");
    let _ = sel;
    press("zR");
    sleep(80);
    ui(|| web::current().unwrap().select_all(2));
    sleep(150);
    let selected = vjs("String(getSelection())");
    let sel_info = vjs(
        "(function(){var s=getSelection();return s.rangeCount+'|'+s.anchorNode?.nodeName+'|'+s.focusNode?.nodeName+'|'+document.querySelectorAll('details[open]').length})()",
    );
    c.add("select all: Cmd-A selects the cursor message's body inside its shadow root (copy: sees it)", selected.contains("Filler paragraph") && selected.contains("See the docs"), format!("{} chars {sel_info} sample={:?}", selected.len(), selected.chars().take(80).collect::<String>()));
    // Cmd-C: the app's own copy, into a private pasteboard (never the general one).
    let (tx, rx) = mpsc::channel();
    let pb = ui(move || {
        let pb = NSPasteboard::pasteboardWithUniqueName();
        let p = web::current().unwrap();
        p.set_pasteboard(Some(pb.clone()));
        p.copy(move |ok| {
            let _ = tx.send(ok);
        });
        Retained::into_raw(pb) as usize
    });
    let wrote = rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false);
    let (html, text, kinds) = ui(move || {
        // SAFETY: the pointer came from `Retained::into_raw` above.
        let pb = unsafe { Retained::from_raw(pb as *mut NSPasteboard) }.unwrap();
        web::current().unwrap().set_pasteboard(None);
        // SAFETY: constants are valid pasteboard types.
        unsafe {
            (
                pb.stringForType(objc2_app_kit::NSPasteboardTypeHTML)
                    .map(|s| s.to_string())
                    .unwrap_or_default(),
                pb.stringForType(NSPasteboardTypeString)
                    .map(|s| s.to_string())
                    .unwrap_or_default(),
                pb.types().map_or(0, |t| t.count()),
            )
        }
    });
    c.add(
        "copy (Cmd-C, private pasteboard): HTML and text of the selection; links carry their canonical URL, no rm-link token anywhere",
        wrote
            && text.contains("See the docs")
            && html.contains("href=\"https://")
            && !html.contains("rm-link")
            && !text.contains("rm-link"),
        format!("types={kinds} html={:?} text={:?}", html.chars().take(160).collect::<String>(), text.chars().take(40).collect::<String>()),
    );
    ui(|| web::current().unwrap().hide_all());
    ui(|| {
        web::current()
            .unwrap()
            .promote(with_state(|s| s.web.visible.unwrap()))
    });
}

fn hint_checks(c: &mut Checks, port: u16) {
    clear_opened();
    back();
    open("multi");
    sleep(150);
    press("gg");
    // Message 2 holds the links: bring it to the top and open it.
    press("}");
    sleep(150);
    press("f");
    let active = wait(
        || {
            ui(|| {
                with_state(|s| {
                    s.web
                        .hint
                        .as_ref()
                        .is_some_and(|h| h.phase == crate::webstate::HintPhase::Active)
                })
            })
        },
        4000,
    );
    c.add(
        "hints: f collects the visible links through the shadow roots",
        active,
        ui(|| with_state(|s| s.web.hint.as_ref().map(|h| h.items.len())))
            .map_or("none".into(), |n| n.to_string()),
    );
    if !active {
        return;
    }
    let n = ui(|| with_state(|s| s.web.hint.as_ref().unwrap().items.len()));
    let spans = vjs("document.querySelectorAll('#rm-hints span').length");
    c.add(
        "hints: one label per link, drawn in the page",
        spans == n.to_string() && n >= 3,
        format!("{spans} labels for {n} links"),
    );
    let layout = vjs(
        "(function(){var h=document.getElementById('rm-hints');var cs=getComputedStyle(h);var b=getComputedStyle(document.body);return [cs.width,cs.height,cs.position,cs.pointerEvents,b.opacity,b.filter,b.backgroundColor==getComputedStyle(document.body).backgroundColor].join()})()",
    );
    c.add("hints: no backdrop or tint (zero-size fixed host, page untouched, labels ignore the pointer)", layout.starts_with("0px,0px,fixed,none,1,none"), &layout);
    let near = vjs(
        "(function(){var a=[...document.querySelectorAll('.rm-body')][2].shadowRoot.querySelector('a');var ar=a.getBoundingClientRect();var spans=[...document.querySelectorAll('#rm-hints span')];return spans.some(function(s){var r=s.getBoundingClientRect();return r.left>=ar.left-1&&r.left<=ar.right+1&&r.top>=ar.top-1&&r.top<=ar.bottom+1})})()",
    );
    c.add(
        "hints: a label sits inside its link's box, at the point the link is hit",
        near == "1" || near == "true",
        &near,
    );
    let opens = vjs("[...document.querySelectorAll('details.rm-msg')].map(d=>d.open?1:0).join('')");
    let label_for = |url: &'static str| -> String {
        ui(move || {
            with_state(|s| {
                let h = s.web.hint.as_ref().unwrap();
                h.items
                    .iter()
                    .find(|(_, n)| s.web.slots[h.slot].links[*n].url == url)
                    .map(|(l, _)| l.clone())
                    .unwrap_or_default()
            })
        })
    };
    let want = "https://mail.example.com/a".to_string();
    let lab = Box::leak(label_for("https://mail.example.com/a").into_boxed_str());
    c.add(
        "hints: links inside collapsed messages get no label",
        !lab.is_empty()
            && label_for("https://example.com/release-plan").is_empty()
            && opens.starts_with('0'),
        format!("open={opens} label={lab}"),
    );
    press(lab);
    sleep(100);
    let got = opened();
    let st = ui(|| with_state(|s| (s.mode, s.web.link_status.clone())));
    c.add(
        "hints: a safe label opens the real URL (never rm-link:N) and shows its host",
        got == vec![want.clone()]
            && !want.starts_with("rm-link")
            && st.0 == keymap::Mode::Normal
            && st
                .1
                .as_ref()
                .is_some_and(|l| l.bold == "example.com" && l.before == "mail."),
        format!("{got:?} {st:?}"),
    );
    let gone = vjs("document.querySelectorAll('#rm-hints').length");
    c.add("hints: labels are removed after a pick", gone == "0", &gone);
    // The suspicious link needs a second key.
    clear_opened();
    press("f");
    wait(
        || {
            ui(|| {
                with_state(|s| {
                    s.web
                        .hint
                        .as_ref()
                        .is_some_and(|h| h.phase == crate::webstate::HintPhase::Active)
                })
            })
        },
        4000,
    );
    let evil = Box::leak(label_for("https://evil.example/x").into_boxed_str());
    press(evil);
    sleep(100);
    let (o1, mode, warn) = (
        opened().len(),
        ui(|| with_state(|s| s.mode)),
        ui(|| with_state(|s| s.web.link_status.as_ref().and_then(|l| l.warn.clone()))),
    );
    press("\n");
    sleep(100);
    let o2 = opened();
    c.add(
        "hints: a suspicious link shows its reason and opens only on the second key",
        o1 == 0
            && mode == keymap::Mode::Hint
            && warn.is_some()
            && o2 == vec!["https://evil.example/x".to_string()],
        format!("{warn:?} {o2:?}"),
    );
    press("f");
    wait(|| ui(|| with_state(|s| s.web.hint.is_some())), 3000);
    sleep(150);
    press("\u{1b}");
    sleep(100);
    let (mode, left) = (
        ui(|| with_state(|s| s.mode)),
        vjs("document.querySelectorAll('#rm-hints').length"),
    );
    c.add(
        "hints: Esc cancels and removes the labels",
        mode == keymap::Mode::Normal && left == "0",
        format!("{mode:?} {left}"),
    );
    let refused = !crate::web::open_url("javascript:alert(1)")
        && !crate::web::open_url("file:///etc/hosts")
        && !crate::web::open_url("rm-link:3");
    c.add(
        "hints: the opener refuses schemes other than http, https and mailto",
        refused && opened().len() == 1,
        "",
    );
    let _ = port;
}

fn clear_opened() {
    ui(|| OPENED.with(|o| o.borrow_mut().clear()));
}

fn opened() -> Vec<String> {
    ui(|| OPENED.with(|o| o.borrow().clone()))
}

fn menu_checks(c: &mut Checks) {
    let slot = shown_slot();
    // Where is the first real link of the third message?
    vjs(
        "(function(){[...document.querySelectorAll('.rm-body')][2].shadowRoot.querySelector('a').scrollIntoView({block:'center'});return 1})()",
    );
    sleep(150);
    let rect = vjs(
        "(function(){var a=[...document.querySelectorAll('.rm-body')][2].shadowRoot.querySelector('a');var r=a.getBoundingClientRect();return [r.left+r.width/2,r.top+r.height/2].join()})()",
    );
    let xy: Vec<f64> = rect.split(',').map(num).collect();
    let (tx, rx) = mpsc::channel();
    let (x, y) = (xy[0], xy[1]);
    let links = ui(move || with_state(|s| s.web.slots[slot].links.clone()));
    on_main(move || {
        let p = web::current().unwrap();
        let w = p.web(slot);
        *w.ivars_links() = links;
        let tx = tx.clone();
        let w2 = w.clone();
        w.probe_at(x, y, move || {
            let _ = tx.send(w2.probe_value());
        });
    });
    let probe = rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or(Probe::Unknown);
    c.add(
        "context menu: the link under the pointer resolves to its real URL",
        probe == Probe::Url("https://mail.example.com/a".into()),
        format!("{probe:?}"),
    );
    let real = real_menu_ids();
    let real2 = real.clone();
    let report = ui(move || {
        let p = web::current().unwrap();
        let w = p.web(slot);
        let mtm = MainThreadMarker::new().unwrap();
        // Every identifier WebKit exports, the unexported "Open Link", a separator and an item
        // AppKit adds without any identifier (Services).
        let mut ids = real2.clone();
        ids.push("WKMenuItemIdentifierOpenLink".into());
        let build = |probe: &Probe| {
            let menu = NSMenu::new(mtm);
            for id in &ids {
                let item = NSMenuItem::new(mtm);
                item.setIdentifier(Some(&ns(id)));
                item.setTitle(&ns(id));
                menu.addItem(&item);
            }
            menu.addItem(&NSMenuItem::separatorItem(mtm));
            let services = NSMenuItem::new(mtm);
            services.setTitle(&ns("Services"));
            menu.addItem(&services);
            sanitize_menu(&menu, probe, &w);
            menu
        };
        let names = |m: &NSMenu| {
            m.itemArray()
                .iter()
                .map(|i| i.identifier().map(|x| x.to_string()).unwrap_or_default())
                .collect::<Vec<_>>()
        };
        let menu = build(&probe);
        let kept = names(&menu);
        let unknown = names(&build(&Probe::Unknown));
        let no_link = names(&build(&Probe::NoLink));
        // Copy Link writes the real URL into a private pasteboard.
        let pb = NSPasteboard::pasteboardWithUniqueName();
        p.set_pasteboard(Some(pb.clone()));
        let copy = menu
            .itemArray()
            .iter()
            .find(|i| {
                i.identifier()
                    .is_some_and(|x| x.to_string() == web::view::MENU_COPY_LINK)
            })
            .unwrap();
        // SAFETY: the item's action is `rmCopyLink:` on the web view.
        let _: () = unsafe { msg_send![&*w, rmCopyLink: &*copy] };
        let copied = unsafe { pb.stringForType(NSPasteboardTypeString) }.map(|s| s.to_string());
        // The drag pasteboard WebKit fills holds the token; scrubbing replaces it.
        let drag = NSPasteboard::pasteboardWithUniqueName();
        let fill = |pb: &NSPasteboard| unsafe {
            pb.clearContents();
            pb.setString_forType(&ns("rm-link:0"), NSPasteboardTypeString);
        };
        fill(&drag);
        scrub_pasteboard(&drag, &probe);
        let dragged = unsafe { drag.stringForType(NSPasteboardTypeString) }.map(|s| s.to_string());
        fill(&drag);
        scrub_pasteboard(&drag, &Probe::NoLink);
        let leak = unsafe { drag.stringForType(NSPasteboardTypeString) }.map(|s| s.to_string());
        fill(&drag);
        scrub_pasteboard(&drag, &Probe::Unknown);
        let pending = unsafe { drag.stringForType(NSPasteboardTypeString) }.map(|s| s.to_string());
        p.set_pasteboard(None);
        // The class itself implements the overrides (the superclass's method is a different one).
        // The instance's own class is a KVO subclass (NSKVONotifying_RMWebView); ask for ours.
        let cls = <RmWebView as objc2::ClassType>::class();
        let sup = cls.superclass().unwrap();
        let own = [
            "willOpenMenu:withEvent:",
            "dragImage:at:offset:event:pasteboard:source:slideBack:",
            "beginDraggingSessionWithItems:event:source:",
            "rmCopyLink:",
            "acceptsFirstResponder",
            "becomeFirstResponder",
        ]
        .iter()
        .map(|n| {
            let sel = objc2::runtime::Sel::register(&std::ffi::CString::new(*n).unwrap());
            let ours = cls.instance_method(sel);
            ours.is_some()
                && sup
                    .instance_method(sel)
                    .is_none_or(|m| !std::ptr::eq(ours.unwrap(), m))
        })
        .collect::<Vec<_>>();
        // A menu opened by the keyboard, after the click that found a link, gets no Copy Link:
        // the probe is taken when a menu opens and consumed.
        let ev = objc2_app_kit::NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            objc2_app_kit::NSEventType::KeyDown, NSPoint::new(0.0, 0.0), objc2_app_kit::NSEventModifierFlags(0), 0.0, 0, None, &ns("m"), &ns("m"), false, 46).unwrap();
        let fresh = || {
            let m = NSMenu::new(mtm);
            let item = NSMenuItem::new(mtm);
            item.setIdentifier(Some(&ns(web::view::MENU_COPY_LINK)));
            m.addItem(&item);
            m
        };
        let first = fresh();
        // SAFETY: the view's own override, with a real menu and event.
        let _: () = unsafe { msg_send![&*w, willOpenMenu: &*first, withEvent: &*ev] };
        let second = fresh();
        let _: () = unsafe { msg_send![&*w, willOpenMenu: &*second, withEvent: &*ev] };
        let menus = (
            first.numberOfItems(),
            second.numberOfItems(),
            w.probe_value(),
        );
        (
            kept, unknown, no_link, copied, dragged, leak, pending, own, menus,
        )
    });
    let expected: Vec<String> = real
        .iter()
        .filter(|i| *i == web::view::MENU_COPY_LINK || web::view::MENU_KEEP.contains(&i.as_str()))
        .cloned()
        .collect();
    let kept_ids: Vec<String> = report.0.iter().filter(|i| !i.is_empty()).cloned().collect();
    let must_go = [
        "WKMenuItemIdentifierOpenLink",
        "WKMenuItemIdentifierOpenLinkInNewWindow",
        "WKMenuItemIdentifierDownloadLinkedFile",
        "WKMenuItemIdentifierShareMenu",
        "WKMenuItemIdentifierInspectElement",
        "WKMenuItemIdentifierCopyLinkWithHighlight",
    ];
    c.add(
        "context menu (WebKit's real identifiers): only Copy, Look Up, Search, Speech, Translate and a retargeted Copy Link remain (plus one separator); Open Link, Download, Share, Inspect, the image/frame/media items and an unidentified Services item are gone",
        real.len() >= 20
            && kept_ids == expected
            && must_go.iter().all(|m| !report.0.iter().any(|k| k == m))
            && report.0.iter().filter(|k| k.is_empty()).count() == 1,
        format!("{} real ids; kept {:?}", real.len(), report.0),
    );
    c.add(
        "context menu: Copy Link puts the real URL on the (private) pasteboard, never rm-link:N",
        report.3.as_deref() == Some("https://mail.example.com/a"),
        format!("{:?}", report.3),
    );
    c.add(
        "context menu: with no link under the pointer, or before the page has answered, there is no Copy Link",
        !report.1.iter().any(|n| n.contains("CopyLink")) && !report.2.iter().any(|n| n.contains("CopyLink")),
        format!("{:?} {:?}", report.1, report.2),
    );
    c.add(
        "context menu: the probe is consumed by the menu that used it (a keyboard menu afterwards has no Copy Link)",
        report.8.0 == 1 && report.8.1 == 0 && report.8.2 == Probe::Unknown,
        format!("{:?}", report.8),
    );
    c.add(
        "drag out (logic only: scrub_pasteboard; a real drag cannot run windowless): a link drag carries the real URL; unknown or leaking pasteboards are cleared",
        report.4.as_deref() == Some("https://mail.example.com/a")
            && report.5.is_none()
            && report.6.is_none(),
        format!("{:?} {:?} {:?}", report.4, report.5, report.6),
    );
    c.add(
        "web view class itself implements (not inherits) willOpenMenu, both drag hooks, rmCopyLink and the focus refusals",
        report.7.iter().all(|b| *b),
        format!("{:?}", report.7),
    );
}

/// A new message appends in place (no rebuild, scroll kept); a rebuild restores the reading position
/// and applies the keys pressed while it was pending.
fn append_and_rebuild_checks(c: &mut Checks) {
    back();
    open("multi");
    sleep(200);
    let slot = shown_slot();
    press("zR");
    press("3j");
    sleep(150);
    let y0 = num(&vjs("Math.round(scrollY)"));
    let rev0 = ui(move || with_state(|s| s.web.slots[slot].rev));
    let db = ui(|| with_state(|s| s.db_path.clone().unwrap()));
    let mut w = Store::open(&db).unwrap();
    let mut msgs: Vec<NewMessage> = w
        .get_thread("multi")
        .unwrap()
        .unwrap()
        .messages
        .iter()
        .map(|m| NewMessage {
            id: m.id.clone(),
            thread_id: "multi".into(),
            internal_date: m.internal_date,
            snippet: m.snippet.clone(),
            subject: m.subject.clone(),
            from: m.from.clone(),
            to: m.to.clone(),
            cc: String::new(),
            date_header: String::new(),
            labels: m.labels.clone(),
        })
        .collect();
    let mut extra = msgs.last().unwrap().clone();
    extra.id = "multi-new".into();
    extra.internal_date += 1000;
    extra.snippet = "a brand new reply".into();
    msgs.push(extra);
    w.upsert_thread("multi", None, &msgs).unwrap();
    drop(w);
    ui(|| {
        let fx = with_state(|s| {
            s.apply_event(Event::ThreadsChanged {
                ids: vec!["multi".into()],
                full_reload: false,
            })
        });
        glue(fx);
    });
    let appended = wait(
        || vjs("document.querySelectorAll('details.rm-msg').length") == "4",
        5000,
    );
    sleep(100);
    let y1 = num(&vjs("Math.round(scrollY)"));
    let (rev1, nmsgs) =
        ui(move || with_state(|s| (s.web.slots[slot].rev, s.web.slots[slot].msgs.len())));
    c.add(
        "new message: appended in place (4 messages, same document revision, scroll kept, no rebuild)",
        appended && rev1 == rev0 && nmsgs == 4 && y0 == y1,
        format!("rev {rev0}->{rev1} msgs={nmsgs} scrollY {y0}->{y1}"),
    );
    // Rebuild: the reading position comes back, and keys pressed meanwhile are applied after.
    vjs("rm.scrollTo(300)");
    sleep(100);
    let before = num(&vjs("Math.round(scrollY)"));
    ui(|| {
        let fx = with_state(|s| s.web_rebuild_open());
        glue(fx);
    });
    let pending = ui(|| with_state(|s| s.web_pending()));
    press("jj");
    let back_up = wait(|| ui(|| with_state(|s| s.web_shown())), 8000);
    sleep(300);
    let after = num(&vjs("Math.round(scrollY)"));
    c.add(
        "rebuild: the reading position is restored and the keys pressed while pending are applied after it",
        pending && back_up && (after - (before + 96.0)).abs() <= 2.0,
        format!("pending={pending} scrollY {before} -> {after} (expected {})", before + 96.0),
    );
}

fn replace_checks(c: &mut Checks) {
    back();
    open("multi");
    sleep(150);
    let slot = shown_slot();
    // State: message 2 open and the cursor on message 1 (still pending); scroll somewhere.
    press("zR");
    sleep(100);
    press("5j");
    sleep(100);
    let y0 = num(&vjs("Math.round(scrollY)"));
    let open0 = vjs("[...document.querySelectorAll('details.rm-msg')].map(d=>d.open?1:0).join('')");
    let pending = vjs(
        "document.getElementById('rm-msg-1').querySelector('.rm-body').shadowRoot.textContent.includes('Loading')",
    );
    let links0 = ui(move || with_state(|s| s.web.slots[slot].links.len()));
    // Another process writes the body, then the core's event arrives.
    let db = ui(|| with_state(|s| s.db_path.clone().unwrap()));
    let mut w = Store::open(&db).unwrap();
    w.set_body(
        "multi-1",
        &ParsedMessage {
            text: Some("late".into()),
            html: Some("<p>Late body <a href=\"https://late.example/z\">late link</a></p>".into()),
            attachment_names: vec![],
        },
        b"",
    )
    .unwrap();
    drop(w);
    let (tx, rx) = mpsc::channel();
    ui(move || {
        web::current()
            .unwrap()
            .on_replaced
            .replace(Some(Rc::new(move |slot, r| {
                let _ = tx.send((slot, r));
            })));
        let fx = with_state(|s| s.apply_event(Event::BodyReady("multi-1".into())));
        glue(fx);
    });
    let done = rx.recv_timeout(Duration::from_secs(5));
    sleep(100);
    let y1 = num(&vjs("Math.round(scrollY)"));
    let open1 = vjs("[...document.querySelectorAll('details.rm-msg')].map(d=>d.open?1:0).join('')");
    let text = vjs(
        "document.getElementById('rm-msg-1').querySelector('.rm-body').shadowRoot.textContent.includes('Late body')",
    );
    let outline1 = vjs("document.getElementById('rm-msg-1').style.outline");
    let links1 = ui(move || with_state(|s| s.web.slots[slot].links.len()));
    let token = vjs(
        "document.getElementById('rm-msg-1').querySelector('.rm-body').shadowRoot.querySelector('a').getAttribute('href')",
    );
    let table_ok =
        ui(move || with_state(|s| s.web.slots[slot].links.get(links0).map(|l| l.url.clone())));
    c.add(
        "BodyReady: only that message is replaced (setHTMLUnsafe), shadow body renders",
        pending == "1" && text == "1" && done.is_ok(),
        format!("pending_before={pending} replaced={text}"),
    );
    c.add(
        "BodyReady: other messages keep their open state and the scroll position",
        open0 == open1 && y0 == y1,
        format!("{open0} -> {open1}, scrollY {y0} -> {y1}"),
    );
    c.add(
        "BodyReady: the cursor outline survives the swap",
        !outline1.is_empty() || ui(|| with_state(|s| s.reader.as_ref().unwrap().cursor)) != 1,
        format!("[{outline1}]"),
    );
    c.add(
        "BodyReady: new link tokens continue the table and map to the real URL",
        links1 == links0 + 1
            && token == format!("rm-link:{links0}")
            && table_ok.as_deref() == Some("https://late.example/z"),
        format!("{links0}->{links1} {token} {table_ok:?}"),
    );
    ui(|| {
        web::current().unwrap().on_replaced.replace(None);
    });
}

fn theme_and_crash_checks(c: &mut Checks) {
    let slot = shown_slot();
    let dark = |d: bool| {
        ui(move || web::current().unwrap().set_dark(d));
        sleep(300);
        (
            ui(move || web::current().unwrap().appearance_name(slot)),
            js(slot, "matchMedia('(prefers-color-scheme: dark)').matches"),
            js(slot, "document.documentElement.getAttribute('data-theme')"),
        )
    };
    let d = dark(true);
    let l = dark(false);
    c.add(
        "theme: WKWebView.appearance follows the app (dark, then light) and the page's data-theme",
        d.0.contains("Dark")
            && l.0.contains("Aqua")
            && !l.0.contains("Dark")
            && d.2 == "dark"
            && l.2 == "light",
        format!("{d:?} {l:?}"),
    );
    c.add(
        "theme: prefers-color-scheme inside the page follows the web view's appearance",
        d.1 == "1" || d.1 == "true",
        format!("dark->{} light->{}", d.1, l.1),
    );

    // A page loaded after the appearance changed starts in that theme (the document carries none).
    ui(|| web::current().unwrap().set_dark(true));
    wipe_slots();
    selected_to("multi");
    back();
    press("l");
    wait(|| ui(|| with_state(|s| s.web_shown())), 8000);
    let first_theme = vjs("document.documentElement.getAttribute('data-theme')");
    ui(|| web::current().unwrap().set_dark(false));
    sleep(300);
    c.add(
        "theme: a document that loads while the app is dark is dark from the start, without a rebuild",
        first_theme == "dark",
        &first_theme,
    );
    let slot = shown_slot();

    let pid_of = |slot: usize| {
        ui(move || {
            let w = web::current().unwrap().web(slot);
            // SPI, used only to find the process this test may kill (its own).
            let ok: bool =
                unsafe { msg_send![&*w, respondsToSelector: objc2::sel!(_webProcessIdentifier)] };
            if ok {
                unsafe { msg_send![&*w, _webProcessIdentifier] }
            } else {
                0i32
            }
        })
    };
    let kill = |pid: i32| {
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status();
    };
    // A crash of the hidden (prefetch) view must not touch the reader on screen.
    let hidden = 1 - slot;
    settle_loads();
    let hthread = ui(move || with_state(|s| s.web.slots[hidden].thread.clone()));
    let (vpid, hpid0) = (pid_of(slot), pid_of(hidden));
    c.add(
        "crash: the two views run in separate WebContent processes",
        vpid > 0 && hpid0 > 0 && vpid != hpid0 && hthread.is_some(),
        format!("visible={vpid} hidden={hpid0} thread={hthread:?}"),
    );
    let mut hidden_ok = true;
    let mut detail = vec![];
    for round in 0..2 {
        ui(|| EVENTS.with(|e| e.borrow_mut().clear()));
        kill(pid_of(hidden));
        let terminated = wait(|| EVENTS_len() > 0, 5000);
        sleep(300);
        let (shown, notice, phase, view_hidden, shown_view) = ui(move || {
            with_state(|s| {
                let p = web::current().unwrap();
                (
                    s.web_shown(),
                    s.notice.clone(),
                    s.web.slots[hidden].phase,
                    p.web(hidden).isHidden(),
                    !p.web(slot).isHidden() && p.shown() == Some(slot),
                )
            })
        });
        hidden_ok &= terminated
            && shown
            && notice.is_none()
            && phase == Phase::Empty
            && view_hidden
            && shown_view;
        detail.push(format!(
            "round {round}: terminated={terminated} shown={shown} notice={notice:?} hidden phase={phase:?} visible view up={shown_view}"
        ));
        // The next prefetch asks for it again.
        if let Some(t) = hthread.clone() {
            ui(move || {
                let fx = with_state(|s| s.web_prefetch(&t));
                glue(fx);
            });
            wait(
                || ui(move || with_state(|s| s.web.slots[hidden].phase == Phase::Ready)),
                8000,
            );
        }
    }
    c.add(
        "crash: killing the hidden view's WebContent twice leaves the visible reader up, with no notice; the hidden document is rebuilt on the next prefetch",
        hidden_ok,
        detail.join("; "),
    );

    // WebContent crash of the visible view: reload once, then plain text for that thread.
    let pid = pid_of(slot);
    if pid <= 0 {
        c.add(
            "crash: WebContent process id available",
            false,
            "SPI missing",
        );
        return;
    }
    ui(|| EVENTS.with(|e| e.borrow_mut().clear()));
    kill(pid);
    let terminated = wait(|| EVENTS_len() > 0, 5000);
    let reloaded = wait(|| ui(|| with_state(|s| s.web_shown())), 15_000);
    c.add(
        "crash: killed WebContent is detected and the thread reloads once",
        terminated && reloaded,
        format!("terminated={terminated} reloaded={reloaded}"),
    );
    let rev = ui(move || with_state(|s| s.web.slots[slot].rev));
    let pid2 = ui(move || {
        let w = web::current().unwrap().web(slot);
        let p: i32 = unsafe { msg_send![&*w, _webProcessIdentifier] };
        p
    });
    kill(pid2);
    let fell_back = wait(
        || ui(move || with_state(|s| s.web.slots[slot].phase == Phase::Failed)),
        8000,
    );
    let (shown, reader, notice) =
        ui(|| with_state(|s| (s.web_shown(), s.reader.is_some(), s.notice.clone())));
    c.add(
        "crash: a second crash falls back to the plain-text reader for that thread",
        fell_back && !shown && reader && notice.is_some(),
        format!("rev={rev} notice={notice:?}"),
    );
}

#[allow(non_snake_case)]
fn EVENTS_len() -> usize {
    ui(|| {
        EVENTS.with(|e| {
            e.borrow()
                .iter()
                .filter(|e| matches!(e, WebEvent::Terminated { .. }))
                .count()
        })
    })
}

// ---- measurements (--perf) ----------------------------------------------------------------------

fn median_max(mut v: Vec<f64>) -> (f64, f64) {
    v.sort_by(f64::total_cmp);
    if v.is_empty() {
        return (f64::NAN, f64::NAN);
    }
    (v[v.len() / 2], v[v.len() - 1])
}

thread_local! {
    static PROMOTED: Cell<Option<Instant>> = const { Cell::new(None) };
    static PRESENTED: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// `-[WKWebView _doAfterNextPresentationUpdate:]` (private SPI, measurement only): runs once
/// WebKit's next layer-tree commit for the view has been presented.
fn presentation_probe(slot: usize) -> bool {
    let w = web::current().unwrap().web(slot);
    let sel = objc2::sel!(_doAfterNextPresentationUpdate:);
    // SAFETY: respondsToSelector is checked first; the block takes no arguments.
    unsafe {
        let ok: bool = msg_send![&*w, respondsToSelector: sel];
        if !ok {
            return false;
        }
        let block = RcBlock::new(|| PRESENTED.with(|p| p.set(Some(Instant::now()))));
        let _: () = msg_send![&*w, _doAfterNextPresentationUpdate: &*block];
    }
    true
}

fn open_timed(id: &'static str) -> Option<(f64, Option<f64>)> {
    let t0 = ui(move || {
        with_state(|st| {
            st.selected = Some(id.to_string());
            st.sel_hint = st.index_of(id).unwrap_or(0);
        });
        PRESENTED.with(|p| p.set(None));
        PROMOTED.with(|p| p.set(None));
        web::current()
            .unwrap()
            .on_promote
            .replace(Some(Box::new(|_| {
                PROMOTED.with(|p| p.set(Some(Instant::now())));
                // Registered right after the swap: the next presentation update shows the new page.
                if let Some(i) = web::current().and_then(|p| p.shown()) {
                    presentation_probe(i);
                }
            })));
        let t0 = Instant::now();
        press_key(keymap::Key::char('l'));
        t0
    });
    wait(|| ui(|| with_state(|s| s.web_shown())), 8000).then_some(())?;
    wait(|| ui(|| PRESENTED.with(|p| p.get()).is_some()), 1500);
    let (promoted, presented) = ui(|| (PROMOTED.with(Cell::get), PRESENTED.with(Cell::get)));
    let ms = |t: Instant| t.duration_since(t0).as_secs_f64() * 1000.0;
    Some((ms(promoted?), presented.map(ms)))
}

fn budget_word(v: f64) -> &'static str {
    if v < 16.0 { "within" } else { "OVER" }
}

fn fmt(v: &[f64]) -> String {
    let (m, x) = median_max(v.to_vec());
    format!("n={} median {m:.2} ms, max {x:.2} ms", v.len())
}

fn perf_checks(c: &mut Checks, db: &Path) {
    let ids: Vec<&'static str> = [
        "f01", "f02", "f03", "f04", "f05", "f06", "f07", "f08", "f09", "f10", "f11", "f12",
    ]
    .to_vec();

    // Documents built on the worker thread (database read, cid parse, sanitize, shadow roots).
    let (tx, rx) = mpsc::channel();
    let w = crate::build::Worker::spawn(db.to_path_buf(), false, move |d| {
        let _ = tx.send((Instant::now(), d));
    });
    let mut builds = vec![];
    let mut bytes = 0;
    for (i, id) in ids.iter().enumerate() {
        let t0 = Instant::now();
        w.submit(crate::build::Job::Build {
            path: None,
            slot: 0,
            id: id.to_string(),
            rev: i as u64 + 1,
            fails: vec![],
        });
        if let Ok((t1, crate::build::Done::Built { html, .. })) =
            rx.recv_timeout(Duration::from_secs(10))
        {
            builds.push(t1.duration_since(t0).as_secs_f64() * 1000.0);
            bytes += html.len();
        }
    }
    c.add(
        "perf: document build for the 12 fixtures, off the main thread: max under 100 ms",
        builds.len() == 12 && median_max(builds.clone()).1 < 100.0,
        format!("{} (total {} KB html)", fmt(&builds), bytes / 1024),
    );
    drop(w);

    // Pre-warmed: the thread was prefetched into the hidden slot, the key only swaps views.
    let mut warm = vec![];
    let mut warm_promote = vec![];
    let mut no_probe = 0;
    for &id in &ids {
        back();
        ui(move || {
            let fx = with_state(|s| s.web_prefetch(id));
            glue(fx);
        });
        wait(
            || {
                ui(move || {
                    with_state(|s| {
                        s.web
                            .slots
                            .iter()
                            .any(|x| x.thread.as_deref() == Some(id) && x.phase == Phase::Ready)
                    })
                })
            },
            8000,
        );
        if let Some((p, pr)) = open_timed(id) {
            warm_promote.push(p);
            match pr {
                Some(v) => warm.push(v),
                None => no_probe += 1,
            }
        }
    }
    let (wm, _) = median_max(warm.clone());
    let (pm, px) = median_max(warm_promote.clone());
    c.add(
        "perf: pre-warmed open, key to view swapped (reducer, DB read, setHidden): budget 16 ms for median and for max",
        !warm_promote.is_empty() && px < 16.0,
        format!("{}; median {}, max {}", fmt(&warm_promote), budget_word(pm), budget_word(px)),
    );
    // Windowless, WebKit's presentation callbacks land on display ticks: runs are bimodal (about
    // 10 ms or about 25 ms), so this number is reported against the budget, not asserted.
    // Windowless, WebKit's presentation callbacks land on display ticks: runs are bimodal (about
    // 10 ms or about 25 ms), so this number is only reported against the budget.
    c.report(
        "perf: pre-warmed open, key to presented content (windowless, budget 16 ms)",
        format!(
            "{}; median {}, max {} (16 ms){}",
            fmt(&warm),
            budget_word(wm),
            budget_word(median_max(warm.clone()).1),
            if no_probe > 0 {
                format!(" ({no_probe} without presentation SPI)")
            } else {
                String::new()
            }
        ),
    );

    // Cold: nothing loaded for the thread; the plain reader shows until the document is ready.
    let mut cold = vec![];
    let mut cold_promote = vec![];
    for &id in &ids {
        back();
        ui(|| {
            with_state(|s| {
                for sl in &mut s.web.slots {
                    sl.phase = Phase::Empty;
                    sl.thread = None;
                }
            })
        });
        if let Some((p, pr)) = open_timed(id) {
            cold_promote.push(p);
            if let Some(v) = pr {
                cold.push(v);
            }
        }
    }
    c.add(
        "perf: cold open, key to document shown (worker build + load): all 12 open, max under 100 ms",
        cold_promote.len() == 12 && median_max(cold_promote.clone()).1 < 100.0,
        fmt(&cold_promote),
    );
    c.report("perf: cold open, key to presented content", fmt(&cold));
    ui(|| {
        web::current().unwrap().on_promote.replace(None);
    });

    // BodyReady replacement: event to the swapped message rendered in the page.
    let mut rep = vec![];
    for n in 0..8 {
        let tid = format!("perf{n}");
        let mut w = Store::open(db).unwrap();
        let msg = NewMessage {
            id: format!("{tid}-0"),
            thread_id: tid.clone(),
            internal_date: crate::reduce::now_ms() + 10_000_000 + n,
            snippet: "pending".into(),
            subject: "Perf".into(),
            from: "Ada <ada@example.com>".into(),
            to: "me@example.com".into(),
            cc: String::new(),
            date_header: String::new(),
            labels: vec!["INBOX".into(), "UNREAD".into()],
        };
        w.upsert_thread(&tid, None, &[msg]).unwrap();
        let t2 = tid.clone();
        ui(move || {
            let fx = with_state(|s| {
                s.apply_event(Event::ThreadsChanged {
                    ids: vec![t2],
                    full_reload: false,
                })
            });
            glue(fx);
        });
        back();
        let leaked: &'static str = Box::leak(tid.clone().into_boxed_str());
        if open_timed(leaked).is_none() {
            continue;
        }
        let html =
            std::fs::read_to_string(fixtures_dir().join("01-newsletter.html")).unwrap_or_default();
        w.set_body(
            &format!("{tid}-0"),
            &ParsedMessage {
                text: Some("t".into()),
                html: Some(html),
                attachment_names: vec![],
            },
            b"",
        )
        .unwrap();
        let (tx, rx) = mpsc::channel();
        let t0 = ui(move || {
            web::current()
                .unwrap()
                .on_replaced
                .replace(Some(Rc::new(move |_, _| {
                    let _ = tx.send(Instant::now());
                })));
            let t0 = Instant::now();
            let fx = with_state(|s| s.apply_event(Event::BodyReady(format!("{tid}-0"))));
            glue(fx);
            t0
        });
        if let Ok(t1) = rx.recv_timeout(Duration::from_secs(5)) {
            rep.push(t1.duration_since(t0).as_secs_f64() * 1000.0);
        }
    }
    c.add(
        "perf: BodyReady to the message replaced in the page (worker build + setHTMLUnsafe): max under 100 ms",
        rep.len() >= 6 && median_max(rep.clone()).1 < 100.0,
        fmt(&rep),
    );
}
