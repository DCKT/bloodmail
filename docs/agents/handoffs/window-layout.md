# macOS title bar and thread list width

- `crates/app/src/boot.rs` uses Rune's standard titled window so macOS places its window controls above the content.
- `crates/app/src/view.rs` sizes the mailbox and search list to 45% of the window, capped at 520 points. Sender, subject and snippet limits allow more text to fill the wider rows.
- `crates/app/src/compose_view.rs` uses the same width for Drafts.

## Verification

- `cargo fmt --all --check` and `cargo clippy --locked --offline --workspace --all-targets -- -D warnings` passed.
- `cargo test --locked --offline -p app` ran 178 checks successfully with the WebKit self-test disabled and the performance test ignored.
- Rune's offline fixture trees measured a 520-point list and a 660-point reader at 1180 points, and a 342-point list and a 418-point reader at 760 points. The existing click-and-navigate script also completed with the reader open.
- Native button placement still needs a real-window check. All runs used scratch databases and headless rendering. Mail-core's loopback suite was left to the reviewer per the repository sandbox instructions.
