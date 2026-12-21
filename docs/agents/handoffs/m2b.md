# M2 slice B — app: act on mail: handoff

Status: complete. Everything in the m2b task is implemented and green. Only
`crates/app` was edited, plus the one allowed `crates/mail-core` change
(the spam op). `crates/keymap` needed nothing: every binding the task names
already exists in the presets (vim `a`/`dd`/`!`/`s`/`m`/`t`/`M`/`u`/`x`/`V`/`v`,
gmail `e`/`#`/`!`/`s`/`I`/`U`/`l`/`v`/`z`/`x`) — no missing bindings to report.
No git state was changed; the default `./target` was never built into and
never touched.

## What was built, per task item

1. **Actions** (`reduce.rs`): `archive`, `trash`, `spam`, `star` (toggle),
   `toggle_read` (toggle), `mark_read`, `mark_unread`, `label`, `move` act on
   the selected thread (list), the open thread (reader), a vim count
   (`3a` = the selected thread and the next two, list only), the visual range,
   or the gmail marked set. Each action is exactly one
   `CoreHandle::apply(ops)` call = one undo group, recorded in a `Toast`
   (group, verb, infinitive, thread count, time). Toggles read current state:
   unread from the reader detail/window row, starred/spammed from the
   thread's labels (one store read per target — summaries carry no labels).
   Destructive actions already ignore key repeat via the existing
   `is_destructive` list. Auto-advance: after archive/trash/spam/move in the
   reader the next thread opens in the same key press (the prefetched document
   makes it instant); past the last thread the app returns to the list.
2. **Spam op (mail-core, the only change there)**: `Op::Spam`
   (threads.modify add SPAM remove INBOX) and `Op::NotSpam` (the reverse),
   following the existing op pattern (`Kind`, effects, presence checks, send
   mapping); two new tests in `crates/mail-core/tests/ops.rs` assert the
   calls, the bodies, and the local label effects.
3. **Visual selection**: `V`/`v` enters `Mode::Visual` anchored at the
   selected thread id; `j`/`k`, counts, `gg`, `G` move the head (the existing
   selection machinery) and the range is anchor..head by listing index.
   Range rows show `▶` in the list (a `rowmark-{id}` element), the selection
   keeps its stronger highlight. An action applies to the range, returns to
   Normal and clears the anchor; `Esc`/`V`/`v` cancels without applying.
   Gmail `x` toggles the selected thread into a marked set (`✓` rows); list
   actions apply to the marked set when non-empty (in listing order) and
   clear it; offline they keep the marks. Everything is keyed by thread id,
   stable across `ThreadsChanged`.
4. **Undo**: the status area shows "{Verb} {n} · {u|z} to undo" for ~8 s
   (`TOAST_MS`, per preset key); the poll arms a wake for the expiry so it
   leaves without interaction. `u`/`z` calls `CoreHandle::undo(last group)`
   and clears the toast; it keeps working past the 8 s until a sync pass
   confirms the group. `OpFailed { group, .. }` for that group becomes
   "Could not {infinitive}: {reason}", drops the toast, and the thread
   reappears through the preceding `ThreadsChanged`; a failure of the undo
   itself is "Could not undo: {reason}"; anything else is a generic notice.
   `OpsPending(n)` shows "n pending" in the status line (`status-ops`).
5. **Label picker** (`t`/`M`, and `:label Name` / `:move Name` from the
   command line): a modal overlay over the account's labels — user labels
   plus STARRED and IMPORTANT, from the read-only store — fuzzy-filtered
   (case-insensitive subsequence, prefix/contiguity scoring, best first,
   highlighted). Insert mode while open; the mode follows focus exactly like
   the command line (`FocusPicker` → `focus_when_shown("label-filter")`,
   focus loss closes). Enter applies the best match, Esc cancels, a click
   applies that row. Move = add the label + archive (and auto-advance in the
   reader). No match: "no label matches" notice.
6. **Offline/no-core**: actions and undo show "actions unavailable offline"
   and change nothing (the DB untouched, no ops, no toast); visual selection,
   marking and the picker still work for testing.

## Files changed

- `crates/app/src/state.rs`: `Visual`, `Pick`, `Picker`, `Toast`, `TOAST_MS`,
  the new `State` fields (`visual`, `marked`, `picker`, `toast`,
  `undo_group`, `ops_pending`).
- `crates/app/src/reduce.rs`: the triage machinery (targets, op building,
  toggles, record/undo, auto-advance), the picker (open/close/confirm,
  fuzzy), visual/marks, the new action arms, `ExitMode` for Visual and the
  picker, Enter interception in `handle_key` (insert mode has no Confirm
  binding and `crates/keymap` is off-limits), the `OpFailed`/`OpsPending`
  event arms, `Effect::FocusPicker`, status helpers (`toast_text`,
  `toast_end_ms`, `ops_text`, `visual_row`, `picker_rows`),
  `Command::Label`/`Command::Move` wiring.
- `crates/app/src/keys.rs`: `FocusPicker` handling; the poll wake covers the
  toast expiry (and returns a redraw when it passes).
- `crates/app/src/view.rs`: the row marker (`▶`/`✓`, memo version extended),
  the toast in the status notice slot (link confirm still wins), the
  `status-ops` element, the picker overlay.
- `crates/app/src/help.rs`: the M2 actions are available now.
- `crates/app/src/fixture.rs`: pickable labels (Work, Travel, Receipts,
  Mailing lists + Starred/Important) in the fixture.
- `crates/app/README.md`: the "Acting on mail (M2)" section.
- `crates/app/tests/act.rs` (new): 19 reducer tests.
- `crates/app/tests/reduce.rs`, `tests/headless.rs`: the old "not available
  yet (M2)" assertions updated; 3 new headless tests.
- `crates/app/scripts/visual.json`, `marks.json`, `picker.json` (new).
- `crates/mail-core/src/ops.rs`, `tests/ops.rs`, `README.md`: `Spam`/`NotSpam`.

## Tests and counts (all windowless, offline, temp dirs; green on repeated runs)

- `cargo test -p app`: **124 passed** — lib 18, `tests/act.rs` 19 (new),
  `tests/headless.rs` 18 (3 new), `tests/reduce.rs` 29 (1 updated),
  `tests/web.rs` 39, `tests/webkit.rs` 1 (the windowless WebKit self-test,
  ~22 s, 39 internal checks all PASS); `tests/perf.rs` stays ignored
  (pre-existing). Run 3× (two full + one act/headless pass), all green.
- `cargo test -p mail-core`: **126 passed** — lib 65 (incl. the pinned v1/v2
  schema snapshots), core 16, ops 22 (2 new spam tests), sync 23; the
  pre-existing `search_bench` stays ignored. Run 2×, all green.
- `tests/act.rs` covers: optimistic apply visible immediately with a real
  core on a refused port; counts; auto-advance (middle and last thread,
  reader counts ignored); spam; star toggle; read toggle (unread back on the
  last message); the visual range (apply + Esc); the gmail marked set
  (apply, clear, unmark, `z` toast); `OpFailed` notice + toast drop + undo
  failure notice; `OpsPending` status text; toast expiry vs undo still
  working; offline refusal with visual/picker intact; picker apply (label),
  move (label + archive + advance); `:label`/`:move`; nothing-to-undo;
  destructive key repeat ignored; the fuzzy filter.
- Headless scripts: visual range highlight (`▶`) and Esc; gmail `x` marks
  (`✓`) with a written `preset = "gmail"` keys file; picker open/filter/
  Enter-refused/Esc/no-match; the offline notice (the `m2.json` script is
  unchanged — its test now expects the offline notice).

## Exact commands and results (from the project root)

```
CARGO_TARGET_DIR=.../target/oc cargo check -p mail-core --all-targets      # clean
CARGO_TARGET_DIR=.../target/oc cargo test -p mail-core --test ops          # 22 passed
CARGO_TARGET_DIR=.../target/oc cargo check -p app --all-targets           # clean
CARGO_TARGET_DIR=.../target/oc cargo test -p app --test act               # 19 passed
CARGO_TARGET_DIR=.../target/oc cargo test -p app --test headless          # 18 passed
cargo fmt --all                                                            # applied; --check clean
CARGO_TARGET_DIR=.../target/oc cargo clippy --workspace --all-targets -- -D warnings   # 0 warnings
CARGO_TARGET_DIR=.../target/oc cargo test -p app                          # 124 passed, 3 runs
CARGO_TARGET_DIR=.../target/oc cargo test -p mail-core                     # 126 passed, 2 runs
```

## Deviations and risks

1. **Disk pressure**: the machine hit "No space left on device" during the
   build (99 % full). I removed only my own `target/mail-core` tree (4.4 GB,
   regenerable; slice A is handed off). `./target/release` and `./target/debug`
   were left untouched (the user may be running the app), as were other
   agents' trees (`target/app` 18 G, `target/html` 6.4 G, `target/review-c`
   8.2 G, `target/review-m2` 1.3 G). The disk is back at ~95 % — the next
   full build may need more cleanup by whoever owns those trees.
2. **Picker Enter**: intercepted in `handle_key` before the engine, because
   insert mode binds single keys only and `crates/keymap` must not change.
   The capture hook sees the key before the focused field, so this is exact;
   it is the same trick the help overlay already uses.
3. **Toast rendering** is reducer-tested (`toast_text`, expiry) rather than
   headless-scripted: triggering a real toast needs a core, and headless
   runs are offline by rule. The expiry wake in `keys::poll` was reworked
   once (the first version compared two reads of the same state and could
   never fire); it now redraws when the toast passes its time.
4. **Mixed toggles** (a set where some threads are starred and some not)
   apply the right op per thread but the toast names the first target's verb.
5. **Star/spam toggles** cost one `get_thread` per target (list summaries
   carry no labels); unread toggles read the window row or one id lookup.
   Fine for hand-sized sets; a cheap "labels of thread" store read would
   help very large marked sets later.
6. **Undo window**: `u` works past the 8 s toast, but once a sync pass has
   confirmed the group (per slice A: rows leave the table when sync sees the
   effect), the core's undo is a silent no-op. That is slice A's documented
   semantics, restated in the app README.
7. **Visual ranges wider than the loaded window** page rows on demand; a
   range over the whole inbox loads every row it spans (bounded by the
   mailbox). The per-row highlight falls back to one rank query only when
   the anchor sits outside the window.
8. `:label` / `:move` were wired beyond the letter of the task: the command
   parser already produced those commands, and they run through the same
   apply path as the picker (one group, same toast and failure handling).
