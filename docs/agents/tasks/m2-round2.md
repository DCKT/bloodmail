# M2 review round 2

Follow AGENTS.md, docs/M2.md and the crate READMEs. Sol implements, parent reviews. Scope is mail-core, app and the handoff. Keep all existing migrations and snapshots intact. Use target/cx. Leave loopback runs to reviewer.

## Core

Port the four failing probe_ tests from target/tmp/m2-review/ws/crates/mail-core/tests/review_store.rs. They all failed on the pre-fix tree.

- Blocker. Archive, confirm, sync through confirmation, undo within 60 seconds. Local INBOX returns but there is no inverse to send. Track sent effects independently of pending row lifetime, including mixed queued and confirmed groups. Exclude failed or moot effects. Avoid undoing unrelated changes.
- Major. Fail the inverse after confirmed archive. Local INBOX incorrectly remains. Record pre-inverse bases and preserve other successful messages.
- Major. Replay a pending archive over a server change adding STARRED and removing INBOX, then fail archive. Stale base restores INBOX and loses STARRED. Persist refreshed bases even for no-op effects.
- Major. Queue archive then read, cancel archive then fail read. INBOX disappears again. Unwind and rebase remaining operations when cancelling.
- Major. v2 restore rows are copied verbatim but Kind::parse rejects restore, blocking the queue. Exercise upgrade from populated v2 including restore, convert to supported per-message deltas safely. Avoid quadratic undo log grouping over large selections.

## App

- Count beyond the loaded window can replace it before collecting ids and silently skip the first targets. Collect the whole range in order, clamp to total, honor counts for label and move too.
- Visual highlight adds win.base twice to an off-window anchor. Use absolute indexes consistently and avoid rank queries per rendered row.
- Two actions then u u should undo both groups in reverse order. A single toast loses the earlier group. Keep bounded undo history independent of the toast and handle fast undo before writer commit, expiry and failed groups.

Add regression tests, update READMEs and write docs/agents/handoffs/m2-round2.md with verdict per issue, files, risks and results. Run fmt check, workspace clippy all targets -D warnings, mail-core lib and review_store, app tests. Reviewer runs full mail-core x3. End with M2-ROUND2 DONE.

## Additional reviewer reproductions

- Blocker. Pick queued Trash, undo before marking it in flight, then queue Read. SQLite reuses the deleted id. Marking the old id succeeds, so the sender sends Trash and confirms Read. Regression in target/tmp/m2-review/aba-full.rs. Guarantee safe identity across selection, marking and completion.
- A backed-off head with another queued operation for the same thread makes next_due_ms return zero. Apply the same head predicate as next_pending_op to avoid waking every millisecond.
- On 1,000 fixture threads, 200jVG fails to highlight the penultimate row. On 500 threads, 400a reports only 51 archived. On 12 threads, 3t picks only one. Avoid cloning every selected id for each picker row on every filter edit.
- The four initial store reproductions are also saved separately in target/tmp/m2-review/probes.rs.
