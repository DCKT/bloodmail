# Spike S1: Rune capabilities for rune-mail

Rune rev `adbf9107d950adb48d37ef40153ec8e918a2b6fa`, crate `rune` (default features), macOS, Rust 1.99.1.
Everything below was run headless against the debug binary. Build once:

```sh
export CARGO_TARGET_DIR=target/app
cargo build -p app
B=target/app/debug/rune-mail; D=target/app/spike; mkdir -p $D
```

Summary dumps use `crates/app/scripts/summarize.py`.

| # | Question | Verdict |
|---|----------|---------|
| 1 | Two-pane window, 50 threads | works |
| 2 | Window-wide modal keys | works |
| 3 | Capture hook consumes keys before a focused field | works |
| 4 | Background thread wakes the UI | works |
| 5 | Tall RGBA via `Pixels`, scrolled with j/k | works, hard limit 8192 px per side |
| 6 | Native NSView handle | partly: source-verified, not observable headless |

## 1. Two-pane layout (works)

APIs: `rune::{App, AppSpec, Cx, El, col, row, el, text, text_input, ScrollSpec}`, `rune::tok::{theme, type_}`,
`AppSpec::new(title, size, init, view)`, `El::scroll(ScrollSpec::default())`, `El::key`.
Layout idioms: `grow(1.0)` + `min_h(0.0)` for the flexible pane; the left list is a `col().scroll(..)`.

```sh
$B --snap $D/s1.png --size 1100x640
$B --tree $D/t1.json
```

Caveats: a 50-row list is a plain scroll column; for large mailboxes `virtual-list` (default feature) exists but is not exercised here.
Debug builds warn on a focusable field without a name, so `text_input` needs `.label("...")`.

## 2. Modal keys (works)

API: `App::on_key_capture(fn(&mut S, &KeyEvent, &mut Tx) -> bool)` (it is an `App` builder method, not an `AppSpec` field, and takes a plain `fn`, not a closure).
`KeyEvent { key: Key, mods: Mods }`; printable keys arrive as `Key::Text(String)`, `Key::Escape`, `Key::Enter`, cmd chords as `Key::Command(char)`.
Mode, pending key buffer and selection live in `State` (`src/state.rs`, handler in `src/keys.rs`).
`tx.blur()` and `tx.focus(key, ring)` move focus; `tx.scroll_into_view(row_key)` follows the selection.

```sh
$B --script crates/app/scripts/modal.json --tree $D/t2.json \
  --tree-at mark:normal-typed,mark:after-jjjjj,mark:after-gg,mark:after-G,mark:pending-g,mark:insert-entered,mark:insert-typed,mark:back-normal,mark:end
python3 crates/app/scripts/summarize.py $D/t2.?.json
```

Observed: `jjjjj` -> sel=5, `gg` -> sel=0, `G` -> sel=49, `g` -> pending='g', `i` -> INSERT, `Esc` -> NORMAL (pending cleared).
Caveats: the pending buffer has no timeout yet (needs `Tx::wake_after`); the script step `"type"` sends `Key::Text` per character, `"key"` with `"name":"Escape"` sends Escape.

## 3. Consuming keys ahead of a focused text field (works)

The capture hook runs before everything with focus (README "Key routing", step 2, after IME preedit). Returning `true` consumes the key.
Verified: the `search` field is focused (`focused: true` in the tree), `abc` typed in NORMAL leaves `text == ""`; after `i` (which calls `tx.focus("search", true)`) `xyz jk` reaches it.
Rule used: in NORMAL consume every `Key::Text` (bound or not) and return `false` for non-text keys (arrows, Tab) and for cmd/ctrl/alt chords; in INSERT consume only `Esc` and let everything else through.
`tx.text_focused()` reports a focused editable field, which is the right guard if a binding must not fire while the user types elsewhere (not needed here since the mode already says it).
Caveat: Return and Escape during IME composition stay with the IME (hook skipped), which is what we want.

## 4. Background wakeups (works)

API: `App::handle() -> AppHandle<S>` (Clone, Send) and `AppHandle::update(|s: &mut S, tx| ..)`, called from a plain `std::thread`.
It runs `f` on the UI thread in order and wakes the loop; no polling. `update_if` skips the redraw when `f` returns false.
`AppSpec::poll` + the `Waker` from `AppSpec::setup` is the older route; `rune::task::{spawn, serve}` and `Latest<T>` exist for off-thread queries. The thread is started from `App::on_ready`.

```sh
$B --realtime --duration 3 --tree $D/t4.json --tree-at 0.1,1.2,2.9
python3 crates/app/scripts/summarize.py $D/t4.0.json $D/t4.1.json $D/t4.2.json
```

Observed: threads=50, 51, 54 with no input (new row keys `row-50`..`row-53` are in the tree).
Caveats: `on_ready` is skipped in plain headless runs (virtual clock), so `--realtime` is required to exercise real threads. Inserting above the selection needs the selection index shifted (done in `State::push_incoming`).

## 5. Tall RGBA through `Pixels` (works, 8192 px limit)

APIs: `Pixels::from_rgba(w, h, Vec<u8>)` (straight-alpha sRGB RGBA8, rows top first), `Pixels::replace/set` for updates, `El::pixels(&p)`.
Two scrolling strategies, both implemented and both give identical geometry:

- Scroll container (default): `col().scroll(ScrollSpec::default())` holding `el().size(700, 3000).pixels(&p)`, driven by `tx.scroll_to_y("reader-scroll", y)`; gives smooth scrolling, wheel, momentum, clipping for free.
- `Live` translate: clipped viewport (`clip_soft(0.0)`) with the image child `.live_offset(&Live<[f32;2]>)`; `live.set([0, -y])` moves it with zero view commits. Enable with `RM_SCROLL=live`.

```sh
$B --script crates/app/scripts/reader.json --tree $D/t5.json --tree-at mark:opened,mark:after-5j,mark:after-k,mark:after-G,mark:after-gg,mark:back
python3 crates/app/scripts/summarize.py $D/t5.?.json
RM_SCROLL=live $B --script ...same...
$B --script crates/app/scripts/reader.json --snap $D/reader-bottom.png --at 3.8
```

Observed: `5j` -> image y offset -300 (60 pt per press), `k` -> -240, `G` -> clamped to 3000 - viewport = 2447.25, `gg` -> 0, `h` -> back to the list.
The viewport height is read through `cx.layout("reader-viewport")` into a `Cell` in state so the key handler can clamp.
Size limit (measured by changing `IMG_H`): 8192 px max per side (`rune-image` `MAX_SIDE`) and 8192x8192 total. 8192 renders; 8193, 9000, 12000, 20000, 40000 draw nothing, with no warning. At 2x retina this is 4096 pt of email. A longer email must be cut into stacked tiles of at most 8192 px (several `Pixels`, each its own `el().pixels`), which also lets us keep only visible tiles resident. `Pixels::from_rgba_gpu_only` drops the CPU copy after upload.

## 6. Native handle (partly)

API: `App::on_window(|w: &WindowHandle| w.with_raw_handle(|h| h.as_raw()))` (and `on_ready`; both log in `src/main.rs`).
Source (`rune-window/src/macos/window.rs`): returns `RawWindowHandle::AppKit` holding the `NSView*` (the content `RuneView`, not the `NSWindow`; take `[view window]` for that), and only on the main thread (else `HandleError::Unavailable`).
Headless runs have no OS window: `on_window` never fires and `on_ready` reports `Err("window is closed")`. So it was not observed live; run `cargo run -p app` once by hand to see `native window handle: AppKit(...)`.

## Implications for rune-mail

HTML rendering:

- **A (WebKit snapshot via `Pixels`)** looks viable. `Pixels` accepts RGBA at runtime, can be replaced in place, scrolls cheaply either way, and the capture hook keeps all keys in Rune. Constraint: 8192 px per side, so tile tall messages (and render at 2x only up to 4096 pt per tile).
- **B (Blitz)** produces the same RGBA, so the same constraint applies; viability depends only on CSS coverage.
- **C (live WKWebView child)** is possible only through the raw NSView (`with_raw_handle` exposes the content view, so `addSubview` is conceivable, main thread only), but Rune draws via its own Metal surface, so z-order, focus and overlays are unproven. Not worth it before A fails.

Keymap engine hook: install one `App::on_key_capture` that converts `KeyEvent` into the `keymap` crate input and returns `true` for anything the engine consumed or holds as `Pending`. Return `false` for `Unbound` non-text keys, cmd chords, and everything in INSERT except `Esc`. The handler is a plain `fn`, so the engine and its state live in `State`; timeouts need `tx.wake_after`. Actions needing focus use `tx.focus/blur`; scrolling uses `tx.scroll_to_y` or a `Live` offset.

## Review corrections (Opus review)

- Q3 is overstated: IME commits, dead-key preedit, Option-composed text and Backspace still reach a focused field in NORMAL mode. Rule adopted: NORMAL means no text field is focused, and the mode follows focus.
- Option C is not a hack: Rune hosts native views through `El::native_view` / `El::native_view_under` (WKWebView named in its docs). S2 now compares C against A.
- Known spike bugs, not fixed because M1 replaces this code: selection is an index (new mail swaps the open thread), the reader scroll offset goes stale after `h`/`l` or a trackpad scroll, an empty list panics, `on_ready` starts a new producer thread on every window re-creation, the whole list is rebuilt on each key.
- `poll` is Rune's current timer path (`Tx::wake_after_key`), not an older route.
- Release numbers (headless, `--features rune/tooling`): ~58 ms to first pixels, key-to-frame CPU p99 < 1 ms.

See docs/DESIGN.md ("HTML rendering", "Engine") for the rules carried into M1.

## Status

The spike code and its scripts (`scripts/modal.json`, `reader.json`, `summarize.py`) were replaced by the M1 app shell (docs/M1.md, slice B). This file is kept as the spike record.
