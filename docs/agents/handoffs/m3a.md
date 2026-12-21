# M3 A — mail-core

## Public API and proposed README text

Use `mail_core::{Draft, DraftKind, Mailbox, SendId}`. Start with `Draft::new()`, `Draft::forward(&stored)`, or `Draft::reply(&stored, &raw, &own)?` / `Draft::reply_all(&stored, &raw, &own)?`. Load the body and `Store::get_raw` first. Supply the account and aliases as `&[&str]`. Recipients are `Vec<Mailbox>` with optional name and address. Use `"a@example.org".into()` for an unnamed mailbox. Preserve the local string id across edits. Replies carry Internet references and Gmail thread id. Forwards start a fresh conversation. `draft.mime(&from)?` renders plain text.

Debounce in the app, call `core.save_draft(draft)` on edits and `core.delete_draft(id)` on discard. Re-read `Store::list_drafts()` newest first on `Event::DraftsChanged`. Check `draft_conflict(&id)` and `draft_failure(&id)` for conflicts and errors. The writer commits locally before notification and uploads after two quiet seconds.

Stop any pending autosave before calling `let id = core.send(draft)`. Show undo until `Event::SendQueued { id, send_at }`'s deadline (Unix milliseconds, as is updated_at). Default delay is ten seconds. `core.set_send_delay(Duration)` applies to future sends. Use `core.cancel_send(id)` before the deadline. Restore countdowns from `Store::list_outbox()` tuples (SendId, send_at, Draft). Re-read on draft and send events. `Sent { id, thread }` completes the operation, and normal sync imports the sent message. `SendFailed { id, reason }` reports a permanent failure after restoration to drafts.

## Persistence and sync

- v4 appends a drafts table and partial due index. One row holds a JSON snapshot, local and Gmail ids, revision, timestamps, state, retry count, send id, conflict and failure. Account reset clears it. v1–3 unchanged.
- Dirty rows create or update. Delete hides the row until deletion succeeds (404 counts). Failed draft writes stay visible until edited. Revisions preserve edits made while a create is returning its remote id. The single sender and paginated drafts listing share a lock separate from local edits. Initial and incremental sync compare stable draft ids and changing message ids before advancing history. Only changed raw messages are fetched. Clean copies follow remote edits and deletions. Local pending changes win and record conflicts.
- Send moves the snapshot atomically to state send. Cancel restores dirty. Due rows remain durable during requests and resume at startup using their existing deadlines. A linked send submits the queued MIME to drafts.send, otherwise messages.send. Both include threadId when present. Successful sends drop the row. Retry uses Gmail's shared limiter, refresh and request retries plus M2 per-row backoff (500 ms to 32 s, ten attempts). Persistent auth errors signal AuthRequired and defer 30 s. Other permanent send errors restore dirty.
- Limits include plain text only (editing an imported rich draft can lose formatting or attachments), ASCII mailbox addresses, new imports defaulting to New with thread metadata retained, and one drafts listing per sync. A lost response or crash after Gmail acceptance can duplicate a create or direct send. Send retries reuse the same Message-ID. A successful send with undecodable response reports an empty thread id to avoid replay.

## Files

Under crates/mail-core, implementation in src/{lib,actor,actor/drafts,compose,gmail,sync,store/mod,store/drafts,bin/rmail}.rs, pin in src/schema_v4.snapshot, tests in tests/{drafts,fake/mod}.rs and tests/golden/reply.eml. Package formatting also touched tests/review_actor.rs. No dependency changes, README or tests/ops.rs edits, or Git mutations.

## Verification

Run from the workspace root with these exports. Tests used local listeners and temporary databases only. Sandbox denied the initial listener, so loopback tests ran with escalation.

```sh
export TMPDIR=target/tmp/m3a
export CARGO_NET_OFFLINE=true
export CARGO_TARGET_DIR=/Users/thomasdeconinck/Projects/perso/rune-mail/target/cx
cargo fmt -p mail-core
cargo clippy -p mail-core --all-targets -- -D warnings
cargo clippy -p mail-core --lib --bins --test drafts --test core --test sync --test review_actor --test review_store -- -D warnings
cargo test -p mail-core
cargo test -p mail-core
cargo test -p mail-core
cargo check -p app
```

12 new tests cover v4 pinning, builders and aliases, MIME golden round trip, folding and injection, edits during create, late undo and stale autosave plus reset, debounced CRUD with 429, remote update and conflict with linked send, remote deletion, undo across restart, overdue restart with 503 retry, and permanent failure restoration.

Formatting including --check and scoped Clippy passed. Two gates remain blocked.

- All-target Clippy fails in the reserved tests/ops.rs at 206 (unused seen) and 929 (collapsible if). The coordinating task assigns those fixes to another agent.
- App check fails with E0004 at crates/app/src/reduce.rs:1162. The direct instruction limits edits to mail-core, so I left the app untouched despite the task file's exception. The needed arm inside match ev is `Event::DraftsChanged | Event::SendQueued { .. } | Event::Sent { .. } | Event::SendFailed { .. } => {}`.

## Test results and remaining risk

Before the stop instruction, runs 1 and 2 passed with 164 passed, 1 ignored each (82 library, 16 core, 6 drafts, 24 ops, 3 review_actor, 10 review_store, 23 sync). Run 3 failed the existing op_add_label_and_remove_label_use_batch_modify at tests/ops.rs:544. The first request after restart had empty removeLabelIds instead of Label_1. Suspected race — the first core stops after the server records the add, potentially before local confirmation, allowing the add to replay on restart. No edits to that test. All 12 new tests passed.

The already-launched repeat loop had completed runs 4 and 5 successfully and started 6 at the last log check. No further loopback tests launched after the reviewer took over. Final three-run verification is left to the reviewer. Final sandbox-only reruns confirmed fmt exit 0, all-target Clippy and app check exit 101 as detailed above.
