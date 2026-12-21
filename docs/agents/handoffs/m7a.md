# M7A · Received attachments

Sol implemented the reader attachment picker and file actions. Click the
attachment count or use `A` in either reader preset. The picker lists cached
attachments in thread order. Enter or Space requests Quick Look for a PDF,
PNG, JPEG or UTF-8 text file with a matching extension. Press `s` to save
to Downloads, or Esc to dismiss. Sending files remains separate.

- `crates/mail-core/src/mime.rs` shares names and embedded CID exclusions
  between indexing and extraction. Transfer decoding checks the visible
  ordinal and expected name. The schema and sync protocol are unchanged.
- `crates/keymap/src/action.rs` and both presets add `attachments`.
- `crates/app/src/attachments.rs` contains the dialog, worker, safe filename,
  private staging, quarantine, exclusive publish and preview lifecycle.
  The worker reads the owning account's cached raw MIME. It never uses the
  sender's filename as a Quick Look path. The app manifest and Cargo.lock
  reference libc for descriptor-based quarantine.
- App state, reader, view, reducer, key capture, help, settings and account
  reset wire the panel. Each affected crate README documents its contract.

## Implementer verification

Ran offline using temporary paths under target/tmp/m7a and target/cx.

- `cargo fmt --all --check` and `git diff --check` passed.
- `cargo clippy --locked --offline -p app --lib --tests -- -D warnings` passed.
- `cargo test --locked --offline -p mail-core --lib mime::` passed 19 tests.
- `cargo test --locked --offline -p app --lib attachment` passed 5 tests
  including the reviewer's same-ID cross-account regression. The debug
  linker emitted the existing compact unwind size warning.

The reviewer owns the headless script, workspace checks and full suites.
No real mailbox, visible preview or user Downloads access occurred in tests.
Confirm Quick Look presentation, dismissal, and Downloads permissions
manually on macOS. Closing the picker cancels previews. Explicit saves
continue after dismissal. A hard process exit can interrupt cleanup of a
temporary file.
