# Rust and Rune reference design

These notes describe the original Rust implementation in `crates/`. See the [Bloodmail build guide](../blood/README.md) and [port handoff](agents/handoffs/blood.md) for the Blood and AppKit app. The original performance budgets remain targets for Bloodmail.

## Decisions

| Topic | Decision |
|---|---|
| UI | Rune (pre-release, pinned commit) with a hosted WKWebView for HTML messages |
| Platform | macOS first |
| Accounts | Multiple Gmail caches, unified by default |
| Protocol | Gmail REST API (not IMAP) |
| Auth | OAuth 2 desktop flow (PKCE + loopback redirect), tokens in macOS Keychain |
| Storage | SQLite (WAL) + FTS5 |
| Threads | Gmail conversations |
| HTML mail | Original rendering (WebKit-grade), method chosen by spike S2 |
| Compose | Plain text with optional bold, italic and underline |
| Keys | Modal. `vim` preset (default), `gmail` preset, user overrides |

### Why the Gmail API over IMAP

- Threads and labels are native (`threadId`, `labelIds`): conversation view needs no reconstruction.
- `history.list(startHistoryId)` gives cheap incremental sync.
- Send through `messages.send` (raw RFC 822): no SMTP.
- IMAP would need OAuth too (XOAUTH2), so it saves nothing.

Cost: `gmail.modify` is a restricted scope. Personal use is exempt from verification. Set the OAuth app to **In production** (unverified). In **Testing**, refresh tokens expire after 7 days. Login shows a one-time "unverified app" warning.

## Architecture

```
┌──────────────── app (Rune) ────────────────┐
│ views · keymap dispatch · UI state         │
│ reads SQLite (read-only connection)        │
└───────┬─────────────────────────▲──────────┘
  Command│                        │ Event (changed thread ids)
┌───────▼─────────────────────────┴──────────┐
│ mail-core: own thread, tokio runtime       │
│ gmail client · sync · op queue · renderer  │
│ SQLite (WAL, FTS5), the only writer        │
└────────────────────────────────────────────┘
```

Rules:

1. No network on the keypress path. Every view reads local data.
2. Actions are optimistic: write locally, enqueue an op, UI updates the same frame. The sync thread pushes the op; on failure it reverts and shows a toast.
3. Every action records its inverse, so undo always works.
4. Send waits in the outbox for a configurable undo period, ten seconds by default.

### Sync

- First run: `threads.list` on INBOX plus the last N days. Fetch metadata first (`format=metadata`, batched) so the inbox shows quickly, then bodies (`format=raw`, parsed with `mail-parser`) in the background.
- Incremental sync starts every 15 seconds while the app runs, including in the background. Window focus also requests a refresh. Metadata passes run one at a time, and automatic retries back off after a failure. A 404 on the history id triggers a full resync.
- Opening a conversation explicitly marks it read through the local write queue. The reader keeps the original unread messages expanded. Prefetch, selection and automatic advance leave read state alone.
- Notifications default to on. The macOS bundle, including `just run`, requests permission on first use. After denial, explicitly choosing On opens macOS notification settings. When inactive, it can report the count of new unread Inbox messages from incremental sync. Initial loads and full resyncs stay silent.
- Prefetch: bodies and HTML renders for the top of the inbox and the threads next to the cursor.
- Backoff on quota errors.

### Store

`threads`, `messages`, `bodies` (text, sanitized html, raw), `labels`, `ops` (pending/failed queue), `sync_state` (history id), `fts` (subject, from, to, body text).

### Search

- Local FTS5 for instant results. Parse a subset of Gmail operators locally: `from:` `to:` `subject:` `label:` `is:unread` `has:attachment` `before:` `after:`.
- Send the same query to Gmail (`q=`) at the same time and merge remote hits as they arrive.

[M8](M8.md) stores named queries in private JSON files beside the mailbox database. The All accounts list uses the first mailbox in sorted address order and a digest of the account set so switching the active mailbox preserves that list. Only an explicit run submits a saved query through the ordinary search path.

## HTML rendering (biggest risk)

Rune has no HTML engine, but it does host native views: `El::native_view` / `El::native_view_under` (its docs name `WKWebView`). The hosted view is clipped and positioned with Rune's layout in the same `CATransaction` as the Metal frame. In "under" mode Rune's UI draws on top of it, and modals hide it. Tab focus passes in and out of the view (spike S1 review).

| | How | Fidelity | Input and overlays | Risk |
|---|---|---|---|---|
| **C. Hosted WKWebView** | One `WKWebView` in the reader via `El::native_view_under`; `loadHTMLString` per thread; j/k scroll via `evaluateJavaScript("scrollBy")` | WebKit, native selection, find, accessibility | Rune overlays draw above; keys stay in Rune only if the webview never becomes first responder | Keeping keys in Rune after a click; WebContent process spawn time and memory |
| **A. WebKit snapshot** | Offscreen `WKWebView`; `takeSnapshot` gives RGBA, shown through Rune `Pixels`, tiled | WebKit | Rune keeps every key | `Pixels` is capped at 8192 px per side (silently blank above), so tiles are needed; ~112 MB RGBA for a long 2x email; the atlas evicts images unseen for 90 frames; no native selection |
| **B. Blitz** | `blitz-dom` + paint renders to RGBA, shown like A | Good but beta; CSS gaps | Same as A | Same limits as A, plus table-heavy marketing mail |

**Decided: C** (spike S2, unlocked-desktop run on 2026-12-18): keys after a real click reach Rune 7/7 with focus refused; key to WebKit presentation update median 7.7 ms (max 11.5) with a pool of 2, no blank frame on swap, first matching screen frame at ~35 ms median. A stays the documented fallback.

- Rule used: choose C if keys stay in Rune and opening a pre-warmed thread takes < 50 ms; otherwise A.
- Remote HTTP and HTTPS images load when the reader opens a thread. Offline mode and prefetched threads leave remote image sources inactive.
- Link hints (Vimium-style): `f` labels every link, typing a label opens it in the browser.
- Copy: `yy` copies the message text (the plain part, or `html2text` of the HTML).
- Always sanitize with `ammonia`. Page scripts and forms are disabled. The CSP and content rule list allow HTTP and HTTPS image requests in the online reader. The app activates sanitized image sources in its own content world. `cid:` images come from local parts.

## Keyboard model

### Modes

| Mode | Where | Enter | Leave |
|---|---|---|---|
| NORMAL | list, reader | default | |
| VISUAL | list (range select) | `V` / `v` | `Esc` |
| INSERT | composer, search, command line | `c` `r` `/` `:` `i` | `Esc` |
| COMMAND | `:` line, `⌘K` palette (same component, fuzzy completion) | `:` / `⌘K` | `Enter` / `Esc` |
| HINT | reader links | `f` | label / `Esc` |

### Engine (crate `keymap`, no UI dependency)

- In: key + modifiers, current mode, context (list / reader / composer).
- State: pending sequence, count.
- Out: `Action` (closed enum) with count, or `Pending`, or `Unbound` (pass the key on).
- Sequences time out after 1000 ms (vim `timeoutlen`). The vim preset takes counts (`5j`, `3dd`).
- Presets are TOML compiled into the binary. User overrides and the startup preset live in `~/.config/rune-mail/keys.toml`. Switch for this session through the mail palette in either preset or use `:set keymap=gmail` in Vim.
- Rune hook: `App::on_key_capture(fn(&mut S, &KeyEvent, &mut Tx) -> bool)`, a plain `fn` (engine state lives in the app `State`); returning `true` consumes the key before Rune's keymap, element handlers, focus navigation and the editor. Conversion rules from Rune `KeyEvent` to `Key`: crates/keymap/README.md.
- Sequence timeout: `Tx::wake_after_key` at `engine.deadline()`, then `engine.tick` from `AppSpec::poll`.

Rules learned in spike S1 (the capture hook does not see everything: IME commits, dead keys, Option-composed text and some editing keys still reach a focused field):

- Invariant: NORMAL ⇔ no text field focused. Mode follows focus (`El::on_focus_change` on every field), not the other way round.
- Ignore key repeat (`tx.key_repeat()`) for destructive actions (`dd`, `#`, `a`/`e`).
- Do not consume `Esc` while a Rune modal, popover or palette is open, so Rune's own dismissal works.
- Selection is a thread id, never a list index (new mail shifts indexes).
- The thread list uses `El::virtual_rows`; rows are memoized.
- Rune ships its own opt-in `Keymap` (sequences, timeout, replay) without counts; we keep the `keymap` crate for counts, presets and `keys.toml`.
- Layout: on AZERTY and other layouts `{ } [ ] | ~` need Option. Those bindings must stay rebindable, and the defaults may need layout-aware alternatives.

### Default bindings

| Action | vim | gmail |
|---|---|---|
| Next / prev thread (list) | `j` / `k` | `j` / `k` |
| Top / bottom | `gg` / `G` | |
| Half page down / up | `C-d` / `C-u` | |
| Open thread | `l` / `Enter` | `o` / `Enter` |
| Back to list | `h` / `q` / `Esc` | `u` |
| Scroll message | `j` / `k`, `C-d` / `C-u` | `Space` / `S-Space` |
| Next / prev thread (reader) | `J` / `K` | `j` / `k` |
| Next / prev message in thread | `}` / `{` | `n` / `p` |
| Toggle / expand all / collapse all | `za` / `zR` / `zM` | `Enter` / `;` / `:` |
| Archive | `a` | `e` |
| Trash | `dd` | `#` |
| Spam | `!` | `!` |
| Star | `s` | `s` |
| Mark read / unread | `m` (toggle) | `I` / `U` |
| Label / move | `t` / `M` | `l` / `v` |
| Mark one thread | `x` | `x` |
| Range select | `V` | |
| Undo / redo | `u` / `C-r` | `z` |
| Compose / reply / reply all / forward | `c` / `r` / `R` / `F` | `c` / `r` / `a` / `f` |
| Search | `/` | `/` |
| Snooze or return early / open Snoozed | `B` / `gz` | `B` / `gz` |
| Save search / open saved searches | `⌘S` / `⇧⌘S` | `⌘S` / `⇧⌘S` |
| Command line / palette | `:` / `⌘K` | `⌘K` |
| Go to inbox, starred, sent, drafts, all mail | `gi` `gs` `gt` `gd` `ga` | `g i` `g s` `g t` `g d` `g a` |
| Go to label (picker) | `gl` | `g l` |
| Received attachments | `A` | `A` |
| Link hints | `f` | `F` |
| Copy message text | `yy` | |
| Open original in browser | `gx` | |
| Help | `?` | `?` |

In the composer, `Tab` cycles To / Cc / Bcc / Subject / Body.

- In the body, use `⌘B`, `⌘I` and `⌘U` for bold, italic and underline. Use `⌘\` to clear formatting.

- vim: opens in INSERT. `Esc` goes to composer NORMAL: `ZZ` or `:x` sends, `:w` saves the draft, `:q!` discards, `i` returns to INSERT.
- gmail: `Esc` closes and keeps the draft.
- Both presets use `⇧⌘A` to attach files and `⌘↵` to send.
- [M10](M10.md) adds Vim Normal navigation in the body. Movement uses Rune grapheme boundaries and logical lines. A caret highlight and line/column indicator show the position while the input is unfocused. The composer scrolls the highlight into view. Movement leaves autosave state unchanged.

## Performance budget

| Path | Target |
|---|---|
| Cold start to usable inbox (local data) | < 200 ms |
| Key to frame | < 8 ms (one frame at 120 Hz); exception: a jump into list rows never drawn before (`G`, `900j`) < 16 ms (one frame at 60 Hz) |
| Open thread, pre-rendered | < 16 ms |
| Open thread, body cached, not rendered | < 100 ms |
| Local search over 100k messages | < 50 ms |

The Rust app used Rune headless runs (`--trace`, `--script`). Bloodmail measures offscreen navigation with `./blood/bench-navigation.sh`. See the [benchmark scope](../blood/README.md) and [remaining checks](ROADMAP.md#bloodmail-release-work).

## Crates

`rune` (git, pinned rev), `tokio`, `reqwest` (rustls), `oauth2`, `keyring`, `rusqlite` (bundled, FTS5), `mail-parser`, `mail-builder`, `ammonia`, `html2text`, `serde` + `toml`. Spike A: `objc2` + `objc2-web-kit`. Spike B: `blitz-dom` + `blitz-paint`.

Layout:

```
crates/
  keymap/      modal key engine + presets
  mail-core/   gmail client, sync, store, ops, search, html render
  app/         Rune shell (created in S1 with `rune new`)
```

## Milestones

**M0: spikes** (each answers one risk)
- S1 Rune (done, crates/app/SPIKE.md): modal keys via `on_key_capture`, keys consumed before a focused field (with the leaks listed above), `AppHandle::update` from a background thread, RGBA through `Pixels` (8192 px cap). Release build: ~58 ms to first pixels headless, key-to-frame CPU p99 < 1 ms.
- S2 HTML (done, crates/spike-html/SPIKE.md): decided C (rerun.sh: (a) PASS 7/7, (b) PASS 7.7 ms median). Proven windowless: sanitizing pipeline (links rewritten to `rm-link:N` tokens, so a click makes 0 connections; only app-started navigations allowed; `cid:` resolved by exact id; fail closed to plain text without the content rule list), focus refusal + reclaim to RuneView, pool of 2 webviews, key to presentation-update median ~8 ms.
- S3 Gmail (done, crates/mail-core): OAuth, sync into SQLite, the `rmail` CLI, and `Core::spawn_with`, a single-writer service with batched events (contract in crates/mail-core/README.md). Local search < 3 ms at 108k messages.
- keymap (done, crates/keymap): modal engine, vim and gmail presets, `keys.toml` overrides, `:` commands (wiring rules in crates/keymap/README.md).

**M1 Read:** thread list, reader (plain + HTML), open / back / next, live sync ([M1.md](M1.md)).
**M2 Act:** archive, trash, star, read, label; optimistic ops + undo; visual select ([M2.md](M2.md)).
**M3 Write:** compose, reply, forward, drafts, send with undo ([M3.md](M3.md)).
**M4 Find:** search, views, command line / palette.
**M5 Polish** covers keyboard presets, help, account lifecycle, startup settings, inbox performance and a locally signed macOS app. See [measurements and remaining limits](M5.md#slice-d-review-2026-12-21).
**M6 Accounts** uses isolated Gmail caches, account-qualified thread keys and a merged inbox projection. All accounts runs an independent sync actor per connected mailbox. See [M6](M6.md).

**[M7](M7.md)** covers previewing, saving, forwarding and sending attachments. The composer captures file bytes at selection and persists them with the draft and delayed send.

**[M8](M8.md)** adds named searches for individual mailboxes and All accounts.

**[M9](M9.md)** stores an optional plain-text signature per mailbox in local settings. The composer inserts it once, after the sender is known and before the first edit. Draft reopening and send recovery use the stored body unchanged.

**[M10](M10.md)** adds Vim motions and insert commands in the message body.

**[M11](M11.md)** filters Inbox and Snoozed from the same local Inbox membership. Deadlines belong to a mailbox and thread. Search and unrelated views keep their ordinary membership. No Gmail action is queued when a thread is snoozed or wakes.

**[M12](M12.md)** stores inline styles as UTF-8 byte ranges alongside plain draft text. The MIME renderer generates escaped HTML from those ranges and includes a plain-text alternative. The composer accepts only supported inline styles.

The [Rust milestone index](ROADMAP.md#rust-reference-milestones) also covers M19 performance and recovery and M20 distribution.

## Risks

- Rune is pre-release with thin docs: key-consume semantics, the `Pixels` API, background wake-up. Pin a commit and read the source.
- Rune pins rustc 1.99.1; the workspace follows it via rust-toolchain.toml.
- `AppHandle::update` queues closures without bound: mail-core sends one update per sync batch.
- Gmail: quota limits, and the unverified-app warning at login.

## Open questions

- How much mail to cache locally by default (days or count)?

## Known performance gaps (M1)

- Far list jumps into never-drawn rows cost 12-15 ms per frame at 5k and 50k threads (headless, release, loaded machine); every other key is < 3 ms p99. After `truncate_fade` the remaining time is inside Rune: measuring fresh rows (`window_tree_axis`, ~1/3), the virtual list's growth animation (~28%, `.virtualize` requires `.growth`), and paint. Untried: `scroll_to_y(index * ROW_H)` instead of `scroll_into_view` for far hops; a Rune knob for fixed row height or overscan.

