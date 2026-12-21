# M2 slice A — mail-core write operations: handoff

Status: complete. Everything in docs/M2.md slice A is implemented and green.
Nothing outside `crates/mail-core` was touched; no new dependencies, so
Cargo.lock is unchanged. No git state was changed (the repo has no commits;
I only ran read-only git commands).

## Public API added (all additive; every existing item unchanged)

- `mail_core::ops` (new module), re-exported at the root as `mail_core::{Op, GroupId}`:
  - `Op`: `Archive`, `MoveToInbox`, `Trash`, `Untrash`, `Star`, `Unstar`,
    `Read`, `Unread`, `AddLabel { thread, label }`, `RemoveLabel { thread, label }`
    (all take `thread: String`). Thread-level, no permanent deletes. Star and
    unread target the thread's **last** message (resolved at apply time, stored
    in the row); trash also drops INBOX locally, as Gmail does; untrash does not
    restore INBOX, as Gmail does not.
  - `GroupId(pub u64)` — one id per `apply` call (a visual selection = one group).
    Allocated from an in-process counter seeded at spawn from a persisted
    high-water mark (`sync_state['op_group']`), so ids never rewind across restarts.
  - `Kind` (row kinds incl. `Restore`), `PendingOp`, `PendingMsg` (serde).
- `CoreHandle::apply(ops: Vec<Op>) -> GroupId` — non-blocking. Applies every op
  locally in **one** transaction (labels, thread summaries, unread counts; FTS
  untouched), records the group in `pending_ops` with the exact previous label
  set of each touched message, emits one `ThreadsChanged { ids, full_reload: false }`
  plus `OpsPending(n)` after the commit, then wakes the sender. Ops on threads
  unknown locally are skipped (nothing to show, revert or send).
- `CoreHandle::undo(group: GroupId) -> GroupId` — non-blocking. Unsent rows are
  reverted locally (exact recorded bases, unwound in reverse id order); sent rows
  are replaced by **one restore row per thread** whose per-message target is the
  base recorded by the group's earliest op touching that message (the state
  before the group). Returns the undo group's own id (what an `OpFailed` about
  the undo itself would carry). Undo of an undo is not supported; a group whose
  rows sync has already confirmed (dropped from the table) undoes to nothing.
- `Event::OpFailed { group: GroupId, thread: String, reason: String }` — a
  permanent (non-retryable) 4xx: the op was reverted locally first; re-read the
  thread, show a notice, drop the undo toast for the group.
- `Event::OpsPending(usize)` — rows recorded but not yet confirmed by sync.
  Emitted after every write that changes the count (apply, undo, permanent
  failure, sync-pass drops). First sighting of 0 is silent (baseline).
- `GmailClient`: `modify_thread(id, add, remove)`, `trash_thread`,
  `untrash_thread`, `modify_message(id, add, remove)` (all through the shared
  retry/401/rate-limiter path, quota cost 5 units each), plus
  `with_limiter_rate(f64)` (test hook for pacing; production default unchanged).
- `Store` (writer side): `apply_ops`, `undo_ops`, `confirm_op`, `fail_op`,
  `mark_pending_sent`, `requeue_op`, `clear_pending_inflight`,
  `next_pending_op`, `pending_count` (also works on the read-only connection),
  `op_group_next`; report types `ApplyReport`, `UndoReport`, `ConfirmReport`,
  `FailedOp`. `Store::reset` now also clears `pending_ops`.

## Schema v2 (append-only; v1 untouched and still pinned)

`MIGRATIONS[1]` adds one table, `pending_ops`:

- `id INTEGER PRIMARY KEY` (send order), `group_id`, `kind` (string), `thread_id`,
  `target_id` (star/unread message), `label` (add/remove label), `sent`
  (1 while the request is in flight; cleared on retryable failure and at startup —
  sends are idempotent, a crashed flight simply re-sends), and `messages`: JSON
  `[{id, base: [labels], target: null|[labels]}]` — `base` is the exact label set
  of each touched message **before** the op, refreshed by every rebase; `target`
  is only set on `restore` rows.
- Indexes: `pending_ops_group(group_id)`, `pending_ops_head(sent, id)`,
  `pending_ops_thread(thread_id, id)`.
- Pinned by `store::tests::v2_schema_is_pinned` against
  `src/schema_v2.snapshot` (regenerate with `UPDATE_SCHEMA_SNAPSHOT=1`, same
  workflow as v1). The v1 snapshot test is unchanged and regenerates byte-identical.

## How sync rebase works

Every server-state write funnels through a `Store` method, and the rebase runs
**in the same transaction**:

- `upsert_thread` (full sync write / full resync / refetch): labels are replaced
  wholesale by the server state, then the pending rows of that thread are
  replayed on top (`Flavor::Sync`).
- `apply_label_change` (history label delta — a *partial* write): first the
  thread's pending effects are **unwound** (reverse id order, labels := recorded
  base), then the delta lands on the server state, then the replay walk.
- `confirm_op` (a 2xx response): `threads.*` responses are full writes (all
  message labels set directly, `Flavor::Confirm`); `messages.modify` responses
  are partial (unwind first). The confirmed row **stays** so undo can still
  invert it, until a later sync write sees its effect.
- `fail_op` / `undo_ops`: unwind (exact bases) → delete the row(s) → replay walk
  over the remaining rows. `undo_ops` additionally creates restore rows last,
  with `base` = the labels captured *before* the unwind (the state the server is
  in — the op was sent) and `target` = the recorded previous labels, so the
  restore's per-message diff is never empty and always correctly directed.

The replay walk, in id order: a row whose effect the server state already shows
is **superseded and dropped** (at `Flavor::Sync` a confirmed row drops too — its
effect is now "seen or superseded by sync", exactly the M2 rule; at
`Flavor::Confirm` a confirmed user row stays for undo). Otherwise its recorded
base is refreshed to the current state and its effect is re-applied (restore
rows: labels := target). A **sent restore row supersedes every earlier row on
its thread** (its diff was recorded on top of them; undo of an undo is not
supported, so nothing may resurrect them).

The sender (a `supervised` task in the actor, aborted at shutdown) picks the
head unsent row per thread (`next_pending_op`: lowest unsent id with no earlier
unsent row on that thread — confirmed rows must not block their thread), marks
it `sent`, sends through the shared limiter, and confirms. Retryable errors
(network, 429/5xx, 403 rate-limit, internal) requeue with backoff
(500 ms doubling to 32 s; the Gmail client already burns its per-call retry
budget first). 401 goes through the client's token refresh path; a persistent
401 becomes `Error::Auth` → `AuthRequired` + requeue. Other 4xx → `fail_op` +
`OpFailed`. A panic in a send step is contained (`supervised`) and requeued.

## Tests (all against the fake Gmail server + temp SQLite, as required)

New: 12 store-level unit tests (schema v2 pin, apply/undo/restore/rebase/
fail/moot/inflight/counter) and 20 integration tests in `tests/ops.rs`:
each op (10, star/unread explicitly on the last message of a 2-message thread),
a group over three threads, per-thread send order, offline queue + restart +
retry + sync confirmation, permanent failure revert + `OpFailed`, undo before
send (no Gmail call, deterministic via a delayed mock), undo after send (exact
per-message restore via `messages.modify`), sync arriving with an op pending
(rebase never shows it undone), sync confirming (queue drains to
`OpsPending(0)`), 5xx retry, auth dead end (op stays queued), rate limiting
(pacing observed via `with_limiter_rate`), and sync-state events undisturbed.

The fake server gained: `thread_modify`, `thread_trash`, `thread_untrash`,
`message_modify` (all with delay support), `op_fail` (error injection), and
`posts` (call recording of POST bodies in order).

Counts (same numbers on 3 consecutive full runs):
- lib (store + schema): **65 passed**, 1 ignored (pre-existing `search_bench`)
- tests/core.rs: **16 passed** (unchanged)
- tests/ops.rs: **20 passed** (new)
- tests/sync.rs: **23 passed** (unchanged)
- Total: **124 passed, 0 failed** per run; suite runtime ~5.5 s.

## Exact commands run (from the project root) and results

```
CARGO_TARGET_DIR=/Users/thomasdeconinck/Projects/perso/rune-mail/target/mail-core cargo check -p mail-core --all-targets   # clean
cargo fmt -p mail-core                                       # applied
cargo fmt -p mail-core -- --check                            # clean
CARGO_TARGET_DIR=... cargo clippy -p mail-core --all-targets -- -D warnings   # 0 warnings/errors
UPDATE_SCHEMA_SNAPSHOT=1 CARGO_TARGET_DIR=... cargo test -p mail-core --lib schema   # writes both snapshots, panics by design; v1 byte-identical
CARGO_TARGET_DIR=... cargo test -p mail-core                 # run 3×: 124 passed each time
CARGO_TARGET_DIR=... cargo check -p app                     # read-only diagnostic (see below)
```

## Files changed (all under crates/mail-core)

- `src/ops.rs` (new): `Op`, `GroupId`, `Kind`, `PendingOp`/`PendingMsg`, label
  effects, supersession checks, the op→Gmail-call mapping (`send_op`).
- `src/store.rs`: migration v2, the pending-op methods, unwind/replay-walk
  rebase, integration into `upsert_thread` / `apply_label_change` / `reset`,
  12 new unit tests, snapshot test helper shared by v1/v2 pins.
- `src/actor.rs`: `Event::OpFailed`/`OpsPending`, `Command::Apply`/`Undo`,
  `CoreHandle::apply`/`undo` + group counter, the sender task, startup
  in-flight clearing, post-sync `OpsPending` reconciliation, sender abort.
- `src/gmail.rs`: shared GET/POST request core, the four write methods,
  `COST_MODIFY`, `with_limiter_rate`.
- `src/lib.rs`: `pub mod ops` + re-exports.
- `src/bin/rmail.rs`: match arms for the two new events.
- `src/schema_v2.snapshot` (new, generated).
- `tests/fake/mod.rs`: write-op mocks, error injection, POST call recording.
- `tests/ops.rs` (new): the integration suite.
- `README.md`: the new API documented in "Using mail-core from the app" and the
  events list updated.

## Outside crates/mail-core — what I need but did not touch

`crates/app` matches `Event` exhaustively in `crates/app/src/reduce.rs`
(`apply_events`). Because the two new variants must be handled there, a
read-only diagnostic was run to confirm the exact state of affairs:

```
CARGO_TARGET_DIR=/Users/thomasdeconinck/Projects/perso/rune-mail/target/mail-core cargo check -p app
# Finished `dev` profile … in 37.13s  (clean)
```

The app side already carries an interim arm
(`Event::OpFailed { .. } | Event::OpsPending(_) => {}`, reduce.rs:844), so the
whole workspace compiles against the new API as of this handoff. Slice B should
turn that arm into the real behavior: on `OpFailed { group, thread, reason }`
show a failure notice, re-read `thread`, drop the undo toast for `group`; on
`OpsPending(n)` drive the status line; wire `CoreHandle::apply`/`undo` to the
bindings. `mail-core`'s own exhaustive matcher (the `rmail` bin) was updated
in-crate. No app file was modified by me.

## Risks and deviations from docs/M2.md

1. **Undo window**: a confirmed op stays undoable only until a sync pass writes
   its thread (in production ≤ one 30 s poll after the action). That is the
   literal M2 rule ("leaves the table once Gmail confirmed it and its effect
   was seen or superseded by sync") but means `u` on a stale group is a silent
   no-op. The README says so; the toast should target the last group.
2. **Undo across a restart**: `sent` flags are cleared at startup (a crashed
   in-flight send must be re-sent; sends are idempotent), so ops sent before
   the restart are treated as unsent and undo reverts them locally without an
   inverse; the next sync restores server truth. Rare, accepted.
3. **`OpsPending` counts rows awaiting sync confirmation**, not just unsent
   ones: after a successful action the status line shows 1 until the next poll
   confirms — "not yet verified against server", by design.
4. **One sequential sender**: per-thread order is trivially kept, but a hung
   connection (offline, ~15 s connect timeout ×2 + backoff) delays other
   threads' ops. Per-thread concurrency is a possible later improvement.
5. **Interleavings**: undoing an older group while newer ops on the same thread
   are still queued is handled consistently (rebase refresh, sent-restore
   supersedes earlier rows), but the ops are not independent in that case —
   the spec requires one undo group per user action, not OT.
6. **Ops on locally unknown threads are skipped** rather than sent to 404 and
   failed with a notice: there is nothing to revert or re-read, so an
   `OpFailed` would be noise.
7. `with_limiter_rate` is a new public builder on `GmailClient`, used only by
   tests to make pacing observable; production keeps the Gmail default.
8. Quota costs for the write calls are set to 5 units each (Gmail docs:
   threads/messages modify/trash/untrash are 5).
