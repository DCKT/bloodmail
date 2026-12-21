# Task: rune-mail M3 slice A (mail-core: compose, drafts, send with undo)

You are an implementer on rune-mail, a keyboard-first Gmail desktop client in Rust (macOS). Project root: /Users/thomasdeconinck/Projects/perso/rune-mail (Cargo workspace, members crates/*, toolchain 1.99.1 via rust-toolchain.toml, edition 2024).

Read first, fully:
- docs/M3.md: your task is slice "A. mail-core". Implement exactly that.
- docs/M2.md (slice A: the write-op queue, its states, retry and sync rules; reuse its patterns for drafts sync and the outbox), docs/DESIGN.md (architecture, sync, store).
- crates/mail-core/README.md ("Using mail-core from the app", event contract: events are re-read hints sent after commit; `Stopped` is last).
- crates/mail-core/src: actor.rs (Core, CoreHandle, single-writer actor, sender task), store/ (mod.rs schema + migrations, append-only, pinned snapshot tests; pending.rs), ops.rs, sync.rs, gmail.rs (client, shared rate limiter, retries, 401 refresh), mime.rs (parsing), error.rs; tests/{core.rs, sync.rs, ops.rs, fake/} (the fake Gmail server).

Coordination
- Another agent is finishing a small task in crates/mail-core right now (lint fixes in crates/mail-core/tests/ops.rs, formatting, and the crates/mail-core/README.md op docs). Do NOT edit crates/mail-core/README.md or crates/mail-core/tests/ops.rs. Put your README text in your handoff (I'll have you add it later). Expect `cargo fmt` to touch files around you; that's fine.
- The latest schema migration is v3. Add v4 (append-only) with a pinned v4 snapshot test; never edit v1-v3 or their snapshots.

Rules
- Edit only crates/mail-core (new modules and tests are welcome; additive changes to existing files; keep every existing public API working: crates/app depends on it). Cargo.lock may change if you add a crate (e.g. for MIME building, prefer small well-known crates, or write it by hand).
- Build and test ONLY with `CARGO_TARGET_DIR=/Users/thomasdeconinck/Projects/perso/rune-mail/target/cx` (absolute path; run cargo from the project root). Never build into ./target or any other target directory. Disk space is limited (about 30 GB free): no other target directories.
- NEVER touch the user's real data: never open ~/Library/Application Support/rune-mail, no Keychain, no real network, never send real email, never run the `rmail` binary against a real account. Tests use temp dirs and the local fake Gmail server only.
- No git commands that change anything (no commit, add, stash, checkout, reset). No global installs or config changes.
- Temp files only under target/tmp/m3a/.
- Comments only where the why is non-obvious.

Done when
- Everything in docs/M3.md slice A is implemented with the tests it lists, passing against the fake Gmail server (extend the fake: drafts.create/update/delete/send/list, messages.send, history records for drafts, error injection, call recording).
- `cargo fmt -p mail-core`, `CARGO_TARGET_DIR=/Users/thomasdeconinck/Projects/perso/rune-mail/target/cx cargo clippy -p mail-core --all-targets -- -D warnings`, and `CARGO_TARGET_DIR=/Users/thomasdeconinck/Projects/perso/rune-mail/target/cx cargo test -p mail-core` (3 consecutive runs) are green, and `CARGO_TARGET_DIR=/Users/thomasdeconinck/Projects/perso/rune-mail/target/cx cargo check -p app` still compiles (add a no-op match arm in crates/app/src/reduce.rs for new Event variants if needed; that is the only crates/app change allowed).

Handoff: write a concise report to docs/agents/handoffs/m3a.md: public API added, schema v4, how draft sync and the outbox work (states, retries, restart), the test list and counts, exact commands and results, files changed, README text to add, deviations and risks. Then print "M3A DONE" as your last line.
