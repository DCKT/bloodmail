# Inbox spacing and default mail app

The app now uses 50-point compact and 64-point comfortable rows with an 8-point gap.
The unread dot and selection marks sit beside the date. Unified rows show the address
on the last line, right aligned and truncated at 160 points. See view, settings,
state, unified, the app README, M6 and the headless layout and navigation tests.

The macOS Info.plist declares mailto. Settings → Mail → Make default calls NSWorkspace
only on explicit activation in the packaged app. Rune delivers URLs through boot to
the new mailto module. The app uses percent-encoding for recipients, subject and body.
Account startup defers one link. The palette carries a draft until its sender is chosen
or the picker closes. Compose opens the draft for review. A busy editor keeps its
contents and the user can follow the link again after closing it.

Verified with temporary offline fixtures, including compact and comfortable snapshots.
The live macOS association and launch from another app remain untested. No user
defaults, real data or installed app were changed.

- `cargo fmt --all --check`, `cargo clippy --locked --offline --workspace --all-targets -- -D warnings` and `plutil -lint packaging/macos/Info.plist` passed.
- `RUNE_MAIL_SKIP_WEBKIT=1 cargo test --locked --offline -p app -- --test-threads=3` reported 200 passes including the skipped WebKit wrapper, 1 ignored and 0 failures. The 36 headless tests and three mailto tests passed.
