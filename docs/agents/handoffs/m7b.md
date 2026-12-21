# M7B · Sending attachments

Sol added native multi-file selection via ⇧⌘A or Attach files, file sizes,
per-item removal by mouse or composer palette, and forwarding of the
selected message's visible files. Replies start without files. Failed reads
reject a selection atomically. During loading, closing or sending waits for
completion. Confirmed discard invalidates the outstanding work.

- mail-core `attachment.rs`, `compose.rs`, `lib.rs`, `mime.rs` and
  `store/drafts.rs` implement shared immutable snapshots, base64 JSON
  persistence, multipart rendering with deterministic boundaries, complete
  imports and refresh of clean legacy remote drafts. No schema change.
- app `compose_files.rs`, `compose.rs`, `compose_view.rs`, `lib.rs`,
  `palette.rs`, `help.rs`, `reduce.rs`, `account.rs` and `search.rs`
  handle file reads, ownership, cancellation, display and keyboard actions.
- keymap adds `attach_files` to both composer modes in both presets. All
  three crate READMEs document the workflows.

## Implementer checks

Offline fixtures, target/cx, temporary paths, two build jobs.

- Formatting, diff checks and scoped Clippy with warnings denied passed.
- `cargo test --locked --offline -p app --lib compose_files` passed 2 tests.
- `cargo test --locked --offline -p mail-core --lib compose::` passed 4 tests.
- `cargo test --locked --offline -p mail-core --lib mime::` passed 19 tests.
- The debug linker reported the existing compact unwind size warning.
  The reviewer owns workspace checks, headless and fake Gmail integrations.

Check native picker presentation, cancellation and authorization on macOS
manually. No user mail, visible windows or external sends were used.
Inline draft assets become ordinary files on plain-text re-send. Unsupported
imports are skipped and retried. Legacy unsynced text-only copies cannot
recover previously discarded files. Base64 increases SQLite storage and
reading large draft lists can use additional memory.
