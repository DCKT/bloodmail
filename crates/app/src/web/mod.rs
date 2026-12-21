//! The hosted web views: a pool of two `WKWebView`s that Rune hosts (visible plus prefetch), the
//! security policy around them, and the page scripts. Main thread only; `State` never sees a
//! WebKit type. Effects from the reducers arrive through `apply_effect`; what happens in the views
//! (loaded, crashed, links collected) goes back as `WebEvent` through the sink.

pub mod js;
mod rules;
pub mod view;

use std::cell::{Cell, RefCell};
use std::ptr;
use std::rc::{Rc, Weak};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, msg_send};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSPasteboard, NSPasteboardTypeHTML, NSPasteboardTypeString, NSResponder, NSView, NSWindow,
    NSWorkspace,
};
use objc2_foundation::{NSError, NSString, NSURL};
use objc2_web_kit::{
    WKContentRuleList, WKContentWorld, WKNavigation, WKNavigationAction, WKUserContentController,
    WKUserScript, WKUserScriptInjectionTime, WKWebView, WKWebViewConfiguration,
    WKWebpagePreferences, WKWebsiteDataStore,
};
use rune::NativeView;

use crate::build::{self, Done, Job};
use crate::links;
use crate::reduce::Effect;
use crate::state::State;
use crate::webstate::{Built, Replaced, WebEvent};
use view::{NavDelegate, RmWebView};

/// Opaque `CGColorRef` target with the encoding `^{CGColor=}` that Objective-C expects.
#[repr(C)]
struct CGColor {
    _p: [u8; 0],
}

// SAFETY: matches CoreGraphics' opaque struct encoding.
unsafe impl objc2::RefEncode for CGColor {
    const ENCODING_REF: objc2::Encoding =
        objc2::Encoding::Pointer(&objc2::Encoding::Struct("CGColor", &[]));
}

/// The script that restores a saved position, only for the revision it was saved for; the page's own
/// string is parsed and re-serialized, never evaluated.
pub fn restore_call(saved: Option<SavedPosition>, rev: u64) -> Option<String> {
    let (srev, p) = saved?;
    if srev != rev {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(&p).ok()?;
    let i = v.get("i")?.as_u64()?;
    let off = v.get("off")?.as_f64().filter(|o| o.is_finite())?;
    Some(format!("rm.restore({{i:{i},off:{off}}})"))
}

/// `(revision, rm.position() JSON)` of the document it was read from.
type SavedPosition = (u64, String);

/// Rune colours are linear sRGB; AppKit's sRGB constructors want gamma-encoded components.
pub fn srgb_encode(linear: f32) -> f64 {
    let c = f64::from(linear.clamp(0.0, 1.0));
    if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[cfg(test)]
mod tests {
    use super::{restore_call, srgb_encode};

    #[test]
    fn a_saved_position_is_restored_only_into_its_own_revision_and_never_evaluated() {
        let p = r#"{"i":2,"off":14.5}"#.to_string();
        assert_eq!(
            restore_call(Some((7, p.clone())), 7).as_deref(),
            Some("rm.restore({i:2,off:14.5})")
        );
        assert_eq!(restore_call(Some((7, p.clone())), 8), None, "next revision");
        assert_eq!(restore_call(None, 7), None);
        for evil in [
            r#"{"i":2,"off":1};alert(1)"#,
            r#"{"i":"2);x(","off":1}"#,
            r#"{"i":-1,"off":1}"#,
            r#"alert(1)"#,
        ] {
            assert_eq!(restore_call(Some((7, evil.into())), 7), None, "{evil}");
        }
        // Extra keys in valid JSON do not travel.
        let r = restore_call(Some((1, r#"{"i":1,"off":2,"x":"1);y("}"#.into())), 1).unwrap();
        assert_eq!(r, "rm.restore({i:1,off:2})");
    }

    /// The container, the page (`--bg` in the html crate) and Rune's chrome share one background.
    #[test]
    fn container_background_matches_the_page_and_runes_chrome() {
        for (dark, hex) in [(true, [0x12, 0x13, 0x14]), (false, [0xf0, 0xf1, 0xf4])] {
            let bg = rune::tok::theme(dark).bg;
            let got = [bg.r, bg.g, bg.b].map(|c| (srgb_encode(c) * 255.0).round() as i32);
            for (g, h) in got.iter().zip(hex) {
                assert!((g - h).abs() <= 1, "dark={dark} {got:?} vs {hex:?}");
            }
        }
        let doc = html::ThreadDoc::build(&html::ThreadInput::default(), &html::Options::default());
        assert!(doc.html.contains("--bg:#f0f1f4") && doc.html.contains("--bg:#121314"));
    }
}

pub fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

pub type Sink = Rc<dyn Fn(WebEvent)>;
type Opener = Box<dyn Fn(&str)>;
type PromoteHook = Box<dyn Fn(usize)>;
pub type ReplacedHook = Rc<dyn Fn(usize, Result<String, String>)>;

thread_local! {
    static POOL: RefCell<Option<Rc<Pool>>> = const { RefCell::new(None) };
    static HOST: RefCell<Option<NativeView>> = const { RefCell::new(None) };
    static WORKER: RefCell<Option<build::Worker>> = const { RefCell::new(None) };
    static INITIALIZED: Cell<bool> = const { Cell::new(false) };
    /// The appearance `view` last saw; the next presented frame applies it to the web views.
    /// The reader viewport's size as the layout last saw it.
    static WANTED_SIZE: Cell<Option<(f64, f64)>> = const { Cell::new(None) };
    static WANTED_DARK: Cell<Option<bool>> = const { Cell::new(None) };
    static OPENER: RefCell<Opener> = RefCell::new(Box::new(workspace_open));
}

pub fn current() -> Option<Rc<Pool>> {
    POOL.with(|p| p.borrow().clone())
}

pub fn set_current(p: Option<Rc<Pool>>) {
    POOL.with(|c| *c.borrow_mut() = p);
}

/// True once `init` ran: this process hosts web views (never in headless runs).
pub fn initialized() -> bool {
    INITIALIZED.with(Cell::get)
}

/// The one Rune container the pool's views live in.
pub fn host() -> NativeView {
    HOST.with(|h| h.borrow_mut().get_or_insert_with(NativeView::new).clone())
}

pub fn schedule_reclaim() {
    dispatch2::DispatchQueue::main().exec_async(|| {
        if let Some(p) = current() {
            p.reclaim();
        }
    });
}

fn workspace_open(url: &str) {
    if let Some(u) = NSURL::URLWithString(&ns(url)) {
        NSWorkspace::sharedWorkspace().openURL(&u);
    }
}

pub fn set_opener(f: impl Fn(&str) + 'static) {
    OPENER.with(|o| *o.borrow_mut() = Box::new(f));
}

/// Opens a web or mail link in the default handler. Anything else is refused.
pub fn open_url(url: &str) -> bool {
    if !links::openable(url) {
        return false;
    }
    OPENER.with(|o| (o.borrow())(url));
    true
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

/// App script in the app's own content world: works with page JavaScript off.
pub fn eval(
    web: &WKWebView,
    world: &WKContentWorld,
    js: &str,
    done: impl FnOnce(Result<String, String>) + 'static,
) {
    let done = RefCell::new(Some(done));
    let block = RcBlock::new(move |res: *mut AnyObject, err: *mut NSError| {
        if let Some(d) = done.borrow_mut().take() {
            d(describe(res, err));
        }
    });
    // SAFETY: main thread; WebKit copies the block.
    unsafe {
        web.evaluateJavaScript_inFrame_inContentWorld_completionHandler(
            &ns(js),
            None,
            world,
            Some(&block),
        )
    };
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SlotState {
    Loading,
    Ready,
    Failed,
}

struct PSlot {
    web: Retained<RmWebView>,
    _delegate: Retained<NavDelegate>,
    nav: Option<Retained<WKNavigation>>,
    rev: u64,
    state: SlotState,
    /// Fallback when WebKit does not tell which navigation a policy decision is for.
    allow_main: u32,
}

#[derive(Default, Debug, Clone)]
pub struct Stats {
    pub finished: u32,
    pub stale_ignored: u32,
    pub failed: u32,
    pub terminated: u32,
    pub cancelled_navigations: u32,
    pub allowed_navigations: u32,
    pub refused: u32,
    pub reclaims: u32,
    /// The policy used the navigation object WebKit reports for the action.
    pub bound_decisions: u32,
    /// Every navigation policy decision, bound or not.
    pub decisions: u32,
}

pub struct Pool {
    mtm: MainThreadMarker,
    safe: bool,
    slots: RefCell<Vec<PSlot>>,
    shown: Cell<Option<usize>>,
    world: Retained<WKContentWorld>,
    container: RefCell<Option<Retained<NSView>>>,
    sink: Sink,
    pub stats: RefCell<Stats>,
    pasteboard: RefCell<Option<Retained<NSPasteboard>>>,
    /// Called after a slot is shown (measurement and tests).
    pub on_promote: RefCell<Option<PromoteHook>>,
    /// Called when a message replacement finished in the page (measurement and tests).
    pub on_replaced: RefCell<Option<ReplacedHook>>,
    pub dark: Cell<bool>,
    /// Reading positions saved before a rebuild, restored when the new document finishes loading.
    saved: Rc<RefCell<[Option<SavedPosition>; 2]>>,
    /// What `set_dark` last applied.
    applied_dark: Cell<Option<bool>>,
    /// Tests: behave as if WebKit did not report the action's navigation (the allowance path).
    force_unbound: Cell<bool>,
}

fn make_config(
    mtm: MainThreadMarker,
    rules: Option<&WKContentRuleList>,
    store: &WKWebsiteDataStore,
    world: &WKContentWorld,
) -> Retained<WKWebViewConfiguration> {
    // SAFETY: main-thread WebKit setup. Each view gets its own user content controller.
    unsafe {
        let config = WKWebViewConfiguration::new(mtm);
        let prefs = WKWebpagePreferences::new(mtm);
        prefs.setAllowsContentJavaScript(false);
        config.setDefaultWebpagePreferences(Some(&prefs));
        config.setWebsiteDataStore(store);
        let ucc = WKUserContentController::new(mtm);
        if let Some(l) = rules {
            ucc.addContentRuleList(l);
        }
        let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly_inContentWorld(
            mtm.alloc(),
            &ns(js::HELPER),
            WKUserScriptInjectionTime::AtDocumentStart,
            true,
            world,
        );
        ucc.addUserScript(&script);
        config.setUserContentController(&ucc);
        config
    }
}

impl Pool {
    /// `rules` is `None` when the rule list could not be compiled: the pool then reports itself
    /// unsafe and never loads a document.
    pub fn new(
        mtm: MainThreadMarker,
        rules: Option<Retained<WKContentRuleList>>,
        sink: Sink,
        view_size: (f64, f64),
    ) -> Rc<Pool> {
        let safe = rules.is_some();
        // SAFETY: main thread.
        let (store, world) = unsafe {
            (
                WKWebsiteDataStore::nonPersistentDataStore(mtm),
                WKContentWorld::worldWithName(&ns(js::WORLD), mtm),
            )
        };
        let pool = Rc::new_cyclic(|weak: &Weak<Pool>| {
            let slots = (0..2)
                .map(|i| {
                    let config = make_config(mtm, rules.as_deref(), &store, &world);
                    let web =
                        RmWebView::create(mtm, &config, i, weak.clone(), world.clone(), view_size);
                    let delegate = view::new_delegate(mtm, i, weak.clone());
                    // SAFETY: the delegate is kept alive in the slot (WebKit holds it weakly).
                    unsafe {
                        web.setNavigationDelegate(Some(objc2::runtime::ProtocolObject::from_ref(
                            &*delegate,
                        )))
                    };
                    web.setHidden(true);
                    PSlot {
                        web,
                        _delegate: delegate,
                        nav: None,
                        rev: 0,
                        state: SlotState::Loading,
                        allow_main: 0,
                    }
                })
                .collect();
            Pool {
                mtm,
                safe,
                slots: RefCell::new(slots),
                shown: Cell::new(None),
                world: world.clone(),
                container: RefCell::new(None),
                sink,
                stats: RefCell::default(),
                pasteboard: RefCell::new(None),
                on_promote: RefCell::new(None),
                on_replaced: RefCell::new(None),
                dark: Cell::new(false),
                saved: Rc::new(RefCell::new([None, None])),
                applied_dark: Cell::new(None),
                force_unbound: Cell::new(false),
            }
        });
        // A blank load per view warms the WebContent process before the first thread opens.
        if safe {
            for i in 0..2 {
                pool.load_html(i, 0, "<html><body></body></html>".into());
            }
        }
        pool
    }

    pub fn is_safe(&self) -> bool {
        self.safe
    }

    pub fn world(&self) -> Retained<WKContentWorld> {
        self.world.clone()
    }

    pub fn web(&self, slot: usize) -> Retained<RmWebView> {
        self.slots.borrow()[slot].web.clone()
    }

    pub fn slot_state(&self, slot: usize) -> SlotState {
        self.slots.borrow()[slot].state
    }

    pub fn shown(&self) -> Option<usize> {
        self.shown.get()
    }

    pub fn pasteboard(&self) -> Retained<NSPasteboard> {
        self.pasteboard
            .borrow()
            .clone()
            .unwrap_or_else(NSPasteboard::generalPasteboard)
    }

    /// Tests copy into a private pasteboard, never the user's.
    pub fn set_pasteboard(&self, pb: Option<Retained<NSPasteboard>>) {
        *self.pasteboard.borrow_mut() = pb;
    }

    fn load_html(&self, slot: usize, rev: u64, html: String) {
        if !self.safe {
            return;
        }
        let web = {
            let mut slots = self.slots.borrow_mut();
            let s = &mut slots[slot];
            s.rev = rev;
            s.state = SlotState::Loading;
            // One allowance per load the app starts; it never accumulates.
            s.allow_main = 1;
            s.web.clone()
        };
        // SAFETY: main thread; no pool borrow is held while WebKit runs.
        let nav = unsafe { web.loadHTMLString_baseURL(&ns(&html), None) };
        self.slots.borrow_mut()[slot].nav = nav;
    }

    /// Loads a built document: the app's own load, the only navigation the policy allows.
    pub fn load_doc(&self, slot: usize, rev: u64, html: String, links: Vec<html::Link>) {
        *self.slots.borrow()[slot].web.ivars_links() = links;
        self.load_html(slot, rev, html);
    }

    /// Adds links minted by a replaced message to the table the context menu reads.
    pub fn extend_links(&self, slot: usize, tail: &[html::Link]) {
        self.slots.borrow()[slot]
            .web
            .ivars_links()
            .extend_from_slice(tail);
    }

    fn same_nav(&self, slot: usize, nav: Option<&WKNavigation>) -> bool {
        let slots = self.slots.borrow();
        matches!((&slots[slot].nav, nav), (Some(a), Some(b)) if ptr::eq(&**a, b))
    }

    pub(crate) fn finished(&self, slot: usize, nav: Option<&WKNavigation>) {
        if !self.same_nav(slot, nav) {
            self.stats.borrow_mut().stale_ignored += 1;
            return;
        }
        let rev = {
            let mut slots = self.slots.borrow_mut();
            slots[slot].state = SlotState::Ready;
            slots[slot].allow_main = 0;
            slots[slot].rev
        };
        self.stats.borrow_mut().finished += 1;
        // Only the position saved for exactly this revision; parsed and re-serialized, never evaluated
        // as the page produced it.
        let saved = self.saved.borrow_mut()[slot].take();
        if let Some(call) = restore_call(saved, rev) {
            self.eval_ignore(slot, &call);
        }
        if rev != 0 {
            (self.sink)(WebEvent::Loaded { slot, rev });
        }
    }

    pub(crate) fn failed(&self, slot: usize, nav: Option<&WKNavigation>) {
        if !self.same_nav(slot, nav) {
            // The cancelled link or policy-cancelled navigation, not our load.
            self.stats.borrow_mut().cancelled_navigations += 1;
            return;
        }
        let rev = {
            let mut slots = self.slots.borrow_mut();
            slots[slot].state = SlotState::Failed;
            slots[slot].allow_main = 0;
            slots[slot].rev
        };
        self.stats.borrow_mut().failed += 1;
        if rev != 0 {
            (self.sink)(WebEvent::LoadFailed { slot, rev });
        }
    }

    pub(crate) fn terminated(&self, slot: usize) {
        self.stats.borrow_mut().terminated += 1;
        self.slots.borrow_mut()[slot].state = SlotState::Loading;
        (self.sink)(WebEvent::Terminated { slot });
    }

    /// Test control: ignore the navigation object WebKit reports, as if it were absent.
    #[cfg(any(debug_assertions, feature = "tooling"))]
    pub fn force_unbound(&self, on: bool) {
        self.force_unbound.set(on);
    }

    /// Only the load the app started may proceed, identified by the navigation object WebKit
    /// reports for the action. Without it, one pending allowance per `load_html`.
    pub(crate) fn decide(&self, slot: usize, action: &WKNavigationAction) -> bool {
        // `WKNavigationAction` has no public way to tell which `WKNavigation` an action belongs to
        // on macOS (the public `mainFrameNavigation` does not exist, checked on 26.5). The SPI
        // `_mainFrameNavigation` does, so it is the primary binding; both names are probed so a
        // future public one is picked up. `None` when neither exists (or a test forces it).
        let bound: Option<Option<*const AnyObject>> = if self.force_unbound.get() {
            None
        } else {
            ["mainFrameNavigation", "_mainFrameNavigation"]
                .iter()
                .find_map(|name| {
                    let sel = objc2::runtime::Sel::register(&std::ffi::CString::new(*name).ok()?);
                    // SAFETY: `respondsToSelector:` guards the call; the result is only compared.
                    unsafe {
                        let ok: bool = msg_send![action, respondsToSelector: sel];
                        ok.then(|| {
                            let n: Option<Retained<AnyObject>> =
                                msg_send![action, performSelector: sel];
                            n.map(|n| Retained::as_ptr(&n))
                        })
                    }
                })
        };
        // SAFETY: plain getters on a live action object, main thread.
        let blank = unsafe {
            action
                .request()
                .URL()
                .and_then(|u| u.absoluteString())
                .is_some_and(|u| u.to_string() == "about:blank")
        };
        self.stats.borrow_mut().decisions += 1;
        let allow = {
            let mut slots = self.slots.borrow_mut();
            let s = &mut slots[slot];
            match bound {
                Some(nav) => {
                    self.stats.borrow_mut().bound_decisions += 1;
                    let mine = s
                        .nav
                        .as_ref()
                        .map(|n| Retained::as_ptr(n).cast::<AnyObject>());
                    matches!((nav, mine), (Some(a), Some(b)) if ptr::eq(a, b))
                }
                // No navigation object to compare: one allowance per load the app started, and only
                // for the blank URL `loadHTMLString` navigates to.
                None if s.allow_main > 0 && blank => {
                    s.allow_main -= 1;
                    true
                }
                None => false,
            }
        };
        let mut st = self.stats.borrow_mut();
        if allow {
            st.allowed_navigations += 1;
        } else {
            st.cancelled_navigations += 1;
        }
        allow
    }

    pub fn attach(&self, container: Retained<NSView>) {
        for s in self.slots.borrow().iter() {
            container.addSubview(&s.web);
        }
        *self.container.borrow_mut() = Some(container);
        self.paint_background();
    }

    fn size_views(&self, w: f64, h: f64) {
        for i in 0..2 {
            let v = self.web(i);
            let f = v.frame();
            if (f.size.width - w).abs() > 0.5 || (f.size.height - h).abs() > 0.5 {
                v.setFrameSize(objc2_foundation::NSSize::new(w, h));
            }
        }
    }

    /// The container shows through while a document is on its way: the app's background, not the
    /// window's.
    fn paint_background(&self) {
        let Some(c) = self.container.borrow().clone() else {
            return;
        };
        let bg = rune::tok::theme(self.dark.get()).bg;
        let color = objc2_app_kit::NSColor::colorWithSRGBRed_green_blue_alpha(
            srgb_encode(bg.r),
            srgb_encode(bg.g),
            srgb_encode(bg.b),
            1.0,
        );
        // SAFETY: plain layer property on a live view, main thread.
        unsafe {
            c.setWantsLayer(true);
            let layer: Option<Retained<AnyObject>> = msg_send![&*c, layer];
            if let Some(layer) = layer {
                let cg: *const CGColor = msg_send![&*color, CGColor];
                let _: () = msg_send![&*layer, setBackgroundColor: cg];
            }
        }
    }

    pub fn is_attached(&self) -> bool {
        self.container.borrow().is_some()
    }

    /// Shows `slot`, hides the other.
    pub fn promote(&self, slot: usize) {
        for (i, s) in self.slots.borrow().iter().enumerate() {
            s.web.setHidden(i != slot);
        }
        self.shown.set(Some(slot));
        self.eval_ignore(slot, "rm.loadImages()");
        // Hiding the view that held focus would strand keys.
        self.reclaim();
        schedule_reclaim();
        if let Some(cb) = &*self.on_promote.borrow() {
            cb(slot);
        }
    }

    /// Hides one view (its process died); the other keeps what it shows.
    pub fn hide_slot(&self, slot: usize) {
        self.slots.borrow()[slot].web.setHidden(true);
        if self.shown.get() == Some(slot) {
            self.shown.set(None);
        }
        self.reclaim();
        schedule_reclaim();
    }

    pub fn hide_all(&self) {
        for s in self.slots.borrow().iter() {
            s.web.setHidden(true);
        }
        self.shown.set(None);
        self.reclaim();
        schedule_reclaim();
    }

    /// The Rune content view: the nearest ancestor of the container named `RuneView`, else the
    /// window's content view.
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

    /// First responder never leaves Rune's view: reclaim it when it is the window, nil, or inside
    /// the container.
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

    pub fn eval(&self, slot: usize, js: &str, done: impl FnOnce(Result<String, String>) + 'static) {
        let web = self.web(slot);
        eval(&web, &self.world, js, done);
    }

    /// Script in the page's own world (where emails would run if JavaScript were on). Tests use it
    /// to show the helper is not reachable from there.
    pub fn eval_page(
        &self,
        slot: usize,
        js: &str,
        done: impl FnOnce(Result<String, String>) + 'static,
    ) {
        // SAFETY: main thread.
        let world = unsafe { WKContentWorld::pageWorld(self.mtm) };
        eval(&self.web(slot), &world, js, done);
    }

    fn eval_ignore(&self, slot: usize, js: &str) {
        self.eval(slot, js, |_| {});
    }

    /// The app's appearance drives `prefers-color-scheme` inside emails, not the system's. Pages
    /// follow it themselves (see the helper script), so a change needs nothing else.
    pub fn set_dark(&self, dark: bool) {
        self.dark.set(dark);
        self.applied_dark.set(Some(dark));
        // SAFETY: constants are valid appearance names.
        let name = unsafe {
            if dark {
                NSAppearanceNameDarkAqua
            } else {
                NSAppearanceNameAqua
            }
        };
        let appearance = NSAppearance::appearanceNamed(name);
        for i in 0..2 {
            self.web(i).setAppearance(appearance.as_deref());
        }
        self.paint_background();
    }

    pub fn appearance_name(&self, slot: usize) -> String {
        self.web(slot)
            .appearance()
            .map(|a| a.name().to_string())
            .unwrap_or_default()
    }

    pub fn set_expanded(&self, slot: usize, open: &[usize]) {
        let list: Vec<String> = open.iter().map(usize::to_string).collect();
        self.eval_ignore(slot, &format!("rm.setExpanded([{}])", list.join(",")));
    }

    pub fn set_cursor(&self, slot: usize, cursor: Option<usize>) {
        self.eval_ignore(
            slot,
            &format!("rm.setCursor({})", cursor.map_or(-1, |c| c as i64)),
        );
    }

    pub fn scroll_by(&self, slot: usize, dy: f32) {
        self.eval_ignore(slot, &format!("rm.scrollBy({dy})"));
    }

    pub fn scroll_to(&self, slot: usize, y: f32) {
        self.eval_ignore(slot, &format!("rm.scrollTo({y})"));
    }

    pub fn scroll_to_message(&self, slot: usize, index: usize) {
        self.eval_ignore(slot, &format!("rm.scrollToMessage({index})"));
    }

    /// Remembers where the reader is in this slot's document, for the rebuild that follows.
    pub fn save_position(&self, slot: usize, rev: u64) {
        let saved = self.saved.clone();
        saved.borrow_mut()[slot] = None;
        self.eval(slot, "rm.position()", move |r| {
            if let Ok(p) = r {
                saved.borrow_mut()[slot] = Some((rev, p));
            }
        });
    }

    pub fn append_messages(&self, slot: usize, html: &str) {
        let lit = serde_json::to_string(html).unwrap_or_else(|_| "\"\"".into());
        let shown = self.shown.get() == Some(slot);
        self.eval_ignore(slot, &format!("rm.append({lit},{shown})"));
    }

    pub fn replace_message(&self, slot: usize, index: usize, html: &str) {
        let lit = serde_json::to_string(html).unwrap_or_else(|_| "\"\"".into());
        let cb = self.on_replaced.borrow().clone();
        let shown = self.shown.get() == Some(slot);
        self.eval(
            slot,
            &format!("rm.replace({index},{lit},{shown})"),
            move |r| {
                if let Some(cb) = cb {
                    cb(slot, r);
                }
            },
        );
    }

    pub fn hints_collect(&self, slot: usize, rev: u64) {
        let sink = self.sink.clone();
        self.eval(slot, "rm.hintsCollect()", move |r| {
            let tokens: Vec<usize> = r
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default();
            sink(WebEvent::Hints { slot, rev, tokens });
        });
    }

    pub fn hints_show(&self, slot: usize, labels: &[String]) {
        let lit = serde_json::to_string(labels).unwrap_or_else(|_| "[]".into());
        self.eval_ignore(slot, &format!("rm.hintsShow({lit})"));
    }

    pub fn hints_filter(&self, slot: usize, typed: &str) {
        let lit = serde_json::to_string(typed).unwrap_or_else(|_| "\"\"".into());
        self.eval_ignore(slot, &format!("rm.hintsFilter({lit})"));
    }

    pub fn hints_clear(&self, slot: usize) {
        self.eval_ignore(slot, "window.rm&&rm.hintsClear()");
    }

    /// Copies the selection as HTML and text. WebKit's own `copy:` would put the page's `rm-link:N`
    /// tokens into the HTML, so the selection is read from the app world and the tokens are
    /// replaced by canonical URLs from this document's link table (only for web and mail links)
    /// before anything reaches the pasteboard. `done` gets whether anything was written.
    pub fn copy(&self, done: impl FnOnce(bool) + 'static) {
        let Some(i) = self.shown.get() else {
            return done(false);
        };
        let web = self.web(i);
        let pb = self.pasteboard();
        self.eval(i, "rm.selection()", move |r| {
            let sel: Option<(String, String)> = r.ok().and_then(|j| {
                let v: serde_json::Value = serde_json::from_str(&j).ok()?;
                Some((
                    v.get("html")?.as_str()?.to_string(),
                    v.get("text")?.as_str()?.to_string(),
                ))
            });
            let Some((html, text)) = sel.filter(|(_, t)| !t.is_empty()) else {
                return done(false);
            };
            let html = html::sanitize_copy(&html, &web.ivars_links());
            pb.clearContents();
            // SAFETY: constants are valid pasteboard types.
            unsafe {
                if !html.is_empty() {
                    pb.setString_forType(&ns(&html), NSPasteboardTypeHTML);
                }
                pb.setString_forType(&ns(&text), NSPasteboardTypeString);
            }
            done(true);
        });
    }

    /// Opens link `n` after the page confirms it is still the anchor its label sat on.
    pub fn open_verified(&self, slot: usize, n: usize, url: String) {
        let sink = self.sink.clone();
        self.eval(slot, &format!("rm.verify({n})"), move |r| {
            if r.as_deref() == Ok("1") {
                open_url(&url);
            } else {
                sink(WebEvent::LinkRefused);
            }
        });
    }

    /// Select all: a selection that spans the page crosses shadow roots, and WebKit then leaves
    /// the bodies out of `copy:`. Selecting inside one body is a selection in one tree, which
    /// `copy:` handles, so Cmd-A selects the message under the cursor.
    pub fn select_all(&self, message: usize) {
        if let Some(i) = self.shown.get() {
            self.eval_ignore(i, &format!("rm.selectMessage({message})"));
        }
    }

    pub fn main_thread(&self) -> MainThreadMarker {
        self.mtm
    }
}

impl RmWebView {
    pub fn ivars_links(&self) -> std::cell::RefMut<'_, Vec<html::Link>> {
        use objc2::DefinedClass;
        self.ivars().links.borrow_mut()
    }
}

// ---- lifecycle -------------------------------------------------------------------------------

/// Starts the native pool once the rule list is ready. Call on the main thread from `on_ready`.
pub fn init(sink: Sink, remote_images: bool) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    INITIALIZED.with(|i| i.set(true));
    let (rules_id, rules_json) = html::sanitize::reader_rules(remote_images);
    start_pool(mtm, sink, rules_id, rules_json, (400.0, 300.0), |_| {});
}

/// Compiles (or looks up) the rule list, then creates the pool. Without the list the pool is
/// unsafe: it never loads a document and the reader stays plain text.
pub fn start_pool(
    mtm: MainThreadMarker,
    sink: Sink,
    rules_id: String,
    rules_json: String,
    size: (f64, f64),
    then: impl FnOnce(&Rc<Pool>) + 'static,
) {
    rules::load(mtm, rules_id, rules_json, move |list| {
        let pool = Pool::new(mtm, list, sink.clone(), size);
        let safe = pool.is_safe();
        then(&pool);
        set_current(Some(pool));
        if !safe {
            tracing::warn!("content rule list unavailable: the reader stays plain text");
            sink(WebEvent::Enabled(false));
        }
    });
}

/// A pool that is not installed as the current one (tests).
pub fn start_detached_pool(
    mtm: MainThreadMarker,
    sink: Sink,
    rules_id: String,
    rules_json: String,
    then: impl FnOnce(Rc<Pool>) + 'static,
) {
    rules::load(mtm, rules_id, rules_json, move |list| {
        let pool = Pool::new(mtm, list, sink, (400.0, 300.0));
        then(pool);
    });
}

/// Records the app's appearance (cheap, no WebKit): `sync_dark` or `on_frame` applies it.
pub fn note_dark(dark: bool) {
    WANTED_DARK.with(|d| d.set(Some(dark)));
}

/// Records the reader viewport's size (cheap, no WebKit).
pub fn note_size(w: f64, h: f64) {
    WANTED_SIZE.with(|s| s.set(Some((w, h))));
}

/// While the container is not mounted in the viewport Rune leaves the views at whatever size they
/// had; keep them at the reader's, so a prefetched document lays out at its real size.
pub fn sync_size(mounted: bool) {
    let (Some(p), Some((w, h))) = (current(), WANTED_SIZE.with(Cell::get)) else {
        return;
    };
    if !mounted && p.is_attached() {
        p.size_views(w, h);
    }
}

/// Applies the recorded appearance as soon as the app is out of `view` (the next poll), without
/// waiting for the frame to present.
pub fn sync_dark() {
    if let Some(p) = current()
        && let Some(d) = WANTED_DARK.with(Cell::get)
        && p.applied_dark.get() != Some(d)
    {
        p.set_dark(d);
    }
}

/// After a frame presented: applies a changed appearance, and once Rune's container is in the
/// window moves the pool's views in so the reader may use them. The host (`NativeView`) is mounted
/// from the first frame on (see `reader::pane`), so `in_window` turns true here without any
/// reader being open.
pub fn on_frame() {
    use rune::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Some(p) = current() else { return };
    if let Some(d) = WANTED_DARK.with(Cell::get)
        && p.applied_dark.get() != Some(d)
    {
        p.set_dark(d);
    }
    if p.is_attached() || !p.is_safe() {
        return;
    }
    let slot = host();
    if !slot.in_window() {
        return;
    }
    if let Ok(wh) = slot.window_handle()
        && let RawWindowHandle::AppKit(h) = wh.as_raw()
    {
        // SAFETY: Rune hands out its container NSView; main thread only.
        if let Some(v) = unsafe { Retained::retain(h.ns_view.as_ptr().cast::<NSView>()) } {
            p.attach(v);
            (p.sink)(WebEvent::Enabled(true));
        }
    }
}

pub fn submit(job: Job) {
    WORKER.with(|w| {
        if let Some(w) = &*w.borrow() {
            w.submit(job);
        }
    });
}

pub(crate) fn has_worker() -> bool {
    WORKER.with(|worker| worker.borrow().is_some())
}

pub fn set_worker(w: Option<build::Worker>) {
    WORKER.with(|c| *c.borrow_mut() = w);
}

/// A finished job from the worker, on the main thread: install it if it is still wanted.
pub fn finish(s: &mut State, done: Done) -> Vec<Effect> {
    match done {
        Done::Built { built, html } => {
            let Built {
                slot,
                rev,
                ref links,
                ..
            } = built;
            let links = links.clone();
            if s.web_built(built)
                && let Some(p) = current()
            {
                p.load_doc(slot, rev, html, links);
            }
        }
        Done::BuildFailed { slot, rev } => s.web_build_failed(slot, rev),
        Done::Appended { app, html } => {
            if let Some(fx) = s.web_appended(&app)
                && let Some(p) = current()
            {
                p.extend_links(app.slot, &app.tail);
                p.append_messages(app.slot, &html);
                return fx;
            }
        }
        Done::Replaced { rep, index, html } => {
            if s.web_replaced(&rep)
                && let Some(p) = current()
            {
                let Replaced { slot, ref tail, .. } = rep;
                p.extend_links(slot, tail);
                p.replace_message(slot, index, &html);
            }
        }
    }
    vec![]
}

fn index_of(s: &State, id: &str) -> Option<usize> {
    s.reader
        .as_ref()?
        .detail
        .messages
        .iter()
        .position(|m| m.id == id)
}

/// Applies the effects that target the web views. True when `e` was one of them and the plain
/// reader has nothing to do.
pub fn apply_effect(s: &State, e: &Effect) -> bool {
    let Some(p) = current() else {
        return matches!(
            e,
            Effect::LoadThread { .. }
                | Effect::Promote(_)
                | Effect::HideWeb
                | Effect::ClearWeb
                | Effect::HideSlot(_)
                | Effect::SavePosition { .. }
                | Effect::AppendMessages { .. }
                | Effect::OpenLink { .. }
                | Effect::ReplaceMessage { .. }
                | Effect::SetTheme(_)
                | Effect::HintsCollect
                | Effect::HintsShow(_)
                | Effect::HintsFilter(_)
                | Effect::HintsClear
        );
    };
    let shown = s.web_shown_slot();
    // Reader scroll keys pressed while the document is on its way wait for it.
    if s.web_pending()
        && matches!(
            e,
            Effect::ScrollReaderBy(_) | Effect::ScrollReaderTop | Effect::ScrollReaderBottom
        )
    {
        s.web.buffered.borrow_mut().push(e.clone());
        return true;
    }
    match e {
        Effect::LoadThread {
            slot,
            id,
            rev,
            fails,
        } => submit(Job::Build {
            slot: *slot,
            id: id.clone(),
            path: s.mailbox_path(crate::unified::split(id).0).cloned(),
            rev: *rev,
            fails: fails.clone(),
        }),
        Effect::Promote(slot) => p.promote(*slot),
        Effect::HideWeb => p.hide_all(),
        Effect::ClearWeb => {
            p.hide_all();
            *p.saved.borrow_mut() = [None, None];
            for (slot, state) in s.web.slots.iter().enumerate() {
                p.load_doc(
                    slot,
                    state.rev,
                    "<!doctype html><title></title>".into(),
                    vec![],
                );
            }
        }
        Effect::HideSlot(slot) => p.hide_slot(*slot),
        Effect::ReplaceMessage {
            slot,
            rev,
            id,
            index,
            open,
            fail,
        } => submit(Job::Replace {
            slot: *slot,
            rev: *rev,
            id: id.clone(),
            index: *index,
            open: *open,
            fail: fail.clone(),
        }),
        Effect::SetTheme(d) => p.set_dark(*d),
        Effect::SavePosition { slot, rev } => p.save_position(*slot, *rev),
        Effect::AppendMessages {
            slot,
            rev,
            from,
            open,
        } => submit(Job::Append {
            slot: *slot,
            rev: *rev,
            from: *from,
            open: open.clone(),
        }),
        Effect::ReaderExpansion => {
            if let (Some(slot), Some(r)) = (shown, &s.reader) {
                let open: Vec<usize> = r
                    .detail
                    .messages
                    .iter()
                    .enumerate()
                    .filter(|(_, m)| r.expanded.contains(&m.id))
                    .map(|(i, _)| i)
                    .collect();
                p.set_expanded(slot, &open);
                return true;
            }
            return false;
        }
        Effect::PushCursor => {
            if let (Some(slot), Some(r)) = (shown, &s.reader) {
                p.set_cursor(slot, Some(r.cursor));
                return true;
            }
            return false;
        }
        Effect::ScrollReaderBy(dy) => match shown {
            Some(slot) => p.scroll_by(slot, *dy),
            None => return false,
        },
        Effect::ScrollReaderTop => match shown {
            Some(slot) => p.scroll_to(slot, 0.0),
            None => return false,
        },
        Effect::ScrollReaderBottom => match shown {
            Some(slot) => p.scroll_to(slot, -1.0),
            None => return false,
        },
        Effect::ScrollMessage(id) => match (shown, index_of(s, id)) {
            (Some(slot), Some(i)) => p.scroll_to_message(slot, i),
            _ => return false,
        },
        Effect::HintsCollect => {
            if let Some(h) = &s.web.hint {
                p.hints_collect(h.slot, h.rev);
            }
        }
        Effect::HintsShow(labels) => {
            if let Some(h) = &s.web.hint {
                p.hints_show(h.slot, labels);
            }
        }
        Effect::HintsFilter(t) => {
            if let Some(h) = &s.web.hint {
                p.hints_filter(h.slot, t);
            }
        }
        Effect::HintsClear => {
            for i in 0..2 {
                p.hints_clear(i);
            }
        }
        Effect::OpenLink { slot, n, url } => p.open_verified(*slot, *n, url.clone()),
        _ => return false,
    }
    true
}

/// A web view with no content rule list, no CSP help and nothing but the same JavaScript setting:
/// the control that shows the listener test can see a leak. Self-test only; it does not ship.
#[cfg(any(debug_assertions, feature = "tooling"))]
pub fn unprotected_view(mtm: MainThreadMarker, size: (f64, f64)) -> Retained<WKWebView> {
    // SAFETY: main-thread WebKit setup.
    unsafe {
        let store = WKWebsiteDataStore::nonPersistentDataStore(mtm);
        let world = WKContentWorld::worldWithName(&ns(js::WORLD), mtm);
        let config = make_config(mtm, None, &store, &world);
        let frame = objc2_foundation::NSRect::new(
            objc2_foundation::NSPoint::new(0.0, 0.0),
            objc2_foundation::NSSize::new(size.0, size.1),
        );
        WKWebView::initWithFrame_configuration(mtm.alloc(), frame, &config)
    }
}

pub fn set_theme(dark: bool) {
    if let Some(p) = current() {
        p.set_dark(dark);
    }
}
