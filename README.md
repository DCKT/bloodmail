<p align="center">
  <img src="logo.png" alt="Bloodmail logo" width="144">
</p>

# Bloodmail

Bloodmail is a keyboard-first Gmail client for macOS, written in [Blood](https://github.com/anomalyco/blood) with AppKit and WebKit. It caches mail in SQLite so you can browse and search locally while Gmail sync runs in the background. Each account has its own mailbox, and **All accounts** combines their inboxes.

**Alpha.** Starting with v0.1.1, opening Bloodmail in Finder uses your configured Gmail accounts. For first-time setup, [connect your Gmail](#connect-your-gmail).

## Build from source

Use an Apple Silicon Mac with macOS 15 or later, Xcode Command Line Tools and Python 3.9+ with SQLite FTS5. From the repository root, run

```sh
./blood/setup.sh
./blood/build-app.sh --verify
```

Setup installs the pinned Blood compiler under `target/blood/`. The build runs native tests and windowless checks, then publishes the locally signed app and `bloodmail-cli`. Open `target/blood/Bloodmail.app` in Finder to use Gmail.

## Try the offline demo

Run `just blood` or start the built app with the demo flag.

```sh
./target/blood/Bloodmail.app/Contents/MacOS/bloodmail --demo
```

Each demo session opens a fresh copy of the bundled 511-thread mailbox. You can try archiving, composing and undoing sends without a Google account. The demo discards changes on exit.

## Keyboard shortcuts

Press `?` in the mailbox to see active bindings. The default Vim preset supports counts such as `5j`. Use `⌘K` for the command palette and `⌘,` for [Settings](blood/README.md#settings).

| Action | Vim | Gmail |
|---|---|---|
| Next / previous thread in the list | `j` / `k` | `j` / `k` |
| Open / return to list | `l` or Enter / `h` or `q` | `o` or Enter / `u` |
| Archive / trash / undo | `a` / `dd` / `u` | `e` / `#` / `z` |
| Compose / reply / reply all / forward | `c` / `r` / `R` / `F` | `c` / `r` / `a` / `f` |
| Inbox / Starred / Sent / Drafts | `gi` / `gs` / `gt` / `gd` | `gi` / `gs` / `gt` / `gd` |
| Snooze / open Snoozed | `B` / `gz` | `B` / `gz` |
| Attach files / send in the composer | `⇧⌘A` / `⌘↵` | `⇧⌘A` / `⌘↵` |

Press `/`, type `subject:Welcome` and press Enter to search the demo. Use `⌘S` to save a search and `⇧⌘S` to reopen saved searches. Live searches also send the submitted query to Gmail.

In Vim, enter `:set keymap=gmail` to switch for the session. For a persistent preset or custom bindings, edit `~/.config/rune-mail/keys.toml` before launching live mode. For example, this uses Gmail keys and makes `x` star the selected thread in the list.

```toml
preset = "gmail"

[normal.list]
x = "star"
```

## Command line

The build places `bloodmail-cli` next to the app. Try it on a separate temporary fixture from the repository root. The subshell keeps the offline settings local to this example.

```sh
(
  set -e
  work=$(mktemp -d /tmp/bloodmail-cli.XXXXXX)
  trap 'rm -rf -- "$work"' EXIT
  export RUNE_MAIL_OFFLINE=1 RUNE_MAIL_DB="$work/mail.db"
  ./blood/make-fixture.sh "$RUNE_MAIL_DB"
  ./target/blood/bloodmail-cli inbox --limit 3
  ./target/blood/bloodmail-cli thread welcome
  ./target/blood/bloodmail-cli search subject:Welcome
)
```

The inbox lists thread IDs in brackets. The `inbox`, `thread` and `search` commands read the selected local database. Outside this example, the CLI defaults to your live mailbox. See [CLI commands](blood/README.md#command-line) for login and sync.

## Connect your Gmail

For live use, create a personal OAuth client in the [Google Cloud console](https://console.cloud.google.com/).

1. Create a project and enable the **Gmail API**.
2. Configure the OAuth consent screen in **Google Auth Platform**. For an external app in testing, add your Gmail address as a test user. Testing refresh tokens expire after seven days.
3. Add the `https://www.googleapis.com/auth/gmail.modify` scope under **Data Access**. It lets Bloodmail read, modify and send mail.
4. Under **Clients**, create a **Desktop app** OAuth client. Download its JSON file to `~/.config/rune-mail/client_secret.json`. Create the directory first if needed.
5. Open **Bloodmail.app** in Finder, choose **Sign In** and authorize the account in your browser.

Bloodmail saves the refresh token in Keychain under the service `rune-mail`. The initial sync defaults to the last 30 days of Inbox mail. The live reader sanitizes HTML and may load remote images when you open a thread.

Click the account name to switch mailboxes, add another Gmail account or select **All accounts**. **Sign Out and Keep Cache** removes the local token and keeps the cached mail on disk.

The default database is `~/Library/Application Support/rune-mail/mail.db`. Use `RUNE_MAIL_DB` for a different absolute database path or pass `--db PATH` to the live app. The [build guide](blood/README.md) covers settings, verification and local archives.

## License

[MIT](LICENSE)
