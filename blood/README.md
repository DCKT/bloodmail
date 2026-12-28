# rune-mail in Blood

The Blood workspace builds a macOS application and an `rmail` CLI. The app uses
AppKit and WebKit through Objective-C bindings. Blood implements the mailbox,
keyboard engine, HTML rendering, composer, SQLite store, Gmail sync and CLI.
The build uses the repository's logo, icon renderer and bundle metadata.

## Build

Use Apple Silicon, macOS 15 or later, Xcode Command Line Tools and Python 3.9+
with SQLite FTS5. Run from the repository root.

```sh
./blood/setup.sh
./blood/build-app.sh --verify
```

Setup installs the pinned Blood 0.0.25 compiler and its standard library under
`target/blood/toolchains/v0.0.25/`. The installer and release archive are
checksum-verified. The wrapper runs offline with temporary caches. See
`target/blood/toolchains/v0.0.25/share/skill/SKILL.md` and `./blood/blood guide`.

The build stages both executables and the bundle in `target/blood/`. Pass
`--verify` to run native tests, check, lint, compare the six SQL migrations to
the Rust store, exercise the offline CLI and replay windowless mailbox scripts.
The bundle has an ad hoc local signature and a separate bundle identifier.

To create a versioned local ZIP and SHA-256 checksum, run
`./blood/build-app.sh --archive 17` with a positive build number. The command
verifies the extracted bundle, then publishes both files together in
`target/blood/archives/rune-mail-blood-0.1.0-17-arm64/`. It refuses to overwrite
an existing archive. Launching the extracted app opens the same disposable demo.

## Try the demo

Run `just blood` to build and open the offline demo, or open
**target/blood/rune-mail Blood.app** in Finder after building. Each launch copies the
bundled 511-thread mailbox to a private temporary directory. Mail actions,
drafts, snoozes, saved searches and settings use that copy. Normal exit removes
the directory. To try the standalone binary with a similar temporary fixture,
run `./blood/demo.sh`.

For a windowless check of the built bundle, run `./blood/verify-app.sh`.
Use a fresh output path under a private temporary directory when calling
`--demo-tree` directly. The standalone executable accepts `--fixture PATH`
for an existing temporary database and `--fixture-writes` to enable mail edits.

Run `./blood/bench-navigation.sh` after building to measure navigation on
511- and 100,000-thread synthetic mailboxes. It runs the key reducer and
AppKit view updates on an offscreen canvas. Each row gives the elapsed-time
median, 95th percentile and maximum, plus the number of keys handled by
patching the existing selection instead of rebuilding the mailbox views.
The benchmark excludes startup, SQLite mail writes, WebKit presentation and
physical input-to-display latency.

## Settings

Open Settings with `⌘,`. Appearance previews theme, accent, row spacing and
sender avatars in the mailbox. Mail stages notification, undo send and sync
history preferences. Signature edits plain text for the current individual
mailbox. Save applies the changes together, and Escape discards them.

Use `[` and `]` for Appearance and Mail, `s` for Signature, and Tab or
Shift-Tab to move between controls. Arrow keys move and change options on
Appearance and Mail. Enter saves from those tabs. In the signature editor,
Enter inserts a newline and `⌘↵` saves. Mailto registration is unavailable in
the Blood bundle. The default email app row explains that changing this
setting requires the installed rune-mail app.

## Current limits

This is a work in progress. The AppKit interface and Blood tree format differ
from the Rune app. The separate bundle lacks mailto registration. Live account
access requires explicit `--live` startup. The CLI has separate login, logout,
sync, inbox, thread and search commands. Live authorization, delivery,
native window behavior and performance remain unverified. See the [handoff](../docs/agents/handoffs/blood.md)
for current coverage and parity gaps.
