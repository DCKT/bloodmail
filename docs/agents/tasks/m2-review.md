# Review brief: M2 (slices A + B), adversarial pass

For the reviewer (an Opus subagent or equivalent). Read-only on the repo: put repro tests in a copy (e.g. `cp -R crates Cargo.* rust-toolchain.toml target/tmp/m2-review/ws/`) and build with `CARGO_TARGET_DIR=$PWD/target/oc`. Follow AGENTS.md hard rules.

Read: AGENTS.md, docs/M2.md, docs/agents/tasks/m2a-fix.md (round 1 findings), docs/agents/handoffs/m2a.md, m2a-fix.md, m2b.md, crates/mail-core/README.md, crates/app/README.md ("Acting on mail").

Check:
1. Round 1: every finding in m2a-fix.md is fixed; `tests/review_store.rs` and `tests/review_actor.rs` assert the correct behaviour and pass. Look for regressions the fixes introduced (migration v3 from real v2 rows, undo log expiry, per-thread scheduler fairness and wake, permanent-failure cap, batchModify over recorded ids, 404 = moot, label validation).
2. Sync invariants: a pending change is never shown undone; confirmed ops never re-sent; no zombie rows; restart in every op state.
3. App slice B: one `apply` per user action; counts, visual range and gmail marks target the right threads (ids stable across `ThreadsChanged`); auto-advance in the reader; the toast vs the 60 s undo window and `Undone { ok }`; `u u`; mixed toggles in a selection; offline refusal; the label picker (fuzzy, Enter interception, focus/mode); key repeat on destructive actions.
4. Performance: no O(N) work per key on large selections; store reads per action.
5. Tests: what is missing or does not test what it claims.

Report: verdict (ready / not ready), blockers, majors, minors, each with a concrete repro (input → wrong output) and the fix; what you checked and found correct. Fixes go to the implementer as a new task file.
