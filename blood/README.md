# Bloodmail

This workspace builds Bloodmail and its `bloodmail-cli` command-line tool. The app uses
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

The build stages `bloodmail`, `bloodmail-cli` and `Bloodmail.app` in `target/blood/`. Pass
`--verify` to run native tests, check, lint, compare the six SQL migrations to
the reference schema, exercise the offline CLI and replay windowless mailbox
scripts. The bundle includes the MIT license and has an ad hoc local signature.

To create a versioned local ZIP and SHA-256 checksum, run
`./blood/build-app.sh --archive 17` with a positive build number. The command
verifies the extracted bundle, then publishes both files together in
`target/blood/archives/bloodmail-0.1.0-17-arm64/`. It refuses to overwrite
an existing archive. Launching the extracted app opens the same disposable demo.

## GitHub Actions

The **Tests** workflow runs `--verify` on pull requests and pushes to `main`
using an Apple Silicon macOS 15 runner. **Package release** runs the same
checks through `--archive` and uses the workflow run number as the build number.

To publish a version, set `version` in `blood/native/package.blood` to an
unused `major.minor.patch` version and merge the change into `main`. Then
choose one of these options.

- In **Actions → Package release → Run workflow**, select `main`, check the
  publish box and run the workflow. After verification, the workflow creates
  the tag (for example, `v0.1.0`) at the commit it built.
- Push a matching tag such as `v0.1.0` on the commit to release. A mismatched
  version fails before the build starts.

Both paths publish a GitHub Release with generated notes, the Apple Silicon
app ZIP and its SHA-256 checksum. The workflow refuses to move an existing
tag or replace a published release. To test packaging without publishing,
run the workflow manually with the box unchecked and extract the Actions artifact.

Download both release files into the same directory and run
`shasum -a 256 -c *.zip.sha256` there before extracting the app ZIP.
The app is ad hoc signed and has no Apple notarization. macOS may block
the downloaded app on first launch.

## Try the demo

Open **target/blood/Bloodmail.app** in Finder after building. Each launch copies the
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

## Connect Gmail

Set up your own [Gmail OAuth desktop client](../README.md#connect-your-gmail),
then run `just run` to build and launch Bloodmail in live mode and choose **Sign In**.

To launch an existing build, run

```sh
./target/blood/Bloodmail.app/Contents/MacOS/bloodmail --live
```

The app and CLI share the [default database and Keychain service](../README.md#connect-your-gmail).
Use `--db PATH` for the app or set `RUNE_MAIL_DB` for both. The app reads
`settings.toml` and `keys.toml` alongside the OAuth client file by default.
Set `RUNE_MAIL_SETTINGS`, `RUNE_MAIL_KEYS` or `RUNE_MAIL_CLIENT_SECRET` to
override those paths individually.

## Command line

For an [offline example](../README.md#command-line), use a temporary fixture.
For live mail, configure the OAuth client first and close Bloodmail before
running commands that change the mailbox. From the repository root, run

```sh
./target/blood/bloodmail-cli login
./target/blood/bloodmail-cli sync
./target/blood/bloodmail-cli inbox --limit 20
./target/blood/bloodmail-cli search is:unread
```

Skip `login` if you already signed in through the app. Use `sync --days 90`
to change the initial sync window from 30 days. Later syncs use Gmail history
when available. Use `thread ID` with an ID from the inbox to read a conversation.
The default search reads the local cache. Use `search --online "is:unread"` to
query Gmail and return JSON. Use `logout` to remove the selected mailbox's
refresh token from Keychain.

## Settings

Open Settings with `⌘,`. Appearance previews theme, accent, row spacing and
sender avatars in the mailbox. Mail stages notification, undo send and sync
history preferences. Signature edits plain text for the current individual
mailbox. Save applies the changes together, and Escape discards them.

Use `[` and `]` for Appearance and Mail, `s` for Signature, and Tab or
Shift-Tab to move between controls. Arrow keys move and change options on
Appearance and Mail. Enter saves from those tabs. In the signature editor,
Enter inserts a newline and `⌘↵` saves. The default email app row explains that
Bloodmail can’t register as the default email app.

## Current limits

The bundle opens in demo mode by default and requires `--live` for account
access. It handles reader mailto links and explicit `--mailto` arguments.
System mailto registration, Developer ID signing and notarization remain open.
Live authorization, delivery, native window behavior and physical input latency
still need testing. See the [handoff](../docs/agents/handoffs/blood.md) for
fixture coverage and benchmark results.
