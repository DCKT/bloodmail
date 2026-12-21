//! Offscreen WKWebViews for the windowless checks and option A. Callers run on a worker thread; every call hops to the main thread.

use std::cell::{Cell, RefCell};
use std::sync::mpsc;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSBackingStoreType, NSWindow, NSWindowStyleMask};
use objc2_foundation::{NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize};
use objc2_web_kit::{
    WKContentRuleList, WKNavigation, WKNavigationDelegate, WKWebView, WKWebsiteDataStore,
};

use crate::driver::{ms, on_ui};
use crate::pool::{RmWebView, eval, make_config, make_web, ns};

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

pub struct Off {
    pub web: Retained<RmWebView>,
    delegate: Retained<LoadDelegate>,
    pub window: Option<Retained<NSWindow>>,
}

thread_local! {
    pub static RULES: RefCell<Option<Retained<WKContentRuleList>>> = const { RefCell::new(None) };
    static VIEWS: RefCell<Vec<Option<Off>>> = const { RefCell::new(Vec::new()) };
}

/// Loads (or compiles) the rule list on the main thread and waits; false when unavailable.
pub fn load_rules(id: &'static str, json: &'static str) -> bool {
    RULES.with(|r| *r.borrow_mut() = None);
    let (tx, rx) = mpsc::channel();
    crate::events::on_main(move || {
        let mtm = MainThreadMarker::new().unwrap();
        crate::rules::load(mtm, id, json, move |l| {
            let ok = l.is_some();
            RULES.with(|r| *r.borrow_mut() = l);
            let _ = tx.send(ok);
        });
    });
    rx.recv_timeout(Duration::from_secs(15)).unwrap_or(false)
}

/// `window`: 0 none, 1 borderless window never shown, 2 borderless window ordered front far off-screen.
pub fn create(js: bool, rules: bool, size: (f64, f64), window: u8) -> usize {
    on_ui(move || {
        let mtm = MainThreadMarker::new().unwrap();
        // SAFETY: main-thread WebKit/AppKit setup.
        let off = unsafe {
            let store = WKWebsiteDataStore::nonPersistentDataStore(mtm);
            let list = RULES.with(|r| r.borrow().clone()).filter(|_| rules);
            let config = make_config(mtm, list.as_deref(), js, &store);
            let delegate: Retained<LoadDelegate> = msg_send![
                super(mtm.alloc::<LoadDelegate>().set_ivars(Cell::new(0))),
                init
            ];
            let web = make_web(mtm, &config, 2, size);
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
                w.setReleasedWhenClosed(false);
                w.setContentView(Some(&web));
                if window == 2 {
                    w.orderFrontRegardless();
                }
                w
            });
            Off {
                web,
                delegate,
                window: win,
            }
        };
        VIEWS.with(|v| {
            let mut v = v.borrow_mut();
            v.push(Some(off));
            v.len() - 1
        })
    })
}

/// Drops the view (and its WebContent process) and window.
pub fn free(i: usize) {
    on_ui(move || {
        VIEWS.with(|v| {
            if let Some(Some(o)) = v.borrow_mut().get_mut(i).map(Option::take) {
                if let Some(w) = &o.window {
                    w.close();
                }
                drop(o);
            }
        });
    });
}

pub fn with_main<R>(i: usize, f: impl FnOnce(&Off) -> R) -> R {
    VIEWS.with(|v| f(v.borrow()[i].as_ref().expect("view alive")))
}

pub fn load(i: usize, html: String) {
    on_ui(move || {
        with_main(i, |o| {
            o.delegate.ivars().set(0);
            // SAFETY: main thread.
            unsafe { o.web.loadHTMLString_baseURL(&ns(&html), None) };
        });
    });
}

pub fn wait_loaded(i: usize) -> bool {
    for _ in 0..400 {
        if on_ui(move || with_main(i, |o| o.delegate.ivars().get()) > 0) {
            return true;
        }
        ms(25);
    }
    false
}

pub fn eval_on(i: usize, js: &'static str) -> String {
    eval_str(i, js.to_string())
}

pub fn eval_str(i: usize, js: String) -> String {
    let (tx, rx) = mpsc::channel();
    crate::events::on_main(move || {
        with_main(i, |o| {
            eval(&o.web, &js, move |r| {
                let _ = tx.send(r.unwrap_or_else(|e| format!("ERR {e}")));
            });
        });
    });
    rx.recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| "timeout".into())
}
