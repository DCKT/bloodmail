# Task: rune-mail M2 slice A (mail-core write operations)

You are an implementer on rune-mail, a keyboard-first Gmail desktop client in Rust (macOS). Project root: /Users/thomasdeconinck/Projects/perso/rune-mail (Cargo workspace, members crates/*, toolchain 1.99.1 via rust-toolchain.toml, edition 2024).

Read first, fully:
- docs/M2.md: your task is slice "A. mail-core write operations". Implement exactly that.
- docs/DESIGN.md (architecture, sync, store sections).
- crates/mail-core/README.md, especially "Using mail-core from the app" and the event contract (events are re-read hints sent after commit; `Stopped` is last).
- crates/mail-core/src: actor.rs (Core, CoreHandle, single-writer actor, StoreHandle), store.rs (schema, migrations, append-only rule, `v1_schema_is_pinned` snapshot test with UPDATE_SCHEMA_SNAPSHOT), sync.rs (history and full sync, rate limiter, backoff, 401 handling), gmail.rs (client, rate limiting, Retry-After), error.rs, and tests/{core.rs,sync.rs,fake/} (the fake Gmail server used by tests).

Rules
- Only edit files under crates/mail-core (plus Cargo.lock if dependencies change). Another agent is editing crates/app right now; do not touch crates/app, crates/html, crates/keymap, crates/spike-html, docs/, or root files. If you need something outside crates/mail-core, stop and say so in your handoff.
- Keep every existing public API working: crates/app depends on it. Add, don't change. Migrations are append-only: add v2, never edit v1; add a pinned v2 schema snapshot test like the v1 one.
- Always build and test with `CARGO_TARGET_DIR=/Users/thomasdeconinck/Projects/perso/rune-mail/target/mail-core` (absolute path; run cargo from the project root).
- NEVER touch the user's real data: no access to ~/Library/Application Support/rune-mail, no Keychain, no real network. Never run the `rmail` binary against a real account. Tests use temp dirs and the local fake Gmail server only.
- No git commands that change anything (no commit, no add, no stash, no checkout). No cargo install, no global config changes.
- Temp files only under target/tmp/m2a/.
- Comments only where the why is non-obvious.

Done when
- Everything in docs/M2.md slice A is implemented with the tests it lists, passing against the fake Gmail server (extend the fake server as needed: threads.modify, threads.trash, threads.untrash, messages.modify, error injection, call recording).
- `cargo fmt -p mail-core`, `CARGO_TARGET_DIR=/Users/thomasdeconinck/Projects/perso/rune-mail/target/mail-core cargo clippy -p mail-core --all-targets -- -D warnings` and `CARGO_TARGET_DIR=/Users/thomasdeconinck/Projects/perso/rune-mail/target/mail-core cargo test -p mail-core` are all green; run the test suite 3 times to check it is not flaky.
- crates/mail-core/README.md documents the new API (Op, GroupId, apply, undo, OpFailed, OpsPending) in the "Using mail-core from the app" section.

Handoff: when done, write a concise report to docs/agents/handoffs/m2a.md with: the public API added, the schema v2 changes, how sync rebase works, the test list and counts, the exact commands you ran and their results, files changed, and any risks or deviations from docs/M2.md. Then print "M2A DONE" as your last line.
