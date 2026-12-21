# M5 C settings

The app loads optional settings once at startup, separately from keyboard bindings. Offline fixtures use defaults unless the absolute override is present. Valid fields apply independently. Malformed TOML, bad paths and invalid values report a diagnostic without exposing file contents.

The selected theme feeds both Rune and the existing WebKit appearance adapter. Comfortable rows stay at 56 points. Compact uses 42 points with two lines. Both use the same height for layout, virtualization and page movement. Account startup and reconnect apply the configured sync window and send deadline to the new core before sync starts. Existing outbox deadlines remain stored and cache days does not prune mail.

## Files and tests

- The parser and tests are in `crates/app/src/settings.rs`. Boot, state, account, reducer and view route the settings to their consumers.
- `crates/app/tests/headless.rs` and `crates/app/scripts/settings-density.json` exercise both themes, row sizes, paging, reader opening, last-row selection and safe diagnostics.
- The app reuses the TOML crate already used by keymap. The manifest and app lockfile entry record it. The app README documents the file format, defaults and bounds.

Using `CARGO_TARGET_DIR="$PWD/target/cx"`, `TMPDIR="$PWD/target/tmp/m5c"` and offline fixtures, formatting, workspace Clippy, 50 keymap tests and 177 app tests outside the WebKit wrapper passed. The app includes 31 windowless tests. The performance benchmark was ignored. The reviewer ran the actual windowless WebKit self-test. A fixture actor test verifies that reconnect keeps old deadlines while the new actor queues sends with its new delay. The sync-window test checks the options handed to mail-core. The existing sync implementation already uses that field for Gmail's initial and full listing. The real-window appearance check remains with the user.
