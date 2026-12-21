# M5 A keyboard presets and help

- The mail palette offers **Switch to Vim** and **Switch to Gmail**. Explicit selection resolves a name collision with a label. The direct mail commands `:set keymap=vim` and `:set keymap=gmail` keep their precedence. Switching rebuilds the active map from the loaded overrides and clears pending input. A successful Gmail switch leaves Vim Visual mode. It preserves mailbox, reader and search selection.
- Composer and draft recovery never switch the session preset. The palette keeps draft-only actions in the composer, and a direct preset command during editing or recovery leaves the current map and draft unchanged. Startup configuration errors still fall back to defaults with a diagnostic.
- Help names the active preset, shows effective Normal, Composer Insert, reachable Visual, command-line and reader link-hint bindings, and distinguishes unavailable actions. Arrows, Page Up/Down and Home/End scroll the help panel. Escape or the effective single-key help binding closes it. Help remembers the opening mode and draft field before Rune moves focus to the dialog.
- Help finds the actual palette or command-line shortcut in mail, explains session switching and points to the startup preset setting.

## Gmail binding audit

The Gmail entries in the DESIGN default-bindings table match the shipped preset and have app handlers. The reader additionally accepts Escape to go back. Composer Tab and Shift-Tab include Bcc, and `⌘Enter` sends in both presets. Gmail keeps its reader colon for collapse and uses `⌘K` for the palette. The blank Gmail defaults in the table remain unset by design, including Vim counts, list jumps, half-page keys, Visual, redo, remote images, copying message text and opening the original. Vim's existing bindings for redo, loading remote images, copying message text and opening the original are displayed as unavailable. No default keymap tables changed.

## Files

- `crates/app/src/{help,keys,palette,reduce,state,view}.rs`
- `crates/app/tests/{reduce,headless}.rs` and `crates/app/scripts/keyboard-{presets,composer-help}.json`
- `crates/app/README.md`

## Verification

Checks used `CARGO_TARGET_DIR="$PWD/target/cx"`, `TMPDIR="$PWD/target/tmp/m5a"` and `CARGO_NET_OFFLINE=true`. The app ran against offline fixtures.

- `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed.
- `cargo test -p keymap` passed all 50 tests, covering parsing, preset defaults, precedence and configuration validation.
- `RUNE_MAIL_SKIP_WEBKIT=1 cargo test -p app` covers the new reducer and windowless tests. The scripts exercise both preset directions, Visual cancellation, Gmail reader colon, remapped help and keyboard scrolling, and typing after composer help and palette cancellation.

The implementer skipped WebKit. The reviewer owns its windowless check and the user owns real-window testing. The checkout has no Git baseline for a scoped diff. Dependencies, schema and the default keymaps are outside this change.

Reviewer closeout confirmed 167 implementer app tests outside the skipped WebKit wrapper, plus one ignored benchmark. The independent reviewer run passed all 168 tests including windowless WebKit. See [review notes](../../M5.md#slice-a-review-2026-12-20).
