# Single-message subject

The native reader already displays the subject. In `crates/app/src/web/js.rs`, the WebKit helper hides the document heading for a single message when the DOM is ready. It checks again after an in-place append so a second message restores the existing multi-message layout. The document title, native header and plain-text fallback are unchanged.

`crates/app/src/selftest.rs` adds two computed display checks for the single and multi-message fixtures. The transition after an append has no dedicated assertion.

- `cargo fmt --all --check` passed.
- `cargo clippy --offline -p app --all-targets -- -D warnings` passed.
- `cargo test --offline -p app --test webkit` timed out inside the sandbox. The approved windowless retry outside the sandbox passed, 1 test in 24.72 seconds.

Used target/cx and target/tmp/sol-subject with temporary paths and offline mode. No live inbox check.
