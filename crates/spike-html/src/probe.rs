//! Security probe: content JS off but app JS on, remote loads blocked (by CSP, by rule list, by both), hostile markup stripped.
//! Remote loads go to a local TCP listener so blocked and failed can be told apart without the network.

use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSBackingStoreType, NSWindow, NSWindowStyleMask};
use objc2_foundation::{NSError, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize};
use objc2_web_kit::{
    WKContentRuleList, WKContentRuleListStore, WKNavigation, WKNavigationDelegate, WKWebView,
    WKWebViewConfiguration, WKWebpagePreferences,
};
use serde_json::{Value, json};

use crate::driver::{ms, on_ui};
use crate::host::{RmWebView, eval, ns};
use crate::{fixtures, sanitize};

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RMLoadDelegate"]
    #[ivars = Cell<u32>]
    pub struct LoadDelegate;

    unsafe impl NSObjectProtocol for LoadDelegate {}

    unsafe impl WKNavigationDelegate for LoadDelegate {
        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _wv: &WKWebView, _nav: Option<&WKNavigation>) {
            self.ivars().set(self.ivars().get() + 1);
        }
    }
);

pub struct Offscreen {
    pub web: Retained<RmWebView>,
    pub delegate: Retained<LoadDelegate>,
    /// Kept alive: the page is only offscreen-rendered while its window exists.
    pub _window: Option<Retained<NSWindow>>,
}

thread_local! {
    static RULES: RefCell<Option<Retained<WKContentRuleList>>> = const { RefCell::new(None) };
    static VIEWS: RefCell<Vec<Offscreen>> = const { RefCell::new(Vec::new()) };
}

pub fn compile_rules() -> bool {
    on_ui(|| {
        let mtm = MainThreadMarker::new().unwrap();
        let block = RcBlock::new(move |l: *mut WKContentRuleList, _e: *mut NSError| {
            // SAFETY: borrowed pointer retained for storage.
            RULES.with(|r| *r.borrow_mut() = unsafe { Retained::retain(l) });
        });
        // SAFETY: main thread.
        unsafe {
            WKContentRuleListStore::defaultStore(mtm)
                .unwrap()
                .compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(
                    Some(&ns("probe-rules")),
                    Some(&ns(sanitize::BLOCK_RULES)),
                    Some(&block),
                );
        }
    });
    for _ in 0..100 {
        if on_ui(|| RULES.with(|r| r.borrow().is_some())) {
            return true;
        }
        ms(50);
    }
    false
}

/// `window`: 0 none, 1 borderless window never shown, 2 borderless window shown off-screen.
pub fn create(js: bool, rules: bool, size: (f64, f64), window: u8) -> usize {
    on_ui(move || {
        let mtm = MainThreadMarker::new().unwrap();
        // SAFETY: main-thread WebKit/AppKit setup.
        let off = unsafe {
            let config = WKWebViewConfiguration::new(mtm);
            let prefs = WKWebpagePreferences::new(mtm);
            prefs.setAllowsContentJavaScript(js);
            config.setDefaultWebpagePreferences(Some(&prefs));
            if rules {
                RULES.with(|r| {
                    config
                        .userContentController()
                        .addContentRuleList(r.borrow().as_ref().unwrap())
                });
            }
            let delegate: Retained<LoadDelegate> = msg_send![
                super(mtm.alloc::<LoadDelegate>().set_ivars(Cell::new(0))),
                init
            ];
            let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(size.0, size.1));
            let web: Retained<RmWebView> = msg_send![super(mtm.alloc::<RmWebView>().set_ivars(Cell::new(1))), initWithFrame: frame, configuration: &*config];
            web.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            let win = (window > 0).then(|| {
                let w = NSWindow::initWithContentRect_styleMask_backing_defer(
                    mtm.alloc(),
                    NSRect::new(
                        NSPoint::new(-20000.0, -20000.0),
                        NSSize::new(size.0, size.1),
                    ),
                    NSWindowStyleMask::Borderless,
                    NSBackingStoreType::Buffered,
                    false,
                );
                w.setContentView(Some(&web));
                if window == 2 {
                    w.orderFrontRegardless();
                }
                w
            });
            Offscreen {
                web,
                delegate,
                _window: win,
            }
        };
        VIEWS.with(|v| {
            v.borrow_mut().push(off);
            v.borrow().len() - 1
        })
    })
}

pub fn load(i: usize, html: String) {
    on_ui(move || {
        VIEWS.with(|v| {
            let v = v.borrow();
            v[i].delegate.ivars().set(0);
            // SAFETY: main thread.
            unsafe { v[i].web.loadHTMLString_baseURL(&ns(&html), None) };
        });
    });
}

pub fn wait_loaded(i: usize) -> bool {
    for _ in 0..200 {
        if on_ui(move || VIEWS.with(|v| v.borrow()[i].delegate.ivars().get()) > 0) {
            return true;
        }
        ms(25);
    }
    false
}

pub fn eval_on(i: usize, js: &'static str) -> String {
    let (tx, rx) = mpsc::channel();
    crate::events::on_main(move || {
        VIEWS.with(|v| {
            let v = v.borrow();
            eval(&v[i].web, js, move |r| {
                let _ = tx.send(r.unwrap_or_else(|e| format!("ERR {e}")));
            });
        });
    });
    rx.recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| "timeout".into())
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
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let _ = s.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    (port, hits)
}

pub fn run() -> Value {
    let mut out = serde_json::Map::new();
    assert!(compile_rules());

    // 1. Content JS off, app JS on.
    let script =
        "<html><body><script>document.title='page-script-ran'</script><p id=p>x</p></body></html>";
    for js_on in [false, true] {
        let i = create(js_on, false, (400.0, 300.0), 1);
        load(i, script.into());
        let ok = wait_loaded(i);
        let title = eval_on(i, "document.title");
        let sum = eval_on(i, "1+1");
        let dom = eval_on(i, "document.getElementById('p').tagName");
        out.insert(
            format!("js_content_{}", if js_on { "on_control" } else { "off" }),
            json!({"loaded": ok, "document.title": title, "app_eval_1+1": sum, "app_eval_dom": dom}),
        );
    }

    // 2. Remote loads against a local listener.
    let (port, hits) = server();
    let fixt = |n: &str| {
        fixtures::raw()
            .into_iter()
            .find(|(k, _)| k.starts_with(n))
            .unwrap()
            .1
            .replace(
                "https://tracker.invalid",
                &format!("http://127.0.0.1:{port}"),
            )
            .replace(
                "https://images.invalid",
                &format!("http://127.0.0.1:{port}"),
            )
            .replace("https://fonts.invalid", &format!("http://127.0.0.1:{port}"))
    };
    let cids = sanitize::load_cids(&fixtures::dir());
    let mut remote = serde_json::Map::new();
    for (csp, rules) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut total = 0;
        for f in ["06", "08"] {
            hits.store(0, Ordering::SeqCst);
            let i = create(false, rules, (600.0, 400.0), 1);
            load(i, sanitize::prepare(&fixt(f), &cids, csp));
            wait_loaded(i);
            ms(1200);
            total += hits.load(Ordering::SeqCst);
        }
        remote.insert(
            format!("csp={csp},rules={rules}"),
            json!({"requests_reaching_server": total}),
        );
    }
    out.insert("remote_requests".into(), Value::Object(remote));

    // 3. Hostile markup in the sanitized output and in the DOM.
    let hostile = fixtures::raw()
        .into_iter()
        .find(|(k, _)| k.starts_with("10"))
        .unwrap()
        .1;
    let clean = sanitize::prepare(&hostile, &cids, true);
    let needles = [
        "<script",
        "<form",
        "<iframe",
        "onerror",
        "onclick",
        "javascript:",
        "<object",
        "<embed",
        "<input",
    ];
    let found: Vec<_> = needles.iter().filter(|n| clean.contains(*n)).collect();
    let i = create(false, true, (600.0, 400.0), 1);
    load(i, clean.clone());
    wait_loaded(i);
    let dom = eval_on(
        i,
        "document.querySelectorAll('script,form,iframe,object,embed,input').length + ' / title=' + document.title + ' / text=' + document.body.innerText.replace(/\\n/g,'|')",
    );
    out.insert("hostile".into(), json!({"needles_left_in_html": format!("{found:?}"), "dom": dom, "csp_in_doc": clean.contains("Content-Security-Policy")}));

    // 4. cid: inlined.
    let cid = fixtures::raw()
        .into_iter()
        .find(|(k, _)| k.starts_with("05"))
        .unwrap()
        .1;
    let i = create(false, true, (600.0, 600.0), 1);
    load(i, sanitize::prepare(&cid, &cids, true));
    wait_loaded(i);
    ms(300);
    let imgs = eval_on(
        i,
        "Array.from(document.images).map(i=>i.complete+':'+i.naturalWidth+'x'+i.naturalHeight).join(',')",
    );
    out.insert(
        "cid_images".into(),
        json!({"complete_w_h": imgs, "mechanism": "data: URL inlining after sanitizing"}),
    );
    Value::Object(out)
}

/// Like `with_view` but for code already on the main thread.
pub fn with_view_main(i: usize, f: impl FnOnce(&WKWebView)) {
    VIEWS.with(|v| f(&v.borrow()[i].web));
}
