//! The WKWebView subclass and the navigation delegate. Everything that decides what a click, a
//! context menu or a drag may do lives here.

use std::cell::{Cell, RefCell};
use std::ptr;
use std::rc::Weak;

use objc2::Message;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::NSUserInterfaceItemIdentification;
use objc2_app_kit::{
    NSDraggingItem, NSDraggingSession, NSDraggingSource, NSEvent, NSImage, NSMenu, NSPasteboard,
    NSPasteboardTypeString, NSPasteboardTypeURL,
};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol, NSPoint, NSSize, NSString};
use objc2_web_kit::{
    WKContentWorld, WKNavigation, WKNavigationAction, WKNavigationActionPolicy,
    WKNavigationDelegate, WKWebView,
};

use super::{Pool, ns};
use crate::links;

/// What is under the pointer, as far as the page has told us.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probe {
    /// The page has not answered yet: nothing link-shaped may leave the app.
    Unknown,
    NoLink,
    /// The real, canonical URL of the link.
    Url(String),
}

pub struct WebIvars {
    pub slot: Cell<usize>,
    pub pool: RefCell<Weak<Pool>>,
    pub probe: RefCell<Probe>,
    pub links: RefCell<Vec<html::Link>>,
    pub world: RefCell<Option<Retained<WKContentWorld>>>,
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
            false
        }

        // `makeFirstResponder:` does not consult `acceptsFirstResponder` for this view, so refuse
        // here too and hand focus back to Rune: refusing alone leaves the window as first responder.
        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> Bool {
            if let Some(p) = self.ivars().pool.borrow().upgrade() {
                p.stats.borrow_mut().refused += 1;
            }
            super::schedule_reclaim();
            Bool::NO
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.start_probe(event);
            // SAFETY: plain super call.
            let _: () = unsafe { msg_send![super(self), mouseDown: event] };
            super::schedule_reclaim();
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            self.start_probe(event);
            // SAFETY: plain super call.
            let _: () = unsafe { msg_send![super(self), rightMouseDown: event] };
            super::schedule_reclaim();
        }

        #[unsafe(method(willOpenMenu:withEvent:))]
        fn will_open_menu(&self, menu: &NSMenu, event: &NSEvent) {
            // SAFETY: plain super call.
            let _: () = unsafe { msg_send![super(self), willOpenMenu: menu, withEvent: event] };
            // Taken here, once: a menu opened later by the keyboard must not reuse the link that
            // an earlier click found.
            let probe = self.ivars().probe.replace(Probe::Unknown);
            sanitize_menu(menu, &probe, self);
        }

        /// "Copy" from the menu: WebKit's own copy would put page tokens on the pasteboard.
        #[unsafe(method(rmCopy:))]
        fn copy_selection(&self, _sender: Option<&AnyObject>) {
            if let Some(p) = self.ivars().pool.borrow().upgrade() {
                p.copy(|_| {});
            }
        }

        /// "Copy Link" from the menu: the real URL, after the same scheme check as opening.
        #[unsafe(method(rmCopyLink:))]
        fn copy_link(&self, sender: &AnyObject) {
            // SAFETY: `representedObject` is an NSString set by `sanitize_menu`.
            let url: Option<Retained<NSString>> = unsafe { msg_send![sender, representedObject] };
            if let Some(u) = url {
                let u = u.to_string();
                if links::openable(&u)
                    && let Some(p) = self.ivars().pool.borrow().upgrade()
                {
                    write_url(&p.pasteboard(), &u);
                }
            }
        }

        // WebKit starts link drags with a pasteboard already filled with the page's URL, which is
        // `rm-link:N` here. Rewrite it before the drag session starts.
        #[unsafe(method(dragImage:at:offset:event:pasteboard:source:slideBack:))]
        fn drag_image(
            &self,
            image: &NSImage,
            at: NSPoint,
            offset: NSSize,
            event: &NSEvent,
            pasteboard: &NSPasteboard,
            source: &AnyObject,
            slide: Bool,
        ) {
            scrub_pasteboard(pasteboard, &self.ivars().probe.borrow());
            // SAFETY: plain super call with the same arguments.
            let _: () = unsafe {
                msg_send![super(self), dragImage: image, at: at, offset: offset, event: event,
                    pasteboard: pasteboard, source: source, slideBack: slide]
            };
        }

        #[unsafe(method_id(beginDraggingSessionWithItems:event:source:))]
        fn begin_dragging(
            &self,
            items: &NSArray<NSDraggingItem>,
            event: &NSEvent,
            source: &ProtocolObject<dyn NSDraggingSource>,
        ) -> Retained<NSDraggingSession> {
            let probe = self.ivars().probe.borrow().clone();
            let items = match &probe {
                Probe::NoLink => items.retain(),
                other => {
                    let url = match other {
                        Probe::Url(u) if links::openable(u) => u.clone(),
                        _ => String::new(),
                    };
                    replace_items(items, &url)
                }
            };
            // SAFETY: plain super call.
            unsafe {
                msg_send![super(self), beginDraggingSessionWithItems: &*items, event: event, source: source]
            }
        }
    }
);

impl RmWebView {
    pub fn create(
        mtm: MainThreadMarker,
        config: &objc2_web_kit::WKWebViewConfiguration,
        slot: usize,
        pool: Weak<Pool>,
        world: Retained<WKContentWorld>,
        size: (f64, f64),
    ) -> Retained<RmWebView> {
        let this = mtm.alloc::<RmWebView>().set_ivars(WebIvars {
            slot: Cell::new(slot),
            pool: RefCell::new(pool),
            probe: RefCell::new(Probe::NoLink),
            links: RefCell::new(Vec::new()),
            world: RefCell::new(Some(world)),
        });
        let frame =
            objc2_foundation::NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(size.0, size.1));
        // SAFETY: designated initializer of the superclass.
        let web: Retained<RmWebView> =
            unsafe { msg_send![super(this), initWithFrame: frame, configuration: config] };
        // Mail never takes drops; a dropped file or link would navigate the view.
        web.unregisterDraggedTypes();
        // The preview would load the link's real target in a popover.
        // SAFETY: plain setter, main thread.
        unsafe { web.setAllowsLinkPreview(false) };
        web
    }

    /// Asks the page which link, if any, is at `(x, y)` in viewport coordinates and records the
    /// answer. Until it arrives the probe is `Unknown`.
    pub fn probe_at(&self, x: f64, y: f64, done: impl Fn() + 'static) {
        *self.ivars().probe.borrow_mut() = Probe::Unknown;
        let Some(world) = self.ivars().world.borrow().clone() else {
            return;
        };
        let me: Retained<RmWebView> = self.retain();
        super::eval(&me.clone(), &world, &format!("rm.hit({x},{y})"), move |r| {
            let probe = match r {
                Ok(h) if !h.is_empty() => match h
                    .strip_prefix("rm-link:")
                    .and_then(|n| n.parse::<usize>().ok())
                    .and_then(|n| me.ivars().links.borrow().get(n).cloned())
                {
                    Some(l) if links::openable(&l.url) => Probe::Url(l.url),
                    // A link we cannot open is still a link: nothing may be copied or dragged.
                    Some(_) | None => Probe::Unknown,
                },
                Ok(_) => Probe::NoLink,
                Err(_) => Probe::Unknown,
            };
            *me.ivars().probe.borrow_mut() = probe;
            done();
        });
    }

    pub fn probe_value(&self) -> Probe {
        self.ivars().probe.borrow().clone()
    }

    fn start_probe(&self, event: &NSEvent) {
        let p = self.convertPoint_fromView(event.locationInWindow(), None);
        let y = if self.isFlipped() {
            p.y
        } else {
            self.bounds().size.height - p.y
        };
        self.probe_at(p.x, y, || {});
    }
}

fn write_url(pb: &NSPasteboard, url: &str) {
    pb.clearContents();
    // SAFETY: constants are valid pasteboard types.
    unsafe {
        pb.setString_forType(&ns(url), NSPasteboardTypeString);
        pb.setString_forType(&ns(url), NSPasteboardTypeURL);
    }
}

/// Identifiers (the strings WebKit puts on its menu items) that may stay on a page's menu. Anything
/// else is removed, whether WebKit or AppKit named it or not (on macOS 26.5 AppKit-added items carry
/// their selector name): the link, image, frame, media and download items would use the page's
/// `rm-link:N` tokens or load things, and "Share" would share the token. Only separators stay.
/// Services is gone with the rest, as the one deliberate loss.
pub const MENU_KEEP: [&str; 5] = [
    "WKMenuItemIdentifierCopy",
    "WKMenuItemIdentifierLookUp",
    "WKMenuItemIdentifierSearchWeb",
    "WKMenuItemIdentifierSpeechMenu",
    "WKMenuItemIdentifierTranslate",
];

/// "Copy Link" is the one link item that stays, retargeted to the real URL, and only when the page
/// has told us the URL under the pointer.
pub const MENU_COPY_LINK: &str = "WKMenuItemIdentifierCopyLink";

pub fn sanitize_menu(menu: &NSMenu, probe: &Probe, target: &RmWebView) {
    let items = menu.itemArray();
    for item in items.iter() {
        let id = item.identifier().map(|i| i.to_string()).unwrap_or_default();
        if id == MENU_COPY_LINK {
            match probe {
                Probe::Url(u) if links::openable(u) => {
                    // SAFETY: target outlives the menu; the represented object is an NSString.
                    unsafe {
                        item.setTarget(Some(target));
                        item.setAction(Some(objc2::sel!(rmCopyLink:)));
                        item.setRepresentedObject(Some(&ns(u)));
                    }
                }
                _ => menu.removeItem(&item),
            }
        } else if id == "WKMenuItemIdentifierCopy" {
            // SAFETY: target outlives the menu.
            unsafe {
                item.setTarget(Some(target));
                item.setAction(Some(objc2::sel!(rmCopy:)));
            }
        } else if !MENU_KEEP.contains(&id.as_str()) && !item.isSeparatorItem() {
            // Fail closed: whatever WebKit or AppKit did not name as one of the kept items goes, an
            // unidentified item (Services among them) included.
            menu.removeItem(&item);
        }
    }
}

/// Fixes a drag pasteboard: the real URL for a link, nothing while the page has not answered, and
/// no `rm-link:` text for anything else.
pub fn scrub_pasteboard(pb: &NSPasteboard, probe: &Probe) {
    match probe {
        Probe::Url(u) if links::openable(u) => write_url(pb, u),
        Probe::Url(_) | Probe::Unknown => {
            pb.clearContents();
        }
        Probe::NoLink => {
            let leak = pb.types().is_some_and(|ts| {
                ts.iter().any(|t| {
                    pb.stringForType(&t)
                        .is_some_and(|s| s.to_string().contains("rm-link:"))
                })
            });
            if leak {
                pb.clearContents();
            }
        }
    }
}

fn replace_items(items: &NSArray<NSDraggingItem>, url: &str) -> Retained<NSArray<NSDraggingItem>> {
    let mtm = MainThreadMarker::new().expect("drag starts on the main thread");
    let writer = ns(url);
    // SAFETY: NSString is an NSPasteboardWriting; the new item replaces the original ones.
    unsafe {
        let item = NSDraggingItem::initWithPasteboardWriter(
            mtm.alloc(),
            ProtocolObject::from_ref(&*writer),
        );
        if let Some(first) = items.firstObject() {
            let _: () = msg_send![&*item, setDraggingFrame: first.draggingFrame(), contents: ptr::null::<AnyObject>()];
        }
        NSArray::from_retained_slice(&[item])
    }
}

pub struct DelIvars {
    pub slot: usize,
    pub pool: Weak<Pool>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RMNavDelegate"]
    #[ivars = DelIvars]
    pub struct NavDelegate;

    unsafe impl NSObjectProtocol for NavDelegate {}

    unsafe impl WKNavigationDelegate for NavDelegate {
        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _wv: &WKWebView, nav: Option<&WKNavigation>) {
            if let Some(p) = self.ivars().pool.upgrade() {
                p.finished(self.ivars().slot, nav);
            }
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn did_fail(&self, _wv: &WKWebView, nav: Option<&WKNavigation>, _err: &NSError) {
            if let Some(p) = self.ivars().pool.upgrade() {
                p.failed(self.ivars().slot, nav);
            }
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn did_fail_provisional(
            &self,
            _wv: &WKWebView,
            nav: Option<&WKNavigation>,
            _err: &NSError,
        ) {
            if let Some(p) = self.ivars().pool.upgrade() {
                p.failed(self.ivars().slot, nav);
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
            let allow = match self.ivars().pool.upgrade() {
                Some(p) => p.decide(self.ivars().slot, action),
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

pub fn new_delegate(mtm: MainThreadMarker, slot: usize, pool: Weak<Pool>) -> Retained<NavDelegate> {
    let del = mtm
        .alloc::<NavDelegate>()
        .set_ivars(DelIvars { slot, pool });
    // SAFETY: NSObject init.
    unsafe { msg_send![super(del), init] }
}
