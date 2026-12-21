# Spike S2: showing the original HTML of an email in the reader

Rune rev `adbf9107d950adb48d37ef40153ec8e918a2b6fa`, macOS 26 (Darwin 25.5), Rust 1.99.1, release build.
Crate `spike-html`: objc2 0.6, objc2-web-kit/app-kit/foundation 0.3, block2, dispatch2, `ammonia` 4.

## Status: read first

The console was locked for the whole fix round (`IOConsoleLocked = true`, clamshell), so **no window was opened and nothing was seen on screen**.
Every number below comes from `--selftest`, a windowless harness (activation policy Prohibited, WKWebViews with no window or in a never-shown
`NSWindow`, a local TCP listener to count leaks). A stand-in class named `RuneView` plays Rune's content view for key tests.
Earlier screenshots, rAF timings, link-hint numbers and the focus findings from the first round were taken with an occluded window and are **withdrawn**.
They are not evidence and are not repeated here.

Windowless proof does not cover: Rune actually painting over a hosted view, real mouse clicks moving focus, key to presented frame in a real window,
overlay pixels. Those are the **unproven** items; `target/app/spike-html/rerun.sh` produces them on an unlocked desktop.

## Recommendation (provisional): C, hosted WKWebView, pool of 2

Rule from DESIGN.md: "choose C if keys stay in Rune and a pre-warmed open takes < 50 ms".
- Open latency, windowless, pool 2, 12 opens: key to shown median 0.74 ms (max 1.88). Key to **painted** (a `takeSnapshot` of the shown view returned
  non-blank pixels) median 6.1 ms, max 9.9 ms. Pool 3: 8.7 ms median, 22.7 max. Far under 50 ms.
- Keys stay in Rune: proven for the responder chain with a stand-in view (6 of 6 keys incl. Space, Down, Escape, Tab reach it). Not proven with the real RuneView and a real click.
- Option A works too (no blank tiles) but costs 100+ ms per open and 8 to 160 MB of RGBA per message.
Verdict stays "C" only if the re-run confirms: Rune paints overlays over the view, a real click does not lose keys, painted latency in a real window stays < 50 ms.
Otherwise fall back to A.

## Proven windowless (`--selftest`, 30 checks, 0 failed; `cargo test -p spike-html`: 8 sanitizer tests pass)

| Area | Evidence |
|---|---|
| Content JS off, app `evaluateJavaScript` still works | page script leaves title empty; control with JS on runs it |
| Remote loads blocked | local listener: no protection 7 hits (import, background, font, cursor, list-style, img, inline background); CSP only 0; rule list only 0; both 0 |
| Hostile fixture | DOM has no script/form/iframe/object/embed/input |
| Links | every `href` is rewritten to `rm-link:N`, real URL kept in Rust. Clicking makes 0 connections; the token resolves; only http/https/mailto kept, `javascript:` and `data:` hrefs dropped |
| Navigation policy | only the load the app started is allowed. JS `location=` 0 connections; post-sanitize `<meta refresh>` 0 connections (1 cancelled navigation); two quick loads: last wins, no stale callback marks ready |
| cid images | exact-id lookup in `attribute_filter` (percent-decoded, MIME from magic bytes, png/jpeg/gif/webp only). Rendered 240x120 and 480x200. Unit tests: text not rewritten, `cid:logo@mail` vs `cid:logo@mail2` no collision, non-image bytes never inlined |
| Fail closed | forced rule-list compile failure: pool reports unsafe, plain text in `<pre>`, 0 connections |
| Rule list | lookup by identifier 0.1 to 0.9 ms; compile on a miss was only 2.9 ms in the failure test, first real compile cost was not isolated (old round: 92 to 190 ms, unverified) |
| Pool | slots have own `WKUserContentController`, non-persistent data store, `unregisterDraggedTypes`; prefetch never loads the visible slot; killed WebContent process (`kill -9`) is detected and the slot reloads |
| Focus | `makeFirstResponder(webview)` is refused and Rune's view regains it (first responder name "RuneView" after the attempt, `refused` counter >= 1) |
| Scroll | native `scrollLineDown:` x5 moves an unfocused view 200 pt (40 pt per line); `scrollToEndOfDocument:` reaches 18804 (max); `scrollLineUp:`, `scrollToBeginningOfDocument:` work |
| Copy | `selectAll:` then `copy:` on an unfocused view put 41111 chars on the pasteboard (pasteboard saved and restored) |
| Overlays (logical only) | headless runtime `--overlays`: none = `Under`, no occluders; toast = one cut-out; modal = host `inert` + backdrop and dialog occluders. No pixels |

### Measurements (windowless, release)

| | pool 2 | pool 3 |
|---|---|---|
| Key to shown, median / max (12 opens, all warm) | 0.74 / 1.88 ms | 0.85 / 1.95 ms |
| Key to painted (snapshot non-blank), median / max | 6.1 / 9.9 ms | 8.7 / 22.7 ms |
| Physical footprint total (app + WebContent + new GPU/Networking), MiB | 68 (app 20, WebContent 28) | 75 (app 20, WebContent 35) |
| First webview ready after pool creation | 85 to 121 ms (created at startup, not on a frame) | |

Cold opens (a slot not yet loaded) were not exercised in this run (`cold_key_to_shown` n = 0). The key is never loaded into the visible slot, so a cold open means a
load of 25 to 35 ms (option A load numbers below show the same order). Memory is `phys_footprint` (what Activity Monitor shows); the WebKit baseline is taken at process start so other apps' WebKit processes are not counted.

### Option A (offscreen snapshot, one webview reused per variant)

640 pt wide, 2x, tiles of 4096 pt (8192 px max), RGBA via CGBitmapContext, each tile validated for transparent pixels.

| Variant | Fixture | Load | Snapshot + convert all tiles | RGBA |
|---|---|---|---|---|
| window never shown | very long (15844 pt, 4 tiles) | 99.7 ms | 499 ms (first use) | 162 MB |
| window never shown | newsletter (800 pt) | 35.7 ms | 47 ms | 8.2 MB |
| no window | very long | 96 ms | 116 ms | 162 MB |
| no window | newsletter | 28.8 ms | 10 ms | 8.2 MB |

All 12 fixtures in one reused view: load 25 to 36 ms, snapshot 10 to 17 ms (long email 127 ms). No transparent tile; the only flat bands are page margins.
Memory (physical footprint, `proc_pid_rusage` `ri_phys_footprint`, not RSS): RSS over-reported (644 to 806 MiB) because it keeps freed malloc pages. Footprint of the app rose from about 21 MiB to about 189 MiB while the long email's tiles were alive (the ~162 MB of RGBA plus the newsletter's 8 MB); WebContent stayed at 12 to 24 MiB. The real cost is that RGBA while a long email's tiles exist (`from_rgba_gpu_only` would drop the CPU copy); a no-window run started at 190 MiB only because the previous variant's tiles were still alive. Tile display in Rune and the 4096 pt seam: code exists (`run_window`), **not run**.

## Unproven (needs the unlocked re-run)

1. Rune draws toast and modal above the hosted view on screen (only the runtime report is verified).
2. A real click in the reader does not take keys from Rune (focus reclaim is verified only with programmatic `makeFirstResponder`).
3. Key to presented frame inside the real Rune window. Now **recorded by the re-run** (not proven): after `setHidden(false)` the pool calls `-[WKWebView _doAfterNextPresentationUpdate:]` (private SPI, `respondsToSelector` is YES; it fires windowless too, median 8.1 ms, max 24 ms over 28 opens) and logs key to presentation update. In the latency run only, a worker thread also captures the window with `CGWindowListCreateImage` about every 4 ms for 100 ms, crops to the reader, and compares a 16x16 luma signature with the `takeSnapshot` of the same view. It logs the first matching frame, blank (flat) frames and stale frames before it. Snapshot `ok` now requires non-blank (varied) pixels, not just width and height > 0.
4. Copy and select-all through the real capture hook (Cmd-C / Cmd-A bindings exist; only the underlying `copy:` / `selectAll:` were verified).
5. Link hints on screen (labels use real positions via `a[href]` rects and tokens; the hint count caps at 81 labels, no repeats). Not exercised windowless beyond tokens.
6. Rune tiles of option A (stacked `Pixels`, the 4096 pt seam).
7. Whether WKWebView renders when its own window is occluded or minimised (Rune stops drawing when occluded; the pool paints in the offscreen runs only).

## Decisions made in the code

- Sanitizer (ammonia): CSP meta `default-src 'none'; img-src cid: data:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'`, `<body>` wrapped as `<div>` so
  `bgcolor`/`style` survive, `url_relative` Deny, `data:` only on images, `baseURL` nil, plus the 3-rule content rule list (regex `|` is unsupported, one rule per scheme).
- Pool of at least 2 created at startup; prefetch the selection and neighbours; never touch the visible slot.
- Keys: Rune keeps first responder (`becomeFirstResponder` refused + main-queue reclaim, also after hide/swap). j/k/gg/G use native scroll actions; C-d/C-u and hints use JS.
- Link opening: the spike only logs; the opener accepts the token and re-checks the scheme (http/https/mailto).

## Re-run: what the final line means

`rerun.sh` prints one line per half of the DESIGN rule and `DECISION: C`, `DECISION: A` or `DECISION: INCONCLUSIVE (reason)`.
- (a) keys after a **real click** (synthetic mouse event through `NSApplication.sendEvent`, so key equivalents, local monitors and the Cmd-C / Cmd-A gate run as in the app) reach Rune in refuse mode: N/N.
- (b) key to presentation update median < 50 ms on pool 2, with no blank frame on the swap (screen sampling).
Inconclusive when the screen could not be sampled, the SPI is missing, an artifact is missing, stale (binary mtime or `run_unix` before the script start) or invalid, a selftest check fails, or the focus screenshots are blank.
Look at, in `target/app/spike-html/`: `focus-refuse-c-palette-over-webview.png`, `focus-refuse-c-toast-over-webview.png` (Rune overlay drawn above the web content?), `focus-refuse-c-link-hints.png`, `focus-refuse-c-open-newsletter.png`.
The two focus runs use separate screenshot prefixes. **Warning:** `rerun.sh` overwrites the clipboard during the focus runs and restores all items afterwards; do not type, click or copy anything during the run (about 6 to 8 minutes).

## Carry into M1 (the spike does not do these)

- Bind the allow-navigation token to the specific `WKNavigation` (the spike counts pending loads per slot).
- A slot in `Failed` must reload or fall back to plain text, and the `want` fixture must be protected from eviction.
- Override `willOpenMenu` and the drag source so "Copy Link" and drag-out cannot put `rm-link:N` (or a real URL) on the pasteboard.
- Show the real host (and flag userinfo / lookalike URLs) before opening a link.
- No `paint_probe` snapshot per open (it is measurement code only).

## Reproduce

```sh
export CARGO_TARGET_DIR=target/app
cargo build -p spike-html --release
./target/app/release/spike-html --selftest      # windowless, ~25 s, JSON in target/app/spike-html/selftest.json, exit 0 if all pass
cargo test -p spike-html                         # sanitizer unit tests
target/app/spike-html/rerun.sh                   # UNLOCKED desktop only, ~6-8 min, do not type: selftest, overlays, latency pool 2/3, focus refuse/accept, option A, then DECISION
```
`rerun.sh` refuses to run when `IOConsoleLocked` is true, deletes every previous artifact (`setopt null_glob`), auto-quits each run (SIGTERM by PID at the timeout, SIGKILL 5 s later, selftest and overlays included), rejects blank screenshots, checks each
artifact's build stamp (`exe_mtime_unix`, `run_unix >= script start`) and prints a summary. Env knobs: `RM_POOL`, `RM_PREFETCH`, `RM_FOCUS=accept`, `RM_AUTO=latency|focus|a`, `RM_OUT`.
Interactive: `cargo run -p spike-html --release`.
