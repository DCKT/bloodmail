# M5 B first run and account lifecycle

- Startup checks existing account configuration and credentials on a worker. First sign-in is an explicit action. Browser authorization and profile verification run off the UI thread, with cancellation and a generation check before credential writes. The app uses the existing desktop OAuth flow, Keychain service and Gmail profile lookup. Account progress and failure messages use fixed text.
- The writer lock protects account binding. A different profile or an ownerless populated cache is refused before writing credentials. A failed first credential save leaves ownership unchanged. A successful sign-in attaches the existing core and the local store in the same window.
- Expired authorization leaves the cached mailbox available and offers reconnect. Sign-out requires confirmation outside the editor and recovery, stops the core and verifies the original cache owner before removing that credential. On success it hides the cache, preserving mail, drafts and durable work on disk. On failure it keeps the mailbox visible and lets the user retry. A stopped writer cannot accept new draft edits.
- Offline fixtures bypass production account startup. The signed-out tooling scene uses a fake backend and no Gmail client. Late account results, old actor events and old mailbox snapshots are gated before they can change the current session.

## Files

- `crates/app/src/{account,boot,compose,keys,lib,palette,reduce,state,view}.rs`
- `crates/app/tests/headless.rs`, `crates/app/scripts/account-lifecycle.json`, `crates/app/Cargo.toml`, `Cargo.lock`
- `crates/mail-core/src/{actor,auth,store/mod}.rs`
- App and mail-core READMEs

## Verification

Checks used `CARGO_TARGET_DIR="$PWD/target/cx"`, `TMPDIR="$PWD/target/tmp/m5b"` and `CARGO_NET_OFFLINE=true`.

- `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed.
- `RUNE_MAIL_SKIP_WEBKIT=1 cargo test -p app` passed 172 app tests outside the WebKit wrapper, including 29 windowless cases. The performance test was ignored. The subsequent rustdoc phase overlapped the M5C dependency edit and saw stale compiler inputs. M5C reruns the app command on the current dependency graph.
- Four account tests cover failed first save, invalid profile and refresh token, an ownerless cache, mismatch, scoped credential removal, retained data and reducer cancellation and modal isolation.
- `cargo test -p mail-core --lib store::` passed 59 tests with one ignored benchmark.
- The offline windowless script covers first run, cancellation, retry, successful connection, cancelling sign-out, confirmed sign-out and reconnection. A second windowless assertion checks that signed-out UI hides a populated fixture.
- Implementer runs use test stores and fake backends. Reviewer owns full mail-core and WebKit verification. No browser, real Keychain, real Gmail or real mailbox was used.

Cancellation is available through profile verification. Once the app accepts a verified callback, the finishing stage serializes worker shutdown, credential persistence and cache attachment. The browser tab opened by explicit authorization remains open after cancellation. Sign-out removes only the local credential. The cache stays on disk and the app hides it from the signed-out screen.
