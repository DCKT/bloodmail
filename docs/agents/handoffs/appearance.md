# Mail appearance

The mailbox has a persistent title in Normal mode, rounded selection highlights, unread dots and optional colored sender initials. The wider list shares the native accent with reader navigation, status, drafts and composer controls. The empty reader shows shortcuts from the current keymap. The reader header and plain message cards use a larger type hierarchy and inset spacing. The HTML document continues to follow the selected light or dark theme through WebKit.

Click Appearance or press ⌘, in Normal mode in a mailbox, search results or reader. Arrow keys or hjkl change the live preview, r resets all four appearance fields, Escape cancels and Enter saves. Offline mode without an explicit settings path keeps applied changes for the session. Saving reads the latest settings file, edits the appearance fields with toml_edit and persists through an adjacent temporary file. Invalid syntax and symlinks are refused. Simultaneous external changes between that read and replacement are not locked.

## Files

- Root README and Cargo.lock, docs/ROADMAP.md, docs/agents/tasks/appearance.md and this handoff.
- crates/app/Cargo.toml, README.md, scripts/appearance.json and tests/headless.rs.
- crates/app/src/{appearance,boot,compose_view,help,keys,lib,reader,reduce,settings,state,view}.rs.

## Verification

- Absolute target/cx and target/tmp/appearance. Offline mode with fixture DB and scratch keys. No real mailbox, Keychain, UI window or account access.
- cargo fmt --all --check and cargo clippy --workspace --all-targets -- -D warnings passed. The macOS debug linker emitted a compact unwind size warning.
- cargo test -p keymap -p html passed 50 and 63 tests respectively.
- Two new tests cover preserving unrelated settings, rejecting broken files, both keyboard and pointer preview, cancel, save and reset. The mailbox header and status bar leave 630 points at 720 points high. Windowless paging assertions now use that viewport.
- CPU-rendered fixture snapshots in target/tmp/appearance/{light,dark,panel,reader}.png. The headless reader uses plain text. Real-window keyboard dispatch, native WebKit overlay interaction and release performance remain unverified.
- Per AGENTS.md mail-core's three fake-server runs remain for the reviewer because the sandbox blocks loopback. No mail-core changes.
- cargo test -p app passed 180 tests including all 32 headless cases and ignored one performance benchmark before the WebKit wrapper timed out in the sandbox at 240 s. The approved offline retry outside the sandbox with cargo test -p app --test webkit passed in 25.59 s. Across both runs 181 app tests passed.
