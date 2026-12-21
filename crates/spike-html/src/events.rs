//! Synthetic AppKit events, posted through `NSApplication::sendEvent` on the main queue.
//! That is the path real input takes (local monitors, key equivalents, then the window's hit test and responder chain),
//! so Cmd-C / Cmd-A reach the same gates as in the app.

use std::sync::atomic::{AtomicBool, Ordering};

use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSApplication, NSEvent, NSEventModifierFlags, NSEventType, NSWindow};
use objc2_foundation::NSPoint;

use crate::pool::{self, ns};

/// Windowless selftest only: there is no key window to receive `NSApplication` events, so go straight to the window.
pub static DIRECT_TO_WINDOW: AtomicBool = AtomicBool::new(false);

fn dispatch(app: &NSApplication, w: &NSWindow, ev: &NSEvent) {
    if DIRECT_TO_WINDOW.load(Ordering::SeqCst) {
        w.sendEvent(ev);
    } else {
        app.sendEvent(ev);
    }
}

pub fn on_main(f: impl FnOnce() + Send + 'static) {
    DispatchQueue::main().exec_async(f);
}

fn app() -> Option<Retained<NSApplication>> {
    MainThreadMarker::new().map(NSApplication::sharedApplication)
}

fn window() -> Option<Retained<NSWindow>> {
    pool::current().and_then(|p| p.container_window())
}

#[derive(Clone, Copy)]
pub struct Key {
    pub chars: &'static str,
    pub base: &'static str,
    pub code: u16,
    pub flags: NSEventModifierFlags,
}

pub const fn k(text: &'static str, code: u16) -> Key {
    Key {
        chars: text,
        base: text,
        code,
        flags: NSEventModifierFlags(0),
    }
}

pub const fn modded(
    chars: &'static str,
    base: &'static str,
    code: u16,
    f: NSEventModifierFlags,
) -> Key {
    Key {
        chars,
        base,
        code,
        flags: f,
    }
}

pub fn post_key(key: Key) {
    on_main(move || {
        let (Some(w), Some(app)) = (window(), app()) else {
            return;
        };
        for ty in [NSEventType::KeyDown, NSEventType::KeyUp] {
            let ev = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                ty,
                NSPoint::new(0.0, 0.0),
                key.flags,
                0.0,
                w.windowNumber(),
                None,
                &ns(key.chars),
                &ns(key.base),
                false,
                key.code,
            );
            if let Some(ev) = ev {
                dispatch(&app, &w, &ev);
            }
        }
    });
}

/// Click at `(x, y)` in window points, origin top-left. `count` 2 selects a word in a web page.
pub fn post_click(x: f64, y: f64, count: isize) {
    on_main(move || {
        let (Some(w), Some(app)) = (window(), app()) else {
            return;
        };
        let h = w.contentView().map_or(640.0, |v| v.frame().size.height);
        let loc = NSPoint::new(x, h - y);
        for n in 1..=count {
            for ty in [NSEventType::LeftMouseDown, NSEventType::LeftMouseUp] {
                let ev = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                    ty,
                    loc,
                    NSEventModifierFlags(0),
                    0.0,
                    w.windowNumber(),
                    None,
                    0,
                    n,
                    if ty == NSEventType::LeftMouseDown { 1.0 } else { 0.0 },
                );
                if let Some(ev) = ev {
                    dispatch(&app, &w, &ev);
                }
            }
        }
    });
}

pub fn post_drag(x0: f64, y0: f64, x1: f64, y1: f64) {
    on_main(move || {
        let (Some(w), Some(app)) = (window(), app()) else {
            return;
        };
        let h = w.contentView().map_or(640.0, |v| v.frame().size.height);
        let mk = |ty: NSEventType, x: f64, y: f64, p: f32| {
            NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                ty,
                NSPoint::new(x, h - y),
                NSEventModifierFlags(0),
                0.0,
                w.windowNumber(),
                None,
                0,
                1,
                p,
            )
        };
        let steps = 8;
        if let Some(e) = mk(NSEventType::LeftMouseDown, x0, y0, 1.0) {
            dispatch(&app, &w, &e);
        }
        for i in 1..=steps {
            let t = f64::from(i) / f64::from(steps);
            if let Some(e) = mk(
                NSEventType::LeftMouseDragged,
                x0 + (x1 - x0) * t,
                y0 + (y1 - y0) * t,
                1.0,
            ) {
                dispatch(&app, &w, &e);
            }
        }
        if let Some(e) = mk(NSEventType::LeftMouseUp, x1, y1, 0.0) {
            dispatch(&app, &w, &e);
        }
    });
}
