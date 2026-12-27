# rune-mail

A fast, keyboard-first Gmail client for macOS, with a native Rust UI built on [Rune](https://github.com/anomalyco/rune).

- Modal keys: vim preset by default, gmail preset as an option, every binding rebindable.
- Local-first: the UI only reads a local SQLite copy of your mail, so no keypress ever waits on the network.
- Sanitized HTML in WebKit. Opening a thread online can load remote images.
- Multiple Gmail accounts with separate local mailboxes and a keyboard account picker.

> **Alpha.** M1–M6 are available, including the unified inbox. See the [roadmap](docs/ROADMAP.md), [design](docs/DESIGN.md) and [contributor instructions](AGENTS.md).

## What works today

| Crate | What it is | Try it |
|---|---|---|
| [`mail-core`](crates/mail-core) | Gmail sync into SQLite with full-text search, plus the `rmail` CLI | `rmail login`, `sync`, `inbox`, `search` (see below) |
| [`keymap`](crates/keymap) | Modal key engine: vim and gmail presets, `keys.toml` overrides, `:` commands | `cargo test -p keymap` |
| [`app`](crates/app) | Rune desktop app with a reader, mail actions, drafts and local search | `cargo test -p app --test search` on temporary fixtures |
| [`spike-html`](crates/spike-html) | Spike S2: HTML email in a hosted WKWebView vs snapshots, plus the sanitizer | `--selftest`, `rerun.sh` (see below) |

## Requirements

- macOS (WebKit and Metal are used directly).
- Xcode Command Line Tools: `xcode-select --install`.
- [rustup](https://rustup.rs). The toolchain is pinned to Rust 1.99.1 in `rust-toolchain.toml` (Rune requires it); rustup installs it automatically on the first `cargo` command.
- For Gmail: a Google account and a Google Cloud project (free, setup below).

## Quickstart

With `just` installed, run `just` to list the commands.

| Command | What it does |
|---|---|
| `just run` | Builds and opens a signed local app bundle. Follow the Gmail setup below to connect your account. |
| `just demo` | Opens a visible offline demo with a temporary synthetic mailbox. |
| `just smoke` | Checks the offline app against a temporary fixture without opening a window. |
| `just build` | Builds the production release. The first build compiles Rune and takes a while. |
| `just clean` | Removes debug and test builds from the selected Cargo target directory (default `target/cx`). Keeps release builds and app bundles. |
| `just test` / `just check` | Runs workspace tests on fixtures, or checks formatting and runs Clippy. |
| `just package` | Builds and signs a local `.app` bundle. See the [macOS packaging guide](packaging/macos/README.md). |

Run `just run`, `just demo` and `just rmail` yourself. The demo, smoke check and tests use offline mode and temporary fixtures. Recipes build into `target/cx` by default and use `target/tmp/just` for scratch files. Reviewers can use `CARGO_TARGET_DIR="$PWD/target/oc" just check`.

## Connect your Gmail

rune-mail talks to the Gmail API with your own OAuth client, so you need a Google Cloud project once.

1. In the [Google Cloud console](https://console.cloud.google.com/), create a project (for example `rune-mail`).
2. **APIs & Services > Library**: enable the **Gmail API**.
3. **APIs & Services > OAuth consent screen**: user type **External**, fill in the app name and your email, add the scope `https://www.googleapis.com/auth/gmail.modify`.
4. Set the publishing status to **In production** ("Publish app"). Do not leave it on **Testing**: there, the login expires every 7 days. Personal use needs no Google verification; the first login shows an "unverified app" warning (Advanced > Go to rune-mail).
5. **Credentials > Create credentials > OAuth client ID**, application type **Desktop app**.
6. Download the JSON to `~/.config/rune-mail/client_secret.json`.

Run `just run` and choose **Sign in** to authorize in your browser. The app starts syncing after it verifies your Gmail profile. If authorization expires, choose **Reconnect Gmail** and authorize the displayed address.

With multiple connected addresses, rune-mail opens **All accounts** and merges their inboxes by date. Each row has an account label, and the reader shows the full address. Choose **All Mail** for archived conversations. Click the account status or choose **Accounts** from `⌘K` to add or filter accounts. All accounts syncs each connected mailbox. See [multi-account Gmail](docs/M6.md).

To sign out, open the mail palette with `⌘K`, choose **Sign out**, and confirm. This removes the local credential and hides the mailbox in the app. The SQLite cache, drafts and pending work remain on this Mac. They can resume when you reconnect the same account. Sign-out leaves Google's authorization in place. Local files remain readable through the CLI and explicit offline mode.

The CLI defaults to the original `mail.db`. Use `RUNE_MAIL_DB` to point it at another account's database. Login verifies the database owner before saving credentials. Close the desktop app before using CLI commands that write to its active database.

```sh
just rmail login              # opens the browser and saves the token in Keychain
just rmail sync               # first run: INBOX of the last 30 days
just rmail sync --days 90     # uses a 90-day window for the initial or full sync
just rmail inbox --limit 20   # shows thread IDs in brackets
just rmail thread <thread-id>
just rmail search invoice
```

Later `sync` runs are incremental. `inbox`, `thread` and `search` read only the local database and work offline.

| Where | What |
|---|---|
| `~/Library/Application Support/rune-mail/mail.db` | Local mail database (override with `RUNE_MAIL_DB`) |
| `~/Library/Application Support/rune-mail/mail.db.accounts/` | Additional account databases and the active account selection |
| `~/Library/Application Support/rune-mail/mail.db.lock` | Single-writer lock while `rmail` or the app has the database open |
| `~/.config/rune-mail/client_secret.json` | Your OAuth client (override with `RUNE_MAIL_CLIENT_SECRET`) |
| Keychain, service `rune-mail` | Refresh token, one item per account |
| `RUST_LOG=debug` | Logs (tokens are never logged) |

## Settings

In the mail list or reader, click **Settings** or press **⌘,** in Normal mode. Use **Appearance** for theme, accent, row spacing and sender initials. Use **Mail** for macOS notifications, undo-send delay and the initial sync window. The [settings reference](crates/app/README.md#settings-m5) covers valid values and fallback behavior. New mail notifications default to on. Allow them when macOS asks. Other defaults are the system theme, comfortable rows, a ten-second send delay and a 30-day sync window. Reducing the window leaves existing cached mail on disk.

## Keyboard

Five modes: **NORMAL** (move and act), **VISUAL** (select a range), **INSERT** (typing in the composer, search or command line), **COMMAND** (`:` line and `⌘K` palette) and **HINT** (`f` labels links).

Most used bindings (full table in [docs/DESIGN.md](docs/DESIGN.md#default-bindings)):

| Action | vim (default) | gmail |
|---|---|---|
| Next / previous thread | `j` / `k` | `j` / `k` |
| Open / back | `l` or `Enter` / `h` or `q` | `o` or `Enter` / `u` |
| Attachments in the reader | `A` | `A` |
| Archive / trash | `a` / `dd` | `e` / `#` |
| Reply / reply all / forward | `r` / `R` / `F` | `r` / `a` / `f` |
| Compose / search | `c` / `/` | `c` / `/` |
| Snooze or return early / open Snoozed | `B` / `gz` | `B` / `gz` |
| Save search / open saved searches | `⌘S` / `⇧⌘S` | `⌘S` / `⇧⌘S` |
| Attach files in the composer | `⇧⌘A` | `⇧⌘A` |
| Open Drafts | `gd` | `gd` |
| Send | `⌘↩` or `:wq` | `⌘↩` |
| Undo | `u` | `z` |
| Inbox / Starred / Sent | `gi` / `gs` / `gt` | `gi` / `gs` / `gt` |
| All Mail / choose a label | `ga` / `gl` | `ga` / `gl` |
| Command line / palette | `:` / `⌘K` | `⌘K` |
| Help | `?` | `?` |

In an open thread, press `A` or click the attachment count. Select a cached file with `j` / `k` or the arrow keys. Press Enter or Space to preview a PDF, PNG, JPEG or UTF-8 text file with Quick Look. Press `s` to save to Downloads and Esc to return to the thread. [Received attachments](crates/app/README.md#received-attachments) work offline.

In the message body, select text and use `⌘B` for bold, `⌘I` for italic or `⌘U` for underline. Use `⌘\` to clear formatting. The toolbar provides the same controls. You can also toggle a style before typing. Formatted messages include a plain-text copy. Messages without formatting remain plain text.

In the Vim preset, press Esc in the message body to navigate. Use `h j k l` for characters and lines, `w b e` for words, `0 ^ $` for line positions and `gg` / `G` for the first or last line. Counts work too. For example, `3j` moves down three lines and `12G` jumps to line 12. Press `i` to type at the caret, `a` to type after it, `I` to insert before the first nonblank character or `A` to append to the line. A second Esc closes and keeps the draft. **`dd` still asks to discard the entire draft.**

To add a signature, open an individual mailbox and choose **Settings → Signature**. Type your sign-off and press `⌘Enter` to save. **Clear** followed by **Save** disables it. In All accounts, the signature follows the sender. New messages, replies and forwards include the signature as editable text. Existing drafts keep their original text.

The app stores signatures and mailbox addresses as plain text in the local settings file. Signing out leaves them on this Mac.

In the composer, use **Attach files…** or `⇧⌘A` to add up to 100 files totaling 20 MiB. The draft keeps a copy of each file. Click **Remove** or use `⌘K` and search for **Remove file**. Forwarding includes the selected message’s visible attachments. Replies start without files.

Press `⌘K` to find a view, label or command. Use the arrow keys to select a suggestion, Enter to confirm and Escape to cancel. Choose **Trash** or **Spam** to browse those folders. In Vim, `:view Trash` opens Trash and `:trash` moves the selected mail there.

Press `/` in the list or reader, type a query such as `from:alice is:unread`, and press Enter. The app searches cached mail and, when online, sends the submitted query to Gmail. It shows up to 200 local matches first and appends additional matches marked **Gmail**. Online search considers up to 50 distinct Gmail threads across four pages. Esc cancels the prompt or leaves the results list. Offline mode and the `rmail search` CLI use only the cache.

In Inbox, press `B` or click the clock to snooze the selected conversation on this Mac. Choose a time or press Esc to cancel. Open **Snoozed** with `gz` to see return times. Press `B` there to return a conversation early.

Snooze leaves Gmail labels unchanged. Search and All Mail still show the conversation. When it wakes, it returns to its usual position in Inbox if it still has the Inbox label. If the app was closed at the deadline, it checks again on launch.

To save the current query, press `⌘S` or click **Save** beside the query. Enter a name and press Enter. Open **Saved searches** with `⇧⌘S`, the bookmark button or `⌘K`. Use `j` / `k` or the arrow keys to select a search. Press Enter to run it against current mail, or Delete and confirm to remove it.

Names and queries stay in local files alongside the mailbox database, including after sign-out. Each mailbox has its own list. **All accounts** has a separate list for each combination of accounts. Running a saved search online sends the query to Gmail just like a typed search.

To change presets for this session, press `⌘K` in the list or reader and choose **Switch to Gmail** or **Switch to Vim**. Vim also accepts `:set keymap=gmail`. Press `?` to see the current shortcuts, including your overrides. Page Up, Page Down, Home and End scroll help. Escape closes it.

Set the startup preset and customize bindings in `~/.config/rune-mail/keys.toml`. For example, use the following configuration.

```toml
preset = "vim"          # or "gmail"
counts = true           # 5j, 3dd
timeout_ms = 1000       # wait for the next key of a sequence like gg

[normal.mail]           # [mode.scope]; applies to both presets
e = "archive"
dd = "none"             # unbind

[gmail.normal.list]     # only when the gmail preset is active
x = "star"
```

Notation, scopes and rules: [crates/keymap/README.md](crates/keymap/README.md).

## Try the spikes

**S1, the Rune window** is documented in [the spike report](crates/app/SPIKE.md). The current app uses your configured mailbox by default. For offline fixtures, follow the [app instructions](crates/app/README.md).

**S2, HTML rendering** (12 synthetic emails):

```sh
CARGO_TARGET_DIR=target/app cargo build -p spike-html --release
./target/app/release/spike-html --selftest   # windowless, ~25 s, 30 checks
cargo run -p spike-html --release            # interactive window
```

`target/app/spike-html/rerun.sh` measured what the windowless test cannot, and decided between the two HTML options (decided: C). That script lived only in the build folder and was deleted when disk space ran out; recreate it from [crates/spike-html/SPIKE.md](crates/spike-html/SPIKE.md) if a re-measure is ever needed. It needs an **unlocked, awake Mac** (it refuses otherwise). It takes about 6–8 minutes and opens windows that quit by themselves. Do not type or copy while it runs: it borrows the clipboard and restores it. Read the last lines, `(a)`, `(b)` and `DECISION: C | A`, then open the `focus-refuse-c-*.png` screenshots it lists. Details: [crates/spike-html/SPIKE.md](crates/spike-html/SPIKE.md).

## Repository layout

```
AGENTS.md             rules, commands and workflow for contributors and coding agents
docs/ROADMAP.md       status, next steps, M4/M5 outlines
docs/DESIGN.md        decisions, architecture, keyboard model, budgets, milestones
docs/M1.md through M5.md  milestone specs and review notes, plus the docs/M1-check.md real-inbox checklist
docs/agents/          task files and implementer handoffs
crates/keymap/        modal key engine + presets/*.toml
crates/mail-core/     Gmail client, OAuth, SQLite store, sync, write ops, drafts/outbox, rmail CLI
crates/html/          email HTML sanitizer and thread document builder
crates/app/           the Rune app (rune-mail binary)
crates/spike-html/    spike S2 + fixtures/
rust-toolchain.toml   Rust 1.99.1, pinned to match Rune
```

## Development notes

- Database migrations are append-only. `v1_schema_is_pinned` fails if the v1 schema changes. To update the snapshot on purpose, run the test with `UPDATE_SCHEMA_SNAPSHOT=1` (it then fails once to say so).
- Search benchmark (~100k synthetic messages): `cargo test -p mail-core --release --lib -- --ignored --nocapture search_bench`.
- Building crates in parallel: give each its own `CARGO_TARGET_DIR` (the spikes use `target/app`) so builds don't wait on each other's lock.
- Using `mail-core` from the app (`Core::spawn_with`, commands, events and their ordering rules): [crates/mail-core/README.md](crates/mail-core/README.md#using-mail-core-from-the-app).

## Troubleshooting

| Symptom | Fix |
|---|---|
| Login expires every week | The OAuth consent screen is on **Testing**; publish it **In production**, then reconnect in the app |
| "This app isn't verified" at login | Expected for a personal OAuth client: Advanced > Go to rune-mail |
| `database is open by another rune-mail process` | Another `rmail` or the app holds the database; wait or quit it. A crashed process releases the lock automatically |
| macOS asks for Keychain access | Allow it: the refresh token is stored under service `rune-mail` |
| `rerun.sh` prints `REFUSING: IOConsoleLocked is true` | Unlock the Mac and keep the display awake |

## Roadmap

The [roadmap](docs/ROADMAP.md) covers the alpha, known limits and the attachment milestone.
