# app

The rune-mail desktop app: a keyboard-first Gmail client on Rune. `State` and the reducers are plain
Rust (no Rune, no WebKit types) and are tested without a window; Rune glue and the hosted web views
sit around them.

## macOS window controls

The mailbox, search and drafts headers share a 56-point row with the native
close, minimize and zoom buttons. Rune supplies the button inset and the space
needed when the fullscreen toolbar appears. On narrow windows the sliders icon
opens Settings (`⌘,`).

Drag the list or reader header to move the window. Double-clicking a drag
region follows the macOS title bar preference. Rune's headless `--chrome`
overlay checks button clearance. Native clicks, dragging and fullscreen
transitions still need a real-window check.

## Acting on mail (M2)

- **Actions** work on the selected thread (list), the open thread (reader), a vim count
  (`3a` = the selected thread and the next two, stopping at the end of the inbox), a visual
  range, or the gmail marked set:
  `archive`, `trash`, `spam`, `star` (toggles from current state), `toggle_read`, `mark_read`,
  `mark_unread`, `label` (picker, add), `move` (picker, add + archive). Each user action is one
  `CoreHandle::apply(ops)` call = one undo group; destructive ones ignore key repeat. Ops come
  from mail-core: star/unread touch the thread's last message, trash/spam also drop INBOX.
  In the reader, archive/trash/spam/move auto-advance to the next thread (the prefetched document
  makes it instant); at the end of the list they go back to it.
- **Visual selection** (vim): `V`/`v` anchors at the selected thread; `j`/`k`, counts, `gg`, `G`
  extend the range, which is marked with `▶` in the list. An action applies to the range and
  returns to Normal; `Esc`/`V`/`v` cancels. Selection is by thread id, stable across
  `ThreadsChanged`. Gmail's `x` toggles a thread into a marked set (`✓` rows); actions apply to
  the marked set when it is non-empty and clear the marks.
- **Inbox updates** patch the rows named in each event. If the count and window
  position imply a change below the loaded rows, the app checks the window
  against a single SQLite snapshot before choosing the next thread. This covers
  a read event arriving after a subsequent archive has committed.
- **Read on open**: opening an unread conversation queues a mark-read action and keeps its unread messages expanded on arrival in the reader. Offscreen previews and automatic advance after triage leave unread state alone.
- **Undo**: the status area shows "Archived 3 · u to undo" (gmail: `z`) for ~8 s. The last
  100 actions are kept for the core's 60-second undo window. Repeated undo keys submit them
  newest first, including when a write is still committing. `Event::Undone { ok }` reports the
  result. `OpFailed { .. }` removes the affected toast and shows a notice. A partially
  successful group stays available while its remaining effects are undoable. `OpsPending(n)`
  shows "n pending" while operations await sync cleanup.
- **Label picker** (`t`, `M`, or `:label Work` / `:move Work`): a small overlay listing the
  account's user labels plus Starred and Important, fuzzy-filtered as you type (Insert mode
  while open, the mode follows focus like the command line). Enter applies the best match,
  Esc cancels, a click applies that row. Vim counts on `t` and `M` fix the same range of
  targets as other counted actions when the picker opens. Labels come from the read-only store.
- **Offline/no-core mode** (`RUNE_MAIL_OFFLINE=1`): actions show "actions unavailable offline"
  and change nothing; visual selection, marking and the picker still work for testing.

## Module layout

| Module | Role |
| --- | --- |
| `state.rs`, `reduce.rs` | `State`, `Effect`, the key and event reducers. `State.bodies` is the one table of body requests (by message id, owner derived): `Loading` entries mirror the core's real queue and count against the 4 in-flight limit. Prefetch may start new requests only while it holds fewer than 2 and the total is under 4; requests of threads already left stay `Loading` (and counted) until the core answers, so right after fast J presses prefetch's share can exceed 2 while the total never exceeds 4. |
| `webstate.rs` | Pure bookkeeping for the two web view slots: thread, document revision, phase (`Empty/Building/Loading/Ready/Failed`), link table, prefetch, link hints. `WebEvent` goes platform to state, `Effect` goes state to platform. |
| `build.rs` | The document worker thread: owns a read-only DB connection and each slot's link table, builds `ThreadDoc` / `MessageFragment` off the main thread. Held keys queue jobs faster than they build, so `coalesce` drops older `Build`s per slot and the jobs for the document a newer `Build` replaces; jobs queued after the newest `Build` are kept. |
| `web/` | Main-thread WebKit: `mod.rs` (pool of 2 views, navigation policy, focus reclaim, appearance, copy, effect application), `view.rs` (`RMWebView`, `RMNavDelegate`, menu and drag sanitizers), `js.rs` (page helper in the app's content world), `rules.rs` (content rule list). |
| `links.rs` | Pure link checks: openable schemes, status line split, hint labels, pasteboard HTML canonicalization. |
| `reader.rs`, `view.rs`, `keys.rs`, `surface.rs`, `boot.rs` | Rune views, key glue, plain-text scroll surface, startup. |
| `selftest.rs` | `--webkit-selftest` (see below). |

## Web data flow

- **Open.** A key reaches `State::handle_key`, which returns effects. `keys::apply` hands each to `web::apply_effect`
  first; what it declines goes to the plain surface. `LoadThread` goes to the worker; the finished document comes back
  through `AppHandle::update` to `web::finish`, which drops it if the slot's revision moved on and otherwise calls
  `loadHTMLString`. `didFinish` becomes `WebEvent::Loaded`, which promotes the slot, pushes expansion and cursor and
  lands on the cursor message.
- **While loading** the reader shows its header over an empty viewport (`State::web_pending`); the plain-text reader
  takes over only on failure, when the web view is unavailable, or after 150 ms (`SchedulePending`); the buffered scroll keys are dropped then (and on a load failure), so a late page does not jump.
- **BodyReady / BodyFailed.** Update `State.bodies`; open and hidden documents get one `ReplaceMessage` (the worker
  rebuilds that message against its link table, the page swaps it with `setHTMLUnsafe`). A message list that only gained
  messages at the end appends (below); any other change rebuilds the document. A replacement for a message whose
  fragment is still being built or appended is queued and applied once it is there.
- **Prefetch.** Opening a thread, J/K and a settled list selection (120 ms debounce) load the neighbour in the direction
  of travel into the hidden slot and ask for its last and unread missing bodies, before the visible thread's own.
  Planning reads `Store::thread_outline`, not bodies.
- **New message in the open thread.** Messages added at the end are appended to the document in place (`AppendMessages`, link table continues). Any other change of shape rebuilds it: the page's reading position (message index and offset) is saved first and restored after, and scroll keys pressed meanwhile are applied after. The restore is by index, so it is approximate if a message before the reader was inserted or removed.
- **Copy.** Cmd-C and the menu's Copy read the selection in the app world and re-sanitize it as markup (`html::sanitize_copy`): no styles, images or URL attributes, links only as canonical http, https or mailto. Elements that are not rendered (display:none by style or class, visibility:hidden, opacity:0) are dropped first, since the styles do not travel.
- **Background.** The container colour is Rune's `bg` gamma-encoded (Rune colours are linear), equal to the page's `--bg` in both themes. The unmounted container is kept at the reader's size so a prefetched document lays out at its real size.
- **Crashes.** A crash of the visible view reloads once, then falls back to plain text. A crash of the hidden view just
  forgets that document.
- **Appearance.** The app records it (`web::note_dark`), the next presented frame and the key poll (`web::sync_dark`) set `WKWebView.appearance`, and the
  page's own script follows `prefers-color-scheme`. Documents carry no theme.
- **External images.** The reader activates HTTP and HTTPS image sources when it shows a thread, including images from subsequent message updates. Background prefetch and offline mode issue no image requests.
- **Headless runs** (no `on_ready`) never enable the pool; the plain-text reader is used and no web effect is emitted.

## Environment

- `RUNE_MAIL_DB`: database path. `RUNE_MAIL_OFFLINE=1`: no network, no Keychain. `RUNE_MAIL_KEYS`: keys.toml path.
- `RUNE_MAIL_SKIP_WEBKIT=1`: skip the WebKit self-test inside `cargo test -p app`.

## Self-test

```sh
cargo build -p app                      # debug builds include it
cargo build -p app --release --features tooling
TMPDIR=<scratch dir> RUNE_MAIL_OFFLINE=1 target/<profile>/rune-mail --webkit-selftest [--perf] [--db PATH]
```

It builds its own fixture database under `TMPDIR`, drives the real `web` module and reducers with NSApplication
activation policy Prohibited and a borderless window that is never ordered front, counts any request that reaches a
local listener, prints PASS/FAIL per check and exits non-zero on a failure. `--perf` adds the timing checks.
`cargo test -p app` runs it (`tests/webkit.rs`).

## What the self-test cannot prove

- Anything about a real window (the host is mounted 1x1 only until the pool attaches, then only inside the viewport, so Rune's resize of the views to the viewport, the page re-landing after it, and unmounted-container behaviour are real-window facts; the self-test resizes the views by hand): Rune painting overlays above the under-view, hit-testing and clipping of the native
  view, real clicks and focus, the adoption of the host container through `NativeView::in_window`, and key-to-pixels
  latency (windowless presentation callbacks are display-tick quantized).
- A real context menu and a real drag (only `sanitize_menu`, `scrub_pasteboard` and the probe logic run), and the
  system opener.
- The general pasteboard: copy is exercised on a private pasteboard only.

## Composing and drafts (M3)

- New message is `c`, reply is `r`, reply all is `R` in Vim or `a` in Gmail, and forward is
  `F` in Vim or `f` in Gmail. In an open thread, these actions use the current message. In the
  list they use the latest message in the selected thread. The body editor starts above the
  quote. The stored account address is excluded from reply-all recipients.
- Tab and Shift-Tab cycle To, Cc, Bcc, Subject and Body. Insert mode follows field focus. Vim
  Escape goes to Normal, `i` returns to the last field, and a second Escape closes and keeps
  the draft. Gmail Escape closes and keeps the draft. `:w` saves, and `:wq`, Vim `ZZ` or
  Cmd+Enter queues a send. Vim `dd` and Gmail `#` in Normal open a discard confirmation.
- Typing saves after 500 ms of quiet. Close and quit flush outstanding edits. Address fields
  retain incomplete tokens, and send validates every recipient. Address completion reads the
  local address history on a background thread, ranks by message frequency and offers fuzzy
  matches. Enter accepts the first suggestion or click another result.
- `gd` opens Drafts, newest first. Enter opens the selected draft for editing. Rows show conflicts
  and errors. The send countdown uses the durable outbox deadline and resumes after restart.
  `u` or `z` undoes a pending send and reopens its restored draft. If another draft is open,
  the restored draft stays available in Drafts. Permanent sending failures follow the same route.
- Uncertain send and create results are held. Drafts offers explicit recovery or local dismissal
  after asking the user to check Gmail. Held snapshots stay outside the editor's autosave and
  the send countdown. The Mail Core README describes the recovery contract.
- Offline compose, autosave, discard and recovery share a single SQLite writer. No network
  workers run offline, and send reports “sending unavailable offline.” Offline edits can sync
  when the account next comes online.

## Search (M4)

- Press `/` in either the list or reader. Enter searches cached mail, and Escape cancels the
  prompt. Vim's `:search <query>` runs the same search. From a hit, the preset's reader back key
  returns to the selected result. Escape from the results list returns to the original inbox
  selection or reader. `gi` returns to the inbox.
- Local results show up to the first 200 matching threads, ordered by the newest matching message.
  The list shows that message's excerpt and distinguishes loading, empty results and errors.
  Searches work offline with the Gmail-style local operators in the mail-core README.
- Each app uses one search worker with a separate read-only SQLite connection and at most one
  queued request. New submissions replace pending work and invalidate stale completions.
  Mail metadata and body changes coalesce into a follow-up refresh while a query is running.
  The result selection survives refresh by thread ID when that hit remains.
- When online, the app also sends the original query to Gmail. Results already in the local list
  keep their local order and excerpts. Additional cached Gmail hits follow in Gmail's order with
  a `Gmail` label. Gmail failures can leave partial results, and the local list remains available.
- Changing the query or leaving results cancels the Gmail request. Losing connectivity or sign-in
  ends the Gmail loading state. Cache updates refresh Gmail rows by ID and recheck local label
  constraints for simple queries. Gmail-only text and advanced operators still rely on Gmail's
  match. To refresh server membership, submit the query again.
- Counts, visual ranges, marked threads and label or move actions follow the displayed result
  order. Inbox marks stay separate. Opening a hit reuses the normal reader. Account-wide send
  and action undo retain their usual behavior.

## Mailbox views and command palette (M4)

- In either preset, `gi` opens Inbox, `gs` Starred, `gt` Sent, `gd` Drafts and `ga` All Mail.
  `gl` opens the label chooser. Drafts keeps its editor and recovery controls. Spam, Trash
  and cached user and system labels are available in the palette.
- All Mail includes archived and unlabeled threads. Threads containing only draft, spam or
  trash messages stay in their own folders. Starred, Sent and label views hide memberships
  that come solely from spam or trash messages.
- The active view defines row order, action targets and the unread count. Drafts shows zero
  unread and search counts the unread threads in its displayed results. Reader visits and
  search preserve the underlying mailbox. Switching to a different mailbox starts at its
  first thread and clears mail selections and marks.
- Press ⌘K to find a view, label or command. Use the arrows or Tab to select a suggestion,
  then Enter to confirm. A unique navigation match can open with Enter directly. Mail-changing
  commands in the palette require deliberate selection. Escape returns focus to the previous
  context. The composer palette offers draft commands and leaves the mailbox in place.
- Vim's `:` offers the same fuzzy suggestions and keeps exact commands such as `:search`,
  `:label`, `:move` and `:wq`. Use `:view Sent` or `:view Label_12` to navigate directly.
  Label IDs disambiguate overlapping or identical names. Help uses the effective bindings
  from the active preset and `keys.toml`.

## Keyboard presets and help (M5)

- In the mail palette, choose **Switch to Vim** or **Switch to Gmail**. This changes the
  current session and preserves the mailbox, reader and search selection. Switching to
  Gmail exits Vim Visual mode. In mail, the Vim command line also accepts `:set keymap=vim` and
  `:set keymap=gmail`. Gmail's reader colon still collapses messages.
- Set `preset = "vim"` or `preset = "gmail"` in `~/.config/rune-mail/keys.toml` to choose
  the startup preset. `RUNE_MAIL_KEYS` can point to another file. Session switches use the
  overrides in that file and leave it unchanged. Invalid startup configuration falls back
  to defaults and displays a diagnostic.
- Press the help binding (`?` by default) for the active preset's effective shortcuts.
  The list includes composer Insert, Visual selection where available, the command line
  and reader link hints. Unavailable actions are marked. Arrow keys, Page Up/Down,
  Home/End and the wheel scroll help. Escape or the same single-key help shortcut closes
  it and returns focus to the previous context.

## Gmail accounts (M5–M6)

- Configure a Google Desktop app OAuth client as described in the mail-core README. Start
  rune-mail and choose **Sign in**. The app opens the browser after that action and waits
  for authorization. Escape cancels the authorization attempt. Retry after fixing a
  configuration or credential error.
- Click the active address in the status bar or choose **Accounts** from `⌘K`.
  Choose **Add Gmail account** to authorize another address, or type an address
  to filter. The sign-in screen also has **Accounts**. With multiple connected
  accounts, the app opens **All accounts** and merges Inbox, All Mail and the
  standard Gmail folders by date. Each row shows the account address below the date. The reader
  shows the full address. All connected accounts sync in that view.
- Search covers the visible account scope. Replies and forwards use the original
  message's account. Choose an account for new messages and when opening Drafts.
- The Google profile determines the mailbox owner. Reconnect with the same account used
  for the existing cache. A mismatched account leaves the cache and stored credentials
  in place. If authorization expires, the cached mailbox remains visible, and **Reconnect
  Gmail** becomes available outside the draft editor.
- In the mail palette, choose **Sign out**, then confirm. The app stops sync, removes its
  device credential and hides the mailbox. Cached mail, drafts and pending work remain
  on disk for this account and can resume after signing back in. Sign-out leaves Google's
  account authorization in place. Manage that authorization separately in Google settings.
- An existing cache with mail or drafts and no account owner stays unassigned. Explicit
  offline fixture mode bypasses account checks, the browser and the credential store.

## Settings (M5)

From the mailbox or reader in Normal mode, choose **Settings** or press **⌘,**.
Select **Appearance** with `[` or **Mail** with `]`. Use ↑ and ↓ or j and k to move
between rows, and ← and → or h and l to choose. Tab and Shift-Tab cycle through
both tabs. Click a value or type digits on a numeric row. Press r to reset the
current tab. Enter saves both tabs and Escape cancels all edits.

In the packaged app, choose **Mail → Default email app → Make default** or
press Space on that row. This asks macOS to open email links in rune-mail.
The change is independent of Save, Cancel and Reset. An email link opens a draft
for review. In All accounts, choose a sender first. If another draft or dialog
is open, finish it and follow the link again.

Appearance changes preview immediately. Saving Mail applies notifications and the
undo delay for future sends. A running sync worker uses the new history window
on its next start. Changing this window does not trigger a full sync.

Saving merges changed fields into the current settings file, preserving unrelated
entries and comments. The app creates missing directories and replaces the file atomically.
A malformed file, symlink or write error leaves the dialog open to retry or cancel.
Offline fixtures without an explicit settings path offer **Apply for session**.

The app reads optional `~/.config/rune-mail/settings.toml` once at startup. Set
`RUNE_MAIL_SETTINGS` to an absolute path to use a different file. Offline fixtures use
defaults unless that override is set. Settings and keyboard bindings use separate files.

```toml
send_undo_seconds = 10
theme = "system"
density = "comfortable"
accent = "indigo"
initials = true
cache_days = 30
notifications = true
```

- `send_undo_seconds` accepts integers from 0 to 300. Zero adds no undo delay. The setting
  applies to newly queued sends after startup and reconnect. Existing outbox deadlines
  stay as recorded.
- `theme` accepts `system`, `light` and `dark`. The app and HTML reader share the selected
  appearance.
- `accent` accepts `indigo`, `jade`, `rose` and `ocean` for native controls and selection.
- `initials` toggles colored sender monograms in mailbox and search lists.
- `density` accepts `comfortable` (64-point rows) and `compact` (50-point rows with
  two lines). It applies to mailbox and search lists and their keyboard paging.
- `notifications` defaults to `true`. A saved `false` keeps alerts off. Launch with `just run` or the packaged app for macOS permission. The first request prompts you. If you previously denied permission, choose **On** under **Settings → Mail** to open macOS notification settings. When switching from Off, save first. Alerts show only the count of new unread Inbox messages while the app is inactive. Offline demos and standalone binaries skip notifications.
- `cache_days` accepts integers from 1 to 3650. It sets the Gmail listing window for the
  initial sync and a full resync. Existing cached mail, drafts and pending work remain
  on disk when the window shrinks. Normal sync still reconciles mail deleted on Gmail.

Missing files use defaults. An invalid field uses its default while valid fields apply.
A TOML syntax or file-read error falls back to defaults. Diagnostics describe supported
fields and values without echoing file contents.

## Release performance measurements

Use a generated fixture under `target/tmp` and a tooling release binary. The measurement
script sets offline mode and writes its traces and timing logs in a fresh report directory.

```sh
export CARGO_TARGET_DIR="$PWD/target/cx" TMPDIR="$PWD/target/tmp/m5d"
mkdir -p "$TMPDIR"
cargo build --release -p app --features tooling
"$CARGO_TARGET_DIR/release/make-fixture" "$TMPDIR/100k.db" --threads 100000
python3 crates/app/tools/measure.py "$CARGO_TARGET_DIR/release/rune-mail" "$TMPDIR/100k.db" "$TMPDIR"
RUNE_MAIL_PERF_DB="$TMPDIR/100k.db" cargo test --release -p app --test perf -- --ignored --nocapture
```

The measurements report offscreen time to readable pixels, scripted frame CPU and process
resident size separately from reducer time. Use the same fixture for comparisons. Windowless
results leave physical input-to-display latency to a real-window measurement.

## Received attachments

In a thread, press `A` or click the attachment count above the reader. The list
includes files from cached messages, in message order. Move with `j`/`k` or
the arrow keys. Press Enter or Space for Quick Look (PDF, PNG, JPEG or UTF-8
text with a matching extension). Press `s` to save a file to Downloads.
Duplicate names get numbered suffixes. Escape returns to the reader.

The worker uses the selected account's local raw message. It marks files with
macOS quarantine before publishing them. Quick Look uses a private temporary
directory for the life of the preview. Closing the picker cancels a preview.
An explicitly requested save continues after the picker closes.

## Sending files

In the composer choose **Attach files…** or press ⇧⌘A. Select regular files
(up to 100 and 20 MiB combined). The composer shows their names and sizes.
Click **Remove** or use ⌘K, search for “Remove file”, select a numbered entry
with the arrow keys and press Enter. Duplicate names remain separate.

The app reads the whole selection in the background. A failed selection adds
nothing. Wait for loading to finish before sending or closing the draft.
Each saved draft contains its own copy of the selected bytes. A forward
includes the original message's visible files when all are available.
Replies start without attachments. Verify the list before sending.
