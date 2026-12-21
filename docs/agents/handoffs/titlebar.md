# macOS title bar

The main window uses Rune's full-size content and transparent native title bar. AppKit supplies Close, Minimize and Zoom. Mailbox, search and drafts use the existing pane header as the drag region and leave room for the live traffic-light inset. The reader header and the top of the empty reader also accept drags. Settings switches to its labeled icon when the pane gets narrow.

The signed-out screen reserves a drag area above the account panel. Windowed dialogs sit below the controls, and Settings and Help fit their scrollable content to the available height. Full screen follows Rune's top inset when the system menu bar and title bar are revealed.

## Files

- `crates/app/src/boot.rs` configures the Rune title bar.
- `crates/app/src/view.rs`, `compose_view.rs`, `reader.rs` and `settings_panel.rs` lay out the headers and dialogs.
- `crates/app/tests/headless.rs` checks title and Settings clearance, other pane headers and the signed-out screen. It also checks Settings and Help at 520 × 440 with Rune's macOS chrome overlay.

## Verification

- `cargo fmt --all --check` passed.
- `cargo clippy --workspace --offline --all-targets -- -D warnings` passed.
- `cargo test --offline -p app -- --test-threads=3` passed 196 tests and ignored one benchmark before windowless WebKit timed out in the sandbox. The approved offline rerun of `cargo test --offline -p app --test webkit` passed outside the sandbox in 25 seconds, bringing the total to 197 passing tests. The app has no doctests.
- Independent headless checks found no button overlaps at widths of 400, 540, 760 and 1180 points or in Settings and Help at 520 × 440.
- `cargo test --offline -p app --test headless -- --test-threads=3` passed all 36 tests. Rune reported zero traffic-light overlaps in the tested windowed layouts.

All app runs used offline fixture databases and temporary paths. The linker reported its existing compact-unwind size warning for the debug binary. Visible macOS interaction remains a user check, including the three window buttons, a header drag, a header double-click, and entering and leaving full screen.
