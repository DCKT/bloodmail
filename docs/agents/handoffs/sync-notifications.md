# Background sync, macOS notifications and read on open

## Behavior

- The signed-in core requests metadata about every 15 seconds while running. Initial attachment requests a pass whether or not the window has focus. Subsequent focus gains refresh an idle core. Focus and timer triggers coalesce with in-flight metadata, and failed automatic passes back off through 15, 30, 60 and 120 seconds. The shared Gmail limiter also observes server retry hints. Body downloads remain separate.
- Set `notifications = true` in the startup settings file to opt in. The interactive macOS bundle asks for alert permission. The native notification contains only the number of new unread Inbox messages and is submitted while the app is inactive.
- Incremental history supplies arrival candidates. Only IDs absent from SQLite before replay and still unread in Inbox after reconciliation can count. The core session timestamp excludes old arrivals. Notification counts are published after metadata and history cursor persistence. Initial sync, expired history recovery and label-only changes emit no count. A failed metadata pass can conservatively suppress notification for an arrival whose metadata already made it to SQLite.
- Explicit opens from the list, search and reader navigation queue the existing optimistic mark-read operation. The reader retains the initial unread expansion and cursor. The actor records the message set when it applies the conversation read. The queued read does not create an app undo toast. Selection, prefetch, refresh and automatic triage advance do not queue reads.

## Files

- Core scheduling, retry and arrival handling in `crates/mail-core/src/actor.rs`, `gmail.rs`, `sync.rs`, `store/mod.rs` and `bin/rmail.rs`. No schema or dependency changes.
- Settings and platform delivery in `crates/app/src/{account,boot,lib,notifications,settings,state}.rs`. Read on open in `crates/app/src/reduce.rs`.
- Core regression coverage in `crates/mail-core/tests/core.rs`, app action coverage in `crates/app/tests/act.rs`, and settings and native text unit coverage.
- User-facing behavior in the app and mail-core READMEs and `docs/{DESIGN,M2,M5}.md`.

## Verification

- Tests use `target/cx`, a scratch `TMPDIR`, explicit fixture paths and offline app mode. No real mailbox, Keychain, window or account access.
- `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed. `otool -L` confirmed the debug executable links UserNotifications.
- The sandboxed app run passed all 183 tests before the WebKit wrapper, including all 32 headless tests, and ignored one performance benchmark. The windowless WebKit wrapper timed out at its 240-second limit in the sandbox. The reviewer reran it separately with approval. The targeted mark-read regression passed again after switching to the reader’s concrete message labels.
- `cargo test -p keymap -p html` passed 113 tests.
- The reviewer ran `cargo test -p mail-core` three times using fake Gmail. Each run passed 196 tests and ignored one. AGENTS.md leaves fake-Gmail loopback runs to the reviewer because the implementer sandbox blocks the listener.
- Native permission and banner delivery remain user checks. With the app bundle, set the preference, grant alerts, switch to another app and send fresh mail from another account. Confirm that background delivery shows a count, that focused delivery stays quiet and that opening the conversation marks it read. Disable the preference and restart to verify alerts stop.

## Reviewer verification

The final offline app suite passed outside the sandbox with three test threads, including the windowless WebKit self-test. A headless reconnect assertion failed once during concurrent builds and passed in isolation and on subsequent suite runs. All three fake Gmail runs passed. Review caught and resolved a manual retry regression and a fixture that initially checked an already-read message. Actual permission and banner delivery remain unverified.
