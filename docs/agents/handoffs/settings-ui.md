# Settings interface

The existing mailbox button and ⌘, open Settings. The Appearance tab previews four visual preferences. Mail stages notifications, undo delay and initial sync history. Enter saves both tabs. Escape cancels. Reset affects the visible tab only.

The former appearance module is now settings_panel.rs. State, keys, view and reduce route the modal. Settings writes merge edited fields into the latest TOML, retaining comments and untouched values. The boot event sink checks the saved notification preference on each delivery. Enabling alerts requests permission after successful save in the interactive bundle. New send delays go to the active core. The cache window is read on core attachment and does not trigger a resync.

The headless settings-mail script and test cover mouse and keyboard input, cancellation, saving, reset, comments and mailbox position. The existing Appearance script still passes. Rune CPU snapshots used a temporary 40-thread fixture. Permission and banner delivery require a manual bundled-app check. No real account, Keychain or installed app was used.

Verification passed with cargo fmt --all --check, cargo clippy --workspace --offline --all-targets -- -D warnings and cargo test --offline -p app -- --test-threads=3. All 185 app tests passed including 33 headless cases and windowless WebKit. One performance benchmark was ignored. The macOS linker warned about debug unwind table size.
