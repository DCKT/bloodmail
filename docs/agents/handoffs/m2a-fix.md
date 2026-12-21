# M2 slice A finish

- Cleaned up the unused undo-event result and collapsed the nested auth-event match in `crates/mail-core/tests/ops.rs`.
- The label test raced shutdown against confirmation. The sender marks a row in flight before awaiting the request. Wiremock records the request before the writer commits the confirmed state, and shutdown aborts the sender. Startup deliberately requeues only in-flight rows. The test now waits for the committed `confirmed` state in the fixture DB and leaves that row in place across restart. Its first POST after restart must still be the remove-label request.
- Updated `crates/mail-core/README.md` to document operation routing, persisted states, startup replay, per-thread retry, quota charges and sync confirmation. It also documents the 60-second inverse-delta log, `Store::undoable` and `Event::Undone`.

`cargo fmt --all`, `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed with `target/cx`. The reviewer owns the three full mail-core runs because the fake Gmail server needs loopback. The app tests before WebKit passed. The windowless WebKit child hit the harness’s 240-second timeout in the sandbox. The reviewer owns the full windowless run.
