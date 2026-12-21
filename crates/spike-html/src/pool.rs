//! Option C core: a pool of WKWebViews that Rune hosts, with keys kept in Rune's view.
//!
//! Single-threaded (`Rc`); callbacks reach the pool through `Weak`, and every borrow is released before calling WebKit.

use std::cell::{Cell, RefCell};
use std::ptr;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSImage, NSResponder, NSStandardKeyBindingResponding, NSView, NSWindow};
use objc2_foundation::{
    NSError, NSNumber, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
};
use objc2_web_kit::{
    WKContentRuleList, WKNavigation, WKNavigationAction, WKNavigationActionPolicy,
    WKNavigationDelegate, WKNavigationType, WKSnapshotConfiguration, WKUserContentController,
    WKWebView, WKWebViewConfiguration, WKWebpagePreferences, WKWebsiteDataStore,
};
use serde_json::json;

use crate::gfx;
use crate::metrics::{log, ms_since};

pub fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

pub struct Doc {
    pub name: String,
    pub html: String,
    pub plain: String,
    pub links: Vec<String>,
}

pub struct WebIvars {
    /// 0: normal WKWebView focus behaviour (control); 2: never first responder, Rune reclaims.
    mode: Cell<u8>,
    pool: RefCell<Weak<Pool>>,
}

define_class!(
    /// A WKWebView that never takes first responder, so Rune's view keeps every key.
    #[unsafe(super(WKWebView))]
    #[thread_kind = MainThreadOnly]
    #[name = "RMWebView"]
    #[ivars = WebIvars]
    pub struct RmWebView;

    impl RmWebView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            self.ivars().mode.get() == 0
        }

        // `makeFirstResponder:` does not consult `acceptsFirstResponder` for this view, so refuse here too and
        // hand focus back to Rune: refusing alone leaves the window as first responder and keys go nowhere.
        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> Bool {
            if self.ivars().mode.get() == 0 {
                // SAFETY: plain super call.
                return unsafe { msg_send![super(self), becomeFirstResponder] };
            }
            if let Some(p) = self.ivars().pool.borrow().upgrade() {
                p.stats.borrow_mut().refused += 1;
            }
            schedule_reclaim();
            Bool::NO
        }
    }
);

pub struct DelIvars {
    slot: usize,
    pool: Weak<Pool>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RMNavDelegate"]
    #[ivars = DelIvars]
    struct NavDelegate;

    unsafe impl NSObjectProtocol for NavDelegate {}

    unsafe impl WKNavigationDelegate for NavDelegate {
        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _wv: &WKWebView, nav: Option<&WKNavigation>) {
            if let Some(p) = self.ivars().pool.upgrade() {
                p.finished(self.ivars().slot, nav);
            }
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn did_fail(&self, _wv: &WKWebView, nav: Option<&WKNavigation>, err: &NSError) {
            if let Some(p) = self.ivars().pool.upgrade() {
                p.failed(
                    self.ivars().slot,
                    nav,
                    &err.localizedDescription().to_string(),
                );
            }
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn did_fail_provisional(&self, _wv: &WKWebView, nav: Option<&WKNavigation>, err: &NSError) {
            if let Some(p) = self.ivars().pool.upgrade() {
                p.failed(
                    self.ivars().slot,
                    nav,
                    &err.localizedDescription().to_string(),
                );
            }
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn terminated(&self, _wv: &WKWebView) {
            if let Some(p) = self.ivars().pool.upgrade() {
                p.terminated(self.ivars().slot);
            }
        }

        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide(
            &self,
            _wv: &WKWebView,
            action: &WKNavigationAction,
            handler: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            // SAFETY: plain getters on a live action object, main thread.
            let (ty, url) = unsafe {
                let u = action
                    .request()
                    .URL()
                    .and_then(|u| u.absoluteString())
                    .map(|s| s.to_string());
                (action.navigationType(), u.unwrap_or_default())
            };
            let allow = match self.ivars().pool.upgrade() {
                Some(p) => p.decide(self.ivars().slot, ty, &url),
                None => false,
            };
            handler.call((if allow {
                WKNavigationActionPolicy::Allow
            } else {
                WKNavigationActionPolicy::Cancel
            },));
        }
    }
);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SlotState {
    Loading,
    Ready,
    Failed,
}

struct Slot {
    web: Retained<RmWebView>,
    _delegate: Retained<NavDelegate>,
    nav: Option<Retained<WKNavigation>>,
    fixture: Option<usize>,
    state: SlotState,
    /// Set by `load`, consumed by the next policy decision: only the load the app started may proceed.
    allow_main: u32,
    load_started: Instant,
    last_used: u64,
}

struct Want {
    fixture: usize,
    t0: Instant,
}

#[derive(Default, Debug, Clone)]
pub struct Stats {
    pub finished: u32,
    pub stale_ignored: u32,
    pub failed: u32,
    pub terminated: u32,
    pub cancelled_navigations: u32,
    pub refused: u32,
    pub reclaims: u32,
}

type ShownFn = Box<dyn Fn(usize, Instant)>;

type SharedSig = Arc<Mutex<Option<gfx::Sig>>>;

/// Screen sampling after an open, on a worker thread: capture the window every ~4 ms for 100 ms, crop to the
/// reader and compare with the snapshot of the same view. Reports the first matching frame, and any blank
/// (flat) frame or stale (other content) frame seen before it.
fn frame_probe(web: &WKWebView, t0: Instant, name: &str, snap: SharedSig) {
    let Some(w) = web.window() else { return };
    let r = web.convertRect_toView(web.bounds(), None);
    let fr = w.frame();
    let (num, fw) = (w.windowNumber() as u32, fr.size.width);
    let crop = (
        r.origin.x,
        fr.size.height - (r.origin.y + r.size.height),
        r.size.width,
        r.size.height,
    );
    let name = name.to_string();
    std::thread::spawn(move || {
        let mut samples: Vec<(f64, gfx::Sig)> = vec![];
        while t0.elapsed().as_millis() < 100 {
            let tick = Instant::now();
            if let Some((px_w, rgba)) = gfx::capture_window(num) {
                let s = px_w as f64 / fw;
                let c = (
                    (crop.0 * s) as usize,
                    (crop.1 * s) as usize,
                    (crop.2 * s) as usize,
                    (crop.3 * s) as usize,
                );
                samples.push((ms_since(t0), gfx::sig(&rgba, px_w, c)));
            }
            let used = tick.elapsed().as_millis() as u64;
            std::thread::sleep(std::time::Duration::from_millis(4u64.saturating_sub(used)));
        }
        // The snapshot completes on the main queue within a few ms; give it time.
        for _ in 0..50 {
            if snap.lock().unwrap().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let snap = snap.lock().unwrap();
        let Some(reference) = snap.as_ref().filter(|s| s.varied) else {
            log(
                json!({"ev": "open_frames", "fixture": name, "samples": samples.len(), "reference": false}),
            );
            return;
        };
        let (mut first, mut blank, mut stale) = (None, 0, 0);
        for (t, s) in &samples {
            if first.is_some() {
                break;
            }
            if gfx::sig_diff(s, reference) <= 12.0 {
                first = Some(*t);
            } else if s.varied {
                stale += 1;
            } else {
                blank += 1;
            }
        }
        log(
            json!({"ev": "open_frames", "fixture": name, "reference": true, "samples": samples.len(), "first_match_ms": first, "blank_frames_before_match": blank, "stale_frames_before_match": stale}),
        );
    });
}

pub struct Pool {
    mtm: MainThreadMarker,
    docs: Vec<Doc>,
    /// False when the rule list is unavailable: plain text only.
    safe: bool,
    slots: RefCell<Vec<Slot>>,
    shown: Cell<Option<usize>>,
    want: RefCell<Option<Want>>,
    tick: Cell<u64>,
    container: RefCell<Option<Retained<NSView>>>,
    pub stats: RefCell<Stats>,
    pub opened_links: RefCell<Vec<String>>,
    pub on_shown: RefCell<Option<ShownFn>>,
    pub first_ready_ms: Cell<Option<f64>>,
    /// Real-window runs only: sample the screen after each open (see `frame_probe`).
    pub frame_poll: Cell<bool>,
    created: Instant,
}

thread_local! {
    static CURRENT: RefCell<Option<Rc<Pool>>> = const { RefCell::new(None) };
}

pub fn set_current(p: Option<Rc<Pool>>) {
    CURRENT.with(|c| *c.borrow_mut() = p);
}

pub fn current() -> Option<Rc<Pool>> {
    CURRENT.with(|c| c.borrow().clone())
}

fn schedule_reclaim() {
    dispatch2::DispatchQueue::main().exec_async(|| {
        if let Some(p) = current() {
            p.reclaim();
        }
    });
}

pub fn make_config(
    mtm: MainThreadMarker,
    rules: Option<&WKContentRuleList>,
    js: bool,
    store: &WKWebsiteDataStore,
) -> Retained<WKWebViewConfiguration> {
    // SAFETY: main-thread WebKit setup. Each view gets its own user content controller.
    unsafe {
        let config = WKWebViewConfiguration::new(mtm);
        let prefs = WKWebpagePreferences::new(mtm);
        prefs.setAllowsContentJavaScript(js);
        config.setDefaultWebpagePreferences(Some(&prefs));
        config.setWebsiteDataStore(store);
        let ucc = WKUserContentController::new(mtm);
        if let Some(l) = rules {
            ucc.addContentRuleList(l);
        }
        config.setUserContentController(&ucc);
        config
    }
}

pub fn make_web(
    mtm: MainThreadMarker,
    config: &WKWebViewConfiguration,
    mode: u8,
    size: (f64, f64),
) -> Retained<RmWebView> {
    let this = mtm.alloc::<RmWebView>().set_ivars(WebIvars {
        mode: Cell::new(mode),
        pool: RefCell::new(Weak::new()),
    });
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(size.0, size.1));
    // SAFETY: designated initializer of the superclass.
    let web: Retained<RmWebView> =
        unsafe { msg_send![super(this), initWithFrame: frame, configuration: config] };
    // Mail never takes drops; a dropped file or link would navigate the view.
    web.unregisterDraggedTypes();
    web
}

pub fn web_pid(web: &WKWebView) -> Option<u32> {
    // SPI, used only for measurement; the selector may be absent.
    // SAFETY: selector checked first.
    unsafe {
        let ok: bool = msg_send![web, respondsToSelector: objc2::sel!(_webProcessIdentifier)];
        if !ok {
            return None;
        }
        let pid: i32 = msg_send![web, _webProcessIdentifier];
        (pid > 0).then_some(pid as u32)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Scroll {
    LineDown,
    LineUp,
    Top,
    Bottom,
}

impl Pool {
    pub fn new(
        mtm: MainThreadMarker,
        docs: Vec<Doc>,
        rules: Option<Retained<WKContentRuleList>>,
        size: usize,
        focus_mode: u8,
        view_size: (f64, f64),
    ) -> Rc<Pool> {
        let size = size.max(2);
        let safe = rules.is_some();
        // SAFETY: main thread.
        let store = unsafe { WKWebsiteDataStore::nonPersistentDataStore(mtm) };
        let pool = Rc::new_cyclic(|weak: &Weak<Pool>| {
            let mut slots = Vec::new();
            for i in 0..size {
                let config = make_config(mtm, rules.as_deref(), false, &store);
                let web = make_web(mtm, &config, focus_mode, view_size);
                *web.ivars().pool.borrow_mut() = weak.clone();
                let del = mtm.alloc::<NavDelegate>().set_ivars(DelIvars {
                    slot: i,
                    pool: weak.clone(),
                });
                // SAFETY: NSObject init.
                let delegate: Retained<NavDelegate> = unsafe { msg_send![super(del), init] };
                // SAFETY: the delegate is kept alive in the slot (WebKit holds it weakly).
                unsafe { web.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
                web.setHidden(true);
                slots.push(Slot {
                    web,
                    _delegate: delegate,
                    nav: None,
                    fixture: None,
                    state: SlotState::Loading,
                    allow_main: 0,
                    load_started: Instant::now(),
                    last_used: 0,
                });
            }
            Pool {
                mtm,
                docs,
                safe,
                slots: RefCell::new(slots),
                shown: Cell::new(None),
                want: RefCell::new(None),
                tick: Cell::new(0),
                container: RefCell::new(None),
                stats: RefCell::default(),
                opened_links: RefCell::default(),
                on_shown: RefCell::new(None),
                first_ready_ms: Cell::new(None),
                frame_poll: Cell::new(false),
                created: Instant::now(),
            }
        });
        // Blank warm-up load per view: the first one includes the WebContent process spawn.
        for i in 0..size {
            pool.load_html(i, None, "<html><body></body></html>".into());
        }
        pool
    }

    pub fn is_safe(&self) -> bool {
        self.safe
    }

    pub fn doc_count(&self) -> usize {
        self.docs.len()
    }

    pub fn all_ready(&self) -> bool {
        self.slots
            .borrow()
            .iter()
            .all(|s| s.state == SlotState::Ready)
    }

    pub fn slot_state(&self, fixture: usize) -> Option<SlotState> {
        self.slots
            .borrow()
            .iter()
            .find(|s| s.fixture == Some(fixture))
            .map(|s| s.state)
    }

    fn load_html(&self, slot: usize, fixture: Option<usize>, html: String) {
        self.tick.set(self.tick.get() + 1);
        let web = {
            let mut slots = self.slots.borrow_mut();
            let s = &mut slots[slot];
            s.fixture = fixture;
            s.state = SlotState::Loading;
            s.allow_main += 1;
            s.load_started = Instant::now();
            s.last_used = self.tick.get();
            s.web.clone()
        };
        // SAFETY: main thread; no pool borrow is held while WebKit runs.
        let nav = unsafe { web.loadHTMLString_baseURL(&ns(&html), None) };
        self.slots.borrow_mut()[slot].nav = nav;
    }

    fn load(&self, slot: usize, fixture: usize) {
        let d = &self.docs[fixture];
        self.load_html(
            slot,
            Some(fixture),
            if self.safe {
                d.html.clone()
            } else {
                d.plain.clone()
            },
        );
    }

    /// Test hook: load raw markup (bypassing the sanitizer) as if it were a message.
    pub fn load_raw_for_test(&self, slot: usize, html: String) {
        self.load_html(slot, Some(0), html);
    }

    pub fn web(&self, slot: usize) -> Retained<RmWebView> {
        self.slots.borrow()[slot].web.clone()
    }

    pub fn slot_of(&self, fixture: usize) -> Option<usize> {
        self.slots
            .borrow()
            .iter()
            .position(|s| s.fixture == Some(fixture))
    }

    fn finished(&self, slot: usize, nav: Option<&WKNavigation>) {
        let (fixture, ms) = {
            let mut slots = self.slots.borrow_mut();
            let s = &mut slots[slot];
            let same = matches!((&s.nav, nav), (Some(a), Some(b)) if ptr::eq(&**a, b));
            if !same {
                self.stats.borrow_mut().stale_ignored += 1;
                return;
            }
            s.state = SlotState::Ready;
            self.stats.borrow_mut().finished += 1;
            (s.fixture, ms_since(s.load_started))
        };
        let Some(fixture) = fixture else {
            if self.first_ready_ms.get().is_none() {
                self.first_ready_ms.set(Some(ms_since(self.created)));
                log(
                    json!({"ev": "first_webview_ready", "ms_since_pool_new": self.first_ready_ms.get(), "load_ms": ms}),
                );
            }
            return;
        };
        log(
            json!({"ev": "load_finished", "slot": slot, "fixture": self.docs[fixture].name, "load_ms": ms}),
        );
        let want = self
            .want
            .borrow()
            .as_ref()
            .filter(|w| w.fixture == fixture)
            .map(|w| w.t0);
        if let Some(t0) = want {
            *self.want.borrow_mut() = None;
            self.show(slot, t0, false);
        }
    }

    fn failed(&self, slot: usize, nav: Option<&WKNavigation>, err: &str) {
        let mut slots = self.slots.borrow_mut();
        let s = &mut slots[slot];
        let same = matches!((&s.nav, nav), (Some(a), Some(b)) if ptr::eq(&**a, b));
        if !same {
            // The cancelled link or policy-cancelled navigation, not our load.
            self.stats.borrow_mut().cancelled_navigations += 1;
            return;
        }
        s.state = SlotState::Failed;
        self.stats.borrow_mut().failed += 1;
        log(json!({"ev": "load_failed", "slot": slot, "err": err}));
    }

    fn terminated(&self, slot: usize) {
        self.stats.borrow_mut().terminated += 1;
        let fixture = {
            let mut slots = self.slots.borrow_mut();
            slots[slot].state = SlotState::Loading;
            slots[slot].fixture
        };
        log(json!({"ev": "web_content_terminated", "slot": slot, "reload": fixture}));
        match fixture {
            Some(f) => self.load(slot, f),
            None => self.load_html(slot, None, "<html><body></body></html>".into()),
        }
    }

    /// The navigation policy: only the load the app just started may proceed; links are tokens looked up here.
    fn decide(&self, slot: usize, ty: WKNavigationType, url: &str) -> bool {
        let mut slots = self.slots.borrow_mut();
        let s = &mut slots[slot];
        if s.allow_main > 0 {
            s.allow_main -= 1;
            return true;
        }
        let fixture = s.fixture;
        drop(slots);
        self.stats.borrow_mut().cancelled_navigations += 1;
        if ty == WKNavigationType::LinkActivated
            && let (Some(n), Some(f)) = (
                url.strip_prefix("rm-link:")
                    .and_then(|n| n.parse::<usize>().ok()),
                fixture,
            )
            && let Some(real) = self.docs[f].links.get(n)
        {
            let l = real.to_ascii_lowercase();
            if l.starts_with("http://") || l.starts_with("https://") || l.starts_with("mailto:") {
                // M1: NSWorkspace::openURL. The spike only records it.
                log(json!({"ev": "link_open", "url": real}));
                self.opened_links.borrow_mut().push(real.clone());
                return false;
            }
        }
        log(
            json!({"ev": "navigation_cancelled", "type": ty.0, "url": url.chars().take(80).collect::<String>()}),
        );
        false
    }

    /// Never load into the visible slot; oldest unused first.
    fn victim(&self, keep: &[usize]) -> Option<usize> {
        let slots = self.slots.borrow();
        (0..slots.len())
            .filter(|i| Some(*i) != self.shown.get())
            .filter(|i| !slots[*i].fixture.is_some_and(|f| keep.contains(&f)))
            .min_by_key(|i| slots[*i].last_used)
    }

    /// Pre-warm: make sure these fixtures are loaded (hidden).
    pub fn prefetch(&self, fixtures: &[usize]) {
        let n = self.slots.borrow().len().saturating_sub(1);
        for &f in fixtures.iter().take(n) {
            if self.slot_of(f).is_some() {
                continue;
            }
            if let Some(v) = self.victim(fixtures) {
                self.load(v, f);
            }
        }
    }

    pub fn open(&self, fixture: usize, t0: Instant) {
        if let Some(slot) = self.slot_of(fixture) {
            self.tick.set(self.tick.get() + 1);
            let ready = {
                let mut slots = self.slots.borrow_mut();
                slots[slot].last_used = self.tick.get();
                slots[slot].state == SlotState::Ready
            };
            if ready {
                self.show(slot, t0, true);
            } else {
                *self.want.borrow_mut() = Some(Want { fixture, t0 });
            }
            return;
        }
        let Some(v) = self.victim(&[fixture]) else {
            return;
        };
        *self.want.borrow_mut() = Some(Want { fixture, t0 });
        self.load(v, fixture);
    }

    fn show(&self, slot: usize, t0: Instant, warm: bool) {
        for (i, s) in self.slots.borrow().iter().enumerate() {
            s.web.setHidden(i != slot);
        }
        self.shown.set(Some(slot));
        // Hiding the view that held focus would strand keys.
        self.reclaim();
        schedule_reclaim();
        let (web, fixture) = {
            let s = &self.slots.borrow()[slot];
            (s.web.clone(), s.fixture.unwrap_or(0))
        };
        let name = self.docs[fixture].name.clone();
        log(
            json!({"ev": "open_shown", "fixture": name, "warm": warm, "key_to_shown_ms": ms_since(t0)}),
        );
        let snap_sig: SharedSig = Arc::default();
        self.paint_probe(&web, t0, &name, snap_sig.clone());
        self.presentation_probe(&web, t0, &name);
        if self.frame_poll.get() {
            frame_probe(&web, t0, &name, snap_sig);
        }
        if let Some(cb) = &*self.on_shown.borrow() {
            cb(fixture, t0);
        }
    }

    /// Key to first painted content: a snapshot only completes once WebKit has rendered the view.
    fn paint_probe(&self, web: &WKWebView, t0: Instant, name: &str, sig_out: SharedSig) {
        let name = name.to_string();
        let b = web.bounds();
        // SAFETY: main thread; the block runs on the main thread.
        unsafe {
            let cfg = WKSnapshotConfiguration::new(self.mtm);
            cfg.setRect(b);
            cfg.setSnapshotWidth(Some(&NSNumber::new_f64(300.0)));
            let block = RcBlock::new(move |img: *mut NSImage, err: *mut NSError| {
                if img.is_null() || !err.is_null() {
                    log(
                        json!({"ev": "open_painted", "fixture": name, "ok": false, "key_to_painted_ms": ms_since(t0)}),
                    );
                    return;
                }
                let (w, h, rgba) = gfx::nsimage_to_rgba(&*img, None);
                let c = gfx::content(&rgba);
                *sig_out.lock().unwrap() = Some(gfx::sig(&rgba, w, (0, 0, w, h)));
                log(
                    json!({"ev": "open_painted", "fixture": name, "ok": w > 0 && h > 0 && !gfx::is_blank(c), "key_to_painted_ms": ms_since(t0), "varied": c.varied, "px": format!("{w}x{h}")}),
                );
            });
            web.takeSnapshotWithConfiguration_completionHandler(Some(&cfg), &block);
        }
    }

    /// `-[WKWebView _doAfterNextPresentationUpdate:]` (private SPI) runs once WebKit's next layer-tree commit
    /// has been presented, which is the closest in-process answer to "the new page is on screen".
    fn presentation_probe(&self, web: &WKWebView, t0: Instant, name: &str) {
        let sel = objc2::sel!(_doAfterNextPresentationUpdate:);
        // SAFETY: respondsToSelector is checked first; the block takes no arguments and runs on the main thread.
        unsafe {
            let ok: bool = msg_send![web, respondsToSelector: sel];
            if !ok {
                log(json!({"ev": "open_presented", "fixture": name, "supported": false}));
                return;
            }
            let name = name.to_string();
            let block = RcBlock::new(move || {
                log(
                    json!({"ev": "open_presented", "fixture": name, "supported": true, "key_to_presentation_ms": ms_since(t0)}),
                );
            });
            let _: () = msg_send![web, _doAfterNextPresentationUpdate: &*block];
        }
    }

    pub fn hide_all(&self) {
        for s in self.slots.borrow().iter() {
            s.web.setHidden(true);
        }
        self.shown.set(None);
        *self.want.borrow_mut() = None;
        self.reclaim();
        schedule_reclaim();
    }

    pub fn shown_web(&self) -> Option<Retained<RmWebView>> {
        self.shown.get().map(|i| self.slots.borrow()[i].web.clone())
    }

    pub fn shown_fixture(&self) -> Option<usize> {
        self.shown
            .get()
            .and_then(|i| self.slots.borrow()[i].fixture)
    }

    pub fn links_of(&self, fixture: usize) -> &[String] {
        &self.docs[fixture].links
    }

    pub fn attach(&self, container: Retained<NSView>) {
        for s in self.slots.borrow().iter() {
            container.addSubview(&s.web);
        }
        *self.container.borrow_mut() = Some(container);
    }

    pub fn is_attached(&self) -> bool {
        self.container.borrow().is_some()
    }

    pub fn web_pids(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self
            .slots
            .borrow()
            .iter()
            .filter_map(|s| web_pid(&s.web))
            .collect();
        v.dedup();
        v
    }

    /// The Rune content view: the nearest ancestor of the container named `RuneView`, else the window's content view.
    fn rune_view(&self) -> Option<Retained<NSView>> {
        let c = self.container.borrow().clone()?;
        // SAFETY: plain getter on a live view.
        let mut v = unsafe { c.superview() };
        while let Some(x) = v {
            if x.class().name().to_bytes() == b"RuneView" {
                return Some(x);
            }
            v = unsafe { x.superview() };
        }
        c.window()?.contentView()
    }

    /// First responder never leaves Rune's view: reclaim it when it is the window, nil, or inside the container.
    pub fn reclaim(&self) {
        let Some(c) = self.container.borrow().clone() else {
            return;
        };
        let Some(w) = c.window() else { return };
        let stray = match w.firstResponder() {
            None => true,
            Some(r) => {
                let rp = ptr::from_ref::<NSResponder>(&r).cast::<u8>();
                let is_window = ptr::eq(rp, ptr::from_ref::<NSWindow>(&w).cast::<u8>());
                // SAFETY: `isKindOfClass:` guards the cast.
                let inside = unsafe {
                    let is_view: bool = msg_send![&*r, isKindOfClass: objc2::class!(NSView)];
                    is_view
                        && (&*ptr::from_ref::<NSResponder>(&r).cast::<NSView>()).isDescendantOf(&c)
                };
                is_window || inside
            }
        };
        if stray && let Some(target) = self.rune_view() {
            w.makeFirstResponder(Some(&target));
            self.stats.borrow_mut().reclaims += 1;
        }
    }

    pub fn first_responder_name(&self) -> String {
        self.container
            .borrow()
            .as_ref()
            .and_then(|c| c.window())
            .and_then(|w| w.firstResponder())
            .map(|r| r.class().name().to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    pub fn container_window(&self) -> Option<Retained<NSWindow>> {
        self.container.borrow().as_ref().and_then(|c| c.window())
    }

    /// Native scroll actions straight to the unfocused view (no JS).
    pub fn scroll(&self, s: Scroll) {
        let Some(web) = self.shown_web() else { return };
        // SAFETY: NSResponder scroll actions with a nil sender.
        unsafe {
            match s {
                Scroll::LineDown => web.scrollLineDown(None),
                Scroll::LineUp => web.scrollLineUp(None),
                Scroll::Top => web.scrollToBeginningOfDocument(None),
                Scroll::Bottom => web.scrollToEndOfDocument(None),
            }
        }
    }

    pub fn copy(&self) {
        if let Some(web) = self.shown_web() {
            // SAFETY: public `copy:` action; the responder chain would not reach an unfocused view.
            let _: () = unsafe { msg_send![&*web, copy: ptr::null::<AnyObject>()] };
        }
    }

    pub fn select_all(&self) {
        if let Some(web) = self.shown_web() {
            // SAFETY: public `selectAll:` action.
            let _: () = unsafe { msg_send![&*web, selectAll: ptr::null::<AnyObject>()] };
        }
    }

    pub fn eval_shown(&self, js: &str, done: impl Fn(Result<String, String>) + 'static) {
        if let Some(web) = self.shown_web() {
            eval(&web, js, done);
        }
    }
}

fn describe(res: *mut AnyObject, err: *mut NSError) -> Result<String, String> {
    // SAFETY: pointers come from WebKit's completion handler and are valid for the call.
    unsafe {
        if !err.is_null() {
            let d: Retained<NSString> = msg_send![&*err, localizedDescription];
            Err(d.to_string())
        } else if res.is_null() {
            Ok(String::new())
        } else {
            let d: Retained<NSString> = msg_send![&*res, description];
            Ok(d.to_string())
        }
    }
}

/// App-injected JS in the page world; works with content JS disabled.
pub fn eval(web: &WKWebView, js: &str, done: impl Fn(Result<String, String>) + 'static) {
    let block =
        RcBlock::new(move |res: *mut AnyObject, err: *mut NSError| done(describe(res, err)));
    // SAFETY: main thread; WebKit copies the block.
    unsafe { web.evaluateJavaScript_completionHandler(&ns(js), Some(&block)) };
}
