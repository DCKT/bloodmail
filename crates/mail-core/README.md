# mail-core

Gmail sync into SQLite, exposed as the `rmail` CLI. No UI. See `docs/DESIGN.md`.

## Setup (once)

1. Open <https://console.cloud.google.com/> and create a project (for example `rune-mail`).
2. **APIs & Services > Library**: enable the **Gmail API**.
3. **APIs & Services > OAuth consent screen**: user type **External**, fill in the app name and your email, and add the scope `https://www.googleapis.com/auth/gmail.modify`.
4. On the same screen, set the publishing status to **In production** (click "Publish app"). Do not leave it on **Testing**: in Testing, refresh tokens expire after 7 days and you would have to log in again every week. In production the app stays unverified, so the first login shows an "unverified app" warning; choose Advanced > Go to rune-mail. Personal use does not require verification.
5. **APIs & Services > Credentials > Create credentials > OAuth client ID**, application type **Desktop app**.
6. Download the JSON and save it as `~/.config/rune-mail/client_secret.json` (override the path with `RUNE_MAIL_CLIENT_SECRET`).

## Run

```sh
cargo run -p mail-core --bin rmail -- login        # browser flow, refresh token goes to the Keychain
cargo run -p mail-core --bin rmail -- sync         # first run: INBOX of the last 30 days
cargo run -p mail-core --bin rmail -- sync --days 90   # --days only matters for the first sync (or a full resync)
cargo run -p mail-core --bin rmail -- inbox --limit 20
cargo run -p mail-core --bin rmail -- thread <thread-id>   # ids are printed in brackets by inbox/search
cargo run -p mail-core --bin rmail -- search invoice
```

- Database: `~/Library/Application Support/rune-mail/mail.db` (override with `RUNE_MAIL_DB`).
- Keychain item: service `rune-mail`, account = your email address.
- `sync` after the first run is incremental (`history.list`); if Gmail has dropped the stored history id it re-syncs from scratch automatically.
- Only one process can write the database at a time (`rmail` or the app; lock file `mail.db.lock`); a second one fails fast with "database is open by another rune-mail process".
- Set `RUST_LOG=debug` for logs (tokens are never logged).
- `inbox`, `thread` and `search` only read the local database (read-only connection) and work offline.

## Tests

```sh
cargo test -p mail-core    # offline: fake Gmail server (wiremock), temp SQLite files
cargo test -p mail-core --release --lib -- --ignored --nocapture search_bench   # ~100k-message FTS timing
```

## Using mail-core from the app

```rust
let store = Store::open(&default_db_path())?;          // the one writer; takes <db>.lock
let gmail = GmailClient::new(Arc::new(OAuthTokenProvider::from_keyring(client, &account)?));

// push style (Rune): the callback runs on core threads and must never block
let core = Core::spawn_with(store, gmail, SyncOptions::default(), move |ev| {
    app_handle.update(move |state| state.apply(ev));   // unbounded queue, returns at once
});

// or pull style: a std::sync::mpsc::Receiver<Event> you can drain from any thread
// let (core, events) = Core::spawn(store, gmail, SyncOptions::default());
```

- The core runs on its own thread with a private tokio runtime. The `Store` lives on a separate writer thread and only runs short jobs, so a long sync never blocks a body fetch or a future optimistic write. A panic in a job or a task is contained and reported as an error. Create **one** `GmailClient`: its rate limiter is shared by everything the core does.
- `CoreHandle` is `Clone + Send` and never blocks: `sync_now()`, `set_focused(bool)` (request refresh on focus gain), `fetch_body_now(message_id)` (runs immediately, even during a sync; at most 4 at once, newest first), `apply(ops)`, `undo(group)`, `shutdown()`.
- Metadata sync runs about every 15 seconds regardless of focus. Failed passes increase the automatic retry interval up to eight times the polling interval. The Gmail client also honors server retry hints.
- Metadata sync and the body download are separate: polling continues while bodies download, and `SyncState::Idle` is sent once both are done.
- Events: `ThreadsChanged { ids, full_reload }` (batched, sent after the write commits), `BodyReady(id)` / `BodyFailed { id, offline }` (the answer to `fetch_body_now`), `SyncState(Idle | Syncing { phase } | Offline | Error(msg))`, `AuthRequired`, `OpFailed { group, thread, reason }` (an optimistic op failed permanently, or was refused at apply: re-read `thread`, show a notice, drop the undo toast for `group`), `Undone { group, ok }` (the answer to `undo`), `OpsPending(n)` (ops recorded but not yet dropped by sync; for the status line), and `Stopped`, the last event, sent after the database lock has been released.
- `NewInboxMail(count)` reports newly cached unread Inbox arrivals since the core started, after a successful incremental pass. Full sync, replay, and label-only changes are silent.
- Delivery contract: mailbox re-read hints carry no message contents; each is sent after the write it announces has committed; `Stopped` is always last; order is kept within one task but not across tasks (a `BodyReady` can arrive before the `ThreadsChanged` that announces its thread); the callback must not block and must not panic.
- Read data through your own `Store::open_readonly(path)` connection (`list_threads`, `get_thread`, `search`). On `ThreadsChanged` re-read those threads; on `full_reload` re-read every list.

### Write operations (M2)

```rust
use mail_core::{GroupId, Op};

// one user action over a visual selection = one undo group
let group: GroupId = core.apply(vec![
    Op::Archive { thread: id1.clone() },
    Op::Archive { thread: id2.clone() },
]);
// `u`: cancel queued ops and queue inverses for ops that may have reached Gmail
let undone: GroupId = core.undo(group);
```

- `Op` is thread-level and covers `Archive`, `MoveToInbox`, `Trash`, `Untrash`, `Spam`, `NotSpam`, `Star`, `Unstar`, `Read`, `Unread`, `AddLabel` and `RemoveLabel`. Star and unread target the last message outside TRASH, SPAM and DRAFT. Trash and spam drop INBOX locally, and `NotSpam` restores it. Archive, move to inbox, read, unstar, add/remove label and undo inverses use `messages.batchModify` over recorded message IDs, so replies that arrive later are untouched. Star and unread use `messages.modify`. Trash and untrash use `threads.trash` and `threads.untrash`. Spam and not-spam use `threads.modify`.
- `apply` never blocks and is optimistic: every op of the call is applied locally in one transaction (labels, thread summaries, unread counts; FTS untouched), recorded in a persistent `pending_ops` table with the exact previous label set of each touched message, announced by one `ThreadsChanged`, then queued. Labels are validated at apply: unknown label ids and labels Gmail alone sets (SENT, DRAFT, CHAT, `CATEGORY_*`) fail at once with `Event::OpFailed` — nothing applied, nothing sent.
- Rows move from **queued → in flight → confirmed**. The writer marks a row in flight before sending and commits confirmation after a successful response. Startup requeues in-flight rows for idempotent retry, including when Gmail received a request just before shutdown. Confirmed rows stay out of the sender.
- The sender picks a due head row from any thread, preserving order within each thread. Retryable failures, including network errors and 429/5xx, set a per-row `next_attempt_at`. A backing-off thread leaves other threads eligible, and a new apply wakes the sender. The queue's retry budget is 10 attempts. A 404 drops the row with a re-read hint.
- The shared Gmail limiter uses 100 quota units per second by default (6,000 per minute). M2 write costs are 50 for `messages.batchModify`, 5 for `messages.modify`, 10 for `threads.modify`, 20 for `threads.trash` and 10 for `threads.untrash`. The same limiter charges 1 for `getProfile` or `labels.list`, 10 for `threads.list`, 40 for metadata `threads.get`, 60 for raw `messages.get` and 2 for `history.list`.
- 401 goes through the token refresh path inside the client; a persistent dead token emits `AuthRequired` once per transition into that state (a successful sync pass or send clears it); other 4xx are permanent: the op is reverted locally from its recorded previous labels and `Event::OpFailed { group, thread, reason }` follows.
- `undo(group)`: the writer records each operation's actual label additions and removals per message for 60 s. These records survive sync cleanup of confirmed rows. Undo removes the group's queued rows and rebases other queued writes, then applies and queues inverse deltas for confirmed or in-flight effects. Failed and moot effects leave the log, and a failed original cancels its speculative inverse. Each inverse records its own pre-write labels so a failed inverse can revert independently. `Store::undoable(group)` exposes eligibility through a read-only connection. `Event::Undone { group, ok }` answers each undo, with `ok=false` for a consumed, expired or empty group.
- When history or full sync writes server state for a thread, the writer unwinds and reapplies queued and in-flight rows in the same transaction, refreshing their recorded bases. Confirmed rows are skipped during that rebase and drop at the end of a sync pass that reaches their confirmation history ID. Confirmations without a history ID, such as a successful `batchModify` or an undecodable 2xx response, take the next sync pass's valid history ID.
- `Event::OpsPending(n)` when the queue length changes (status line): n counts rows not yet dropped by a sync pass, so it reaches 0 one pass after everything landed.
- Schema v5 keeps operation IDs unique across queue removals, so a sender holding an ID cannot claim a different row. Upgrading a v2 database splits queued legacy restores into per-message label deltas in queue order. Pre-v5 undo entries expire on upgrade because they lack the history needed to distinguish successful effects from dropped ones.

### Drafts and outbox (M3)

- Use `Draft::new`, `Draft::reply`, `Draft::reply_all` or `Draft::forward` to build a draft and keep its local ID across edits. Call `save_draft` on edits and `delete_draft` on discard. `DraftsChanged` follows a local commit. Re-read `Store::list_drafts`, `draft_conflict` and `draft_failure` through the read-only store.
- The writer waits two quiet seconds before syncing a draft to Gmail. Local unsynced edits win conflicts. The client preserves a previous good copy if Gmail lists a new version that fails to decode, advances mailbox history and retries the draft on a later sync. Draft calls share the Gmail limiter at 5 units for list, 10 for create or delete, 15 for update and 100 for send.
- Stop pending autosave before calling `send(draft)`. `SendQueued { id, send_at }` reports the persisted deadline in Unix milliseconds. The delay defaults to ten seconds and `set_send_delay` applies to future sends. A `cancel_send(id)` request strictly before the deadline restores the draft even when SQLite commits it later. Re-read `list_outbox` and `outbox_status` on draft and send events.
- The writer records a send or draft-create attempt before dispatch. A never-started send resumes across restart even when overdue. Connection failures before transmission, rate limits and definitive HTTP 503 rejections can retry. A 401 still refreshes the access token. `Sent { id, thread }` follows delivery, with an empty thread ID when a 2xx response body cannot be decoded. A definitive permanent failure restores the draft and reports `SendFailed { id, reason }`.
- An interrupted send, read timeout or ambiguous server response triggers a Sent lookup with the stable Internet Message-ID from `SendId::message_id()`. A positive match completes the send. Without a match, the snapshot stays in the outbox with `OutboxStatus::Uncertain`, and `SendFailed` gives the reason. A held snapshot has no automatic resend or draft upload. A missing search result can reflect indexing delay or an unavailable lookup. Check Gmail's Sent folder or search for `rfc822msgid:<message-id>` before deciding whether to resend. [Gmail messages.list reference](https://developers.google.com/workspace/gmail/api/reference/rest/v1/users.messages/list)
- A draft create with an interrupted request or missing response body is held locally with a `draft_failure` reason, so autosave cannot issue another create. Check Gmail Drafts for the remote copy. After checking Gmail, use `recover_uncertain_draft` with the local draft ID to keep the snapshot editable without scheduling an upload, or `dismiss_uncertain_draft` to remove only the local held snapshot. Editing or sending a recovered snapshot is an explicit new operation.
- A Sent lookup requires a nonblank message ID to confirm delivery. Draft creates and updates require nonblank draft and message IDs. A create with missing IDs is held for review. An update returning a different draft ID fails and keeps the original association. An invalid draft listing aborts reconciliation and leaves the history checkpoint available for retry. If an older client marked a draft clean with a blank remote ID, reconciliation keeps the local copy with a warning and no scheduled upload.
- Importing HTML from another editor can discard unsupported formatting. Imported inline assets are ordinary files when resending. Mailbox addresses must be ASCII. Schema v6 records future attempts. Older queued rows lack an attempt marker. A crash between recording an attempt and making the request can also produce a held snapshot, and a remote draft created just before a lost response may appear separately when Gmail drafts sync.

The app can use `actor::LocalDraftWriter` in offline mode. It owns the write connection and queues
draft edits on the same store thread mechanism as the online core. It does not construct a Gmail
client or start network workers. Normal online startup later processes eligible SQLite draft rows.

### Local search (M4)

`Store::search(query, limit)` and `rmail search '<query>'` use the cached mailbox. Search
requires every clause to match the same message. It returns one row per thread, ordered
by the actual date of the newest matching message. Text excerpts highlight matching words
from that message. Filter-only and negative-only searches show its cached preview.
For a query starting with a minus sign, use `rmail search -- '-is:starred'` so the shell
passes the entire query and the CLI treats it as an argument.

- Use plain terms, quoted phrases and leading minus, such as `invoice "last quarter" -draft`.
  Unscoped text matches subject, sender, recipients or body. The last positive, unquoted
  text clause expands its trailing token as a prefix when the clause has at least three characters.
  Quotes and negative terms match full tokens. FTS punctuation is tokenized as text.
- `from:`, `to:` and `subject:` scope text to sender, To/Cc or subject. For example,
  `from:billing to:alice subject:"monthly report"`.
- `label:` accepts cached label IDs and display names case-insensitively. Quote display names
  with spaces. Spam and trash are excluded by default. A positive `label:spam` or `label:trash`
  allows that folder. `is:unread` and `is:starred` use current message labels.
- `has:attachment` checks cached attachment names. A message without downloaded attachment
  metadata can satisfy `-has:attachment`. Dates use the internal message timestamp at UTC
  midnight, with inclusive `after:` and exclusive `before:`. Use `YYYY-MM-DD` or `YYYY/MM/DD`.
- Empty searches, zero limits, malformed quotes and invalid or incomplete supported filters
  return no results. Other operator names are tokenized as ordinary text. Local syntax
  supports this subset of Gmail's operators and uses the local timezone-independent date
  boundaries above.

Run the warm release benchmark with
`cargo test -p mail-core --release --lib -- --ignored --nocapture search_bench`.

### Gmail search (M4)

`CoreHandle::search_remote(generation, query)` sends the original query as Gmail `q` using the
shared limiter. `cancel_remote_search()` clears the request. The core retains only the latest
request and stops following old pages when it is replaced or cancelled. A result already in the
event queue can arrive later, so consumers discard generations they have left.

Each submission inspects up to four pages and 50 distinct thread IDs, with at most three metadata
fetches in flight. Gmail matches already cached use current SQLite rows. Missing metadata is
inserted on the writer and announced after commit. If sync and search fetch the same thread, the
writer preserves the already cached version and any optimistic edits. A concurrent deletion or
an uncached label delta can invalidate a missing-thread import during the search. Readers fetch
bodies through the normal path when needed.

`Event::RemoteSearchFinished { generation, ids, failed }` returns the cached IDs in Gmail order.
It can carry partial results on failure. The event carries no query, request URL or Gmail error
text. The app can show a generic failure while keeping local matches available. Use
`Store::remote_search_summaries` to read current summaries without loading bodies and recheck
simple label constraints against current cache state.

### Mailbox listings (M4)

The existing listing methods accept label strings and also accept a `ThreadScope`. A
`ThreadScope::Folder` applies app folder visibility and counts unread messages in Spam
and Trash by their own membership. Other folder summaries use the normal thread unread
count. An Inbox folder uses the existing indexed Inbox membership, which sync and write
operations maintain. `ThreadScope::AllMail` includes threads with at least one message outside
spam, trash and drafts.

`Store::thread_window` returns the count, starting rank and rows from a single
SQLite snapshot. Pass no anchor for the first page. With an anchor, the page
starts at its current rank, moving up to fill the page near the end.

Use `mailbox_index` on a background read-only connection to get ordered thread cursors
and unread flags for a view. The app uses that snapshot for non-Inbox views and re-reads
touched IDs after commits. Window rows are loaded by ID without reading bodies. A snapshot
can scan the cache for broad views, including All Mail. There is no schema change.

The desktop app uses the same Desktop client JSON and Keychain service for all
accounts. It verifies the Google profile before saving credentials. The original
cache stays at its current path. Every additional account has its own database
with the same schema. Device sign-out stops the active writer, removes that
account's refresh token and keeps its cache and queues on disk.

`rmail` uses the database named by `RUNE_MAIL_DB` or the default `mail.db`.
Login verifies the owner before changing credentials. To use the CLI with
another account, give it that account's database path.

## Reading cached attachments

Use `Store::get_raw` on a read-only connection for the message's mailbox.
`mime::attachment_bytes(raw, ordinal, expected_name)` uses the zero-based
position in `ParsedMessage::attachment_names`, including duplicate names.
The parser excludes referenced inline content IDs and labels forwarded mail
with the nested subject and an .eml extension. Missing parts, mismatched names
and invalid transfer encodings yield None.

## Sending files

`Draft::attachments` contains immutable `Attachment` snapshots shared across
clones. Existing JSON draft and outbox records deserialize with an empty list.
New records store file bytes as base64 alongside the draft. Clean remote drafts
cached before file support are fetched again on the next draft sync. A malformed
or oversized import is rejected as a whole and retried on later sync.

Call `Draft::validate` for header, formatting and attachment checks before queuing. The
worker builds multipart/mixed only when files are present. It encodes each
filename using RFC 2231 and each body as wrapped base64. The MIME boundary
uses the stable send ID. The limits are 100 files and 20 MiB total before
encoding. `mime::forward_attachments` checks the complete visible filename
list before decoding the original raw message.

## Inline formatting (M12)

`Draft::formatting` carries a list of `FormatRange` values. Each style is
`TextStyle::Bold`, `Italic` or `Underline`. Each range starts and ends on
UTF-8 boundaries in `Draft::body` and excludes the ending byte. Empty or
invalid ranges fail validation. The field defaults to an empty list and
is omitted from JSON when empty, so preexisting drafts and outbox snapshots
retain the plain-text path. No migration is needed.

Formatted bodies use multipart/alternative, with UTF-8 plain text first and
HTML second. Both parts use quoted-printable. The encoder escapes the text
and emits only fixed wrapper, line break and style tags. It splits overlapping
ranges into balanced runs. Any attachments follow the complete alternative
inside multipart/mixed. Draft uploads and queued sends share the renderer.

Import restores only the supported inline tags in rune-mail's wrapper when
the decoded text matches the plain part. Rewritten or unrelated HTML falls
back to the ordinary text import. The app never saves raw HTML for later
delivery. Line endings normalize to LF on import.
