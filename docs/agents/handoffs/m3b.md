# M3 slice B

- Composer uses the existing Vim and Gmail presets, including Vim `F` and Gmail `f`. It opens with To, Cc, Bcc, Subject and a plain-text body. Focus drives Insert mode. Tab and Shift-Tab cycle the five fields. Vim can leave a field for Normal mode and resume on the same field. Gmail Escape closes and keeps the draft. Replies preserve message references and put the caret above the quote. Forward opens in To.
- Autosave debounces for 500 ms and close/quit flush pending changes. Incomplete addresses survive autosave. Send validates the entire envelope, including ambiguous extra unquoted addresses. Opening and closing an unchanged draft leaves the snapshot alone. Draft discard requires confirmation.
- The outbox uses persisted deadlines and resumes countdowns on restart. A rapid undo can queue behind a send before its acknowledgement arrives. An undone or failed send reopens the restored draft when no editor is already open. An unrelated editor stays open. Held sends and creates display recovery instructions and retain their snapshots. Recover and dismiss require explicit confirmation and schedule no automatic Gmail mutation.
- Drafts lists SQLite snapshots newest first and exposes conflict and failure state. Contact completion ranks fuzzy matches by observed message frequency. The app scans cached headers on a background read-only connection.
- Offline writes use a local-only mail-core worker and the normal SQLite draft rows. The worker starts no network service and does not use a Gmail client. The fixture new-mail command shares that writer when available. The Keychain and real account were outside the checks.

The app implementation is in `src/compose.rs`, `src/compose_view.rs` and `src/recipients.rs`, wired through boot, fixture, help, key handling, state, reducers, views and WebKit visibility. Mail-core adds the offline writer, draft lookup and uncertainty queries, and a read-only correspondent query. Existing schema migrations and keymap presets stayed intact.

Tests are in `crates/app/tests/compose.rs` and `crates/app/tests/headless.rs`. Four fixture scripts exercise field navigation, offline send refusal, SQLite persistence and restart, reply-all quote placement and Gmail Escape. The scoped commands use the original `target/cx` with an isolated scratch directory. `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed. `RUNE_MAIL_OFFLINE=1 RUNE_MAIL_SKIP_WEBKIT=1 cargo test -p app` passed 140 tests, including 9 composer reducer tests and 21 headless tests. The performance test was ignored by the harness. The reviewer owns fake Gmail loopback and windowless WebKit runs.

This implementation uses the stored account address for reply-all filtering. Account aliases are not currently stored by the app. Composer discard uses a local Vim `dd` / Gmail `#` handler because the stock composer presets omit those bindings. The app checks Sent and Drafts through the existing mail-core uncertainty contract and leaves explicit recovery to the user.

## Integration follow-up

Sol added three tests for discard and persistence, restart with undo during a second edit, and reply and forward quote placement. All 12 composer tests passed in the integrated checkout. [Reviewer results](../../M3.md#slice-b-review-2026-12-20) include the windowless WebKit and fake Gmail runs.
