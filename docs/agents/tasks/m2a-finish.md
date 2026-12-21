# Task: finish M2 slice A (mail-core write ops), review round 1 fixes

Read first: AGENTS.md (rules, commands), docs/M2.md slice A (the spec), docs/agents/tasks/m2a-fix.md (the review findings and the fix list), crates/mail-core/README.md.

State: the fixes in docs/agents/tasks/m2a-fix.md were implemented (op states queued/in-flight/confirmed, migration v3 + pinned snapshot, undo by delta with a 60 s log, `Store::undoable`, `Event::Undone`, per-thread scheduling, store code in `src/store/pending.rs`, reviewer repros in `tests/review_store.rs` and `tests/review_actor.rs`, app wired to `Undone`). The implementer was cut off before the end. Since then, M3 slice A added drafts/outbox code and migration v4 in crates/mail-core: keep it working.

Do:
1. Fix the 2 clippy errors in `crates/mail-core/tests/ops.rs`: unused `seen` (around line 206), collapsible `if` (around line 929).
2. Investigate the flaky `op_add_label_and_remove_label_use_batch_modify` (`tests/ops.rs`, around line 544): once in 3 runs, the first request after restart had an empty `removeLabelIds` instead of `Label_1`. Suspected: the test stops the core right after the fake server records the add, before the writer records the confirmation, so the add is replayed at restart. Decide whether this is a test race (fix the test: wait for the confirmation) or a product bug (a confirmed op replayed after restart: fix the code). Explain which in the handoff.
3. Bring `crates/mail-core/README.md` up to date: op states, sync rule, undo window and delta inverse, `Event::Undone`, `Store::undoable`, per-thread retries, quota costs used.
4. `cargo fmt --all`.

Scope: crates/mail-core only (tests, README, code if item 2 is a product bug).

Done when (with `CARGO_TARGET_DIR=$PWD/target/cx`): `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test -p mail-core` 3 consecutive green runs (if your sandbox blocks the loopback listener, say so and leave the runs to the reviewer), `cargo test -p app` green.

Handoff: docs/agents/handoffs/m2a-fix.md: per item what changed, the flaky-test verdict with evidence, files changed, commands and results, risks. Last line of your output: `M2A-FIX DONE`.
