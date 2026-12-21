//! Window-wide key handling through `App::on_key_capture`; the webview never sees a key.

use std::time::Instant;

use rune::{Key, KeyEvent, Tx};
use serde_json::json;

use crate::metrics::log;
use crate::pool::{self, Scroll};
use crate::state::{Hint, Mode, Pane, State};

const HINT_KEYS: &[u8] = b"asdfghjkl";

pub fn capture(s: &mut State, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    let t0 = Instant::now();
    s.keys_seen += 1;
    s.last_key = format!(
        "{:?}{}{}",
        ev.key,
        if ev.mods.ctrl { "+ctrl" } else { "" },
        if ev.mods.cmd { "+cmd" } else { "" }
    );
    log(json!({"ev": "key", "key": s.last_key}));

    if ev.mods.cmd {
        return cmd_chord(s, ev);
    }
    if s.palette {
        if ev.key == Key::Escape {
            s.palette = false;
        }
        return true;
    }
    if s.mode == Mode::Hint {
        return hint_key(s, ev);
    }
    match &ev.key {
        Key::Escape => {
            s.pending.clear();
            s.toast = None;
            true
        }
        Key::Enter if s.pane == Pane::List => {
            open(s, t0);
            true
        }
        Key::Text(t) => {
            let ctrl = ev.mods.ctrl;
            for c in t.chars() {
                press(s, c, ctrl, t0);
            }
            true
        }
        _ => false,
    }
}

fn cmd_chord(s: &mut State, ev: &KeyEvent) -> bool {
    match ev.key {
        Key::Command('c') if s.pane == Pane::Reader => {
            if let Some(p) = pool::current() {
                p.copy();
            }
            true
        }
        Key::Command('a') if s.pane == Pane::Reader => {
            if let Some(p) = pool::current() {
                p.select_all();
            }
            true
        }
        Key::Command('k') => {
            s.palette = !s.palette;
            true
        }
        _ => false,
    }
}

fn press(s: &mut State, c: char, ctrl: bool, t0: Instant) {
    let seq = format!("{}{c}", s.pending);
    s.pending.clear();
    if ctrl {
        match (s.pane, c) {
            (Pane::Reader, 'd') => scroll_js(
                "window.scrollBy(0, window.innerHeight/2); window.scrollY",
                t0,
                "C-d",
            ),
            (Pane::Reader, 'u') => scroll_js(
                "window.scrollBy(0, -window.innerHeight/2); window.scrollY",
                t0,
                "C-u",
            ),
            _ => {}
        }
        return;
    }
    match (s.pane, seq.as_str()) {
        (_, "g") => s.pending = seq,
        (Pane::List, "j") => select(s, s.selected + 1),
        (Pane::List, "k") => select(s, s.selected.saturating_sub(1)),
        (Pane::List, "gg") => select(s, 0),
        (Pane::List, "G") => select(s, usize::MAX),
        (Pane::List, "l") => open(s, t0),
        (Pane::Reader, "j") => scroll_native(Scroll::LineDown, t0, "j"),
        (Pane::Reader, "k") => scroll_native(Scroll::LineUp, t0, "k"),
        (Pane::Reader, "gg") => scroll_native(Scroll::Top, t0, "gg"),
        (Pane::Reader, "G") => scroll_native(Scroll::Bottom, t0, "G"),
        (Pane::Reader, "h") => close(s),
        (Pane::Reader, "f") => collect_hints(s),
        (_, "p") => s.palette = true,
        (_, "t") => s.toast = Some("Archived 1 conversation".into()),
        _ => {}
    }
}

fn select(s: &mut State, i: usize) {
    if s.names.is_empty() {
        return;
    }
    s.selected = i.min(s.names.len() - 1);
    if s.prefetch
        && let Some(p) = pool::current()
    {
        let want: Vec<usize> = (s.selected..s.names.len()).take(3).collect();
        p.prefetch(&want);
    }
}

fn scroll_native(kind: Scroll, t0: Instant, tag: &'static str) {
    let Some(p) = pool::current() else { return };
    p.scroll(kind);
    let called = crate::metrics::ms_since(t0);
    p.eval_shown("window.scrollY", move |r| {
        log(json!({"ev": "scroll", "cmd": tag, "native": true, "key_to_call_ms": called, "key_to_readback_ms": crate::metrics::ms_since(t0), "scroll_y": r.ok()}));
    });
}

fn scroll_js(js: &'static str, t0: Instant, tag: &'static str) {
    let Some(p) = pool::current() else { return };
    p.eval_shown(js, move |r| {
        log(json!({"ev": "scroll", "cmd": tag, "native": false, "key_to_js_done_ms": crate::metrics::ms_since(t0), "scroll_y": r.ok()}));
    });
}

fn open(s: &mut State, t0: Instant) {
    if s.names.is_empty() {
        return;
    }
    s.pane = Pane::Reader;
    s.open = Some(s.selected);
    if let Some(p) = pool::current() {
        p.open(s.selected, t0);
    }
}

fn close(s: &mut State) {
    s.pane = Pane::List;
    s.open = None;
    s.hints.clear();
    s.mode = Mode::Normal;
    if let Some(p) = pool::current() {
        p.hide_all();
    }
    if s.prefetch {
        select(s, s.selected);
    }
}

fn collect_hints(s: &mut State) {
    s.mode = Mode::Hint;
    s.typed.clear();
    s.hints.clear();
    let t0 = Instant::now();
    let Some(p) = pool::current() else { return };
    let Some(fixture) = p.shown_fixture() else {
        return;
    };
    let js = "JSON.stringify(Array.from(document.querySelectorAll('a[href]')).map(a=>{const r=a.getBoundingClientRect();\
        return {href:a.href,x:r.left,y:r.top,w:r.width,h:r.height,page_y:r.top+window.scrollY}})\
        .filter(o=>o.w>0&&o.h>0&&o.y+o.h>0&&o.y<innerHeight&&o.x+o.w>0&&o.x<innerWidth))";
    p.eval_shown(js, move |res| {
        let Some(p) = pool::current() else { return };
        let Ok(text) = res else { return };
        let v: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap_or_default();
        log(json!({"ev": "hints_collected", "count": v.len(), "ms": crate::metrics::ms_since(t0)}));
        // Two letters give 81 labels; further links get none rather than a repeated label.
        let n = v.len().min(HINT_KEYS.len() * HINT_KEYS.len());
        let hints: Vec<Hint> = v
            .iter()
            .take(n)
            .enumerate()
            .map(|(i, o)| Hint {
                label: label(i, n),
                url: o["href"]
                    .as_str()
                    .and_then(|t| t.strip_prefix("rm-link:"))
                    .and_then(|n| n.parse::<usize>().ok())
                    .and_then(|n| p.links_of(fixture).get(n).cloned())
                    .unwrap_or_default(),
                rect: ["x", "y", "w", "h"].map(|k| o[k].as_f64().unwrap_or(0.0) as f32),
            })
            .collect();
        crate::update(move |s: &mut State, _| {
            if s.mode == Mode::Hint {
                s.hints = hints;
            }
        });
    });
}

fn label(i: usize, n: usize) -> String {
    let a = HINT_KEYS.len();
    if n <= a {
        (HINT_KEYS[i] as char).to_string()
    } else {
        format!(
            "{}{}",
            HINT_KEYS[i / a % a] as char,
            HINT_KEYS[i % a] as char
        )
    }
}

fn hint_key(s: &mut State, ev: &KeyEvent) -> bool {
    match &ev.key {
        Key::Escape => {
            s.mode = Mode::Normal;
            s.hints.clear();
            true
        }
        Key::Text(t) => {
            s.typed.push_str(t);
            if let Some(h) = s.hints.iter().find(|h| h.label == s.typed) {
                eprintln!("HINT -> {}", h.url);
                log(json!({"ev": "hint_pick", "label": h.label, "url": h.url}));
                s.picks.push(h.url.clone());
                s.mode = Mode::Normal;
                s.hints.clear();
            } else if !s.hints.iter().any(|h| h.label.starts_with(&s.typed)) {
                s.mode = Mode::Normal;
                s.hints.clear();
            }
            true
        }
        _ => true,
    }
}
