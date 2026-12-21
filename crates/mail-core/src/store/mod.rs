//! SQLite store: one writer (`Store::open`), any number of readers
//! (`Store::open_readonly`). WAL lets readers run while the writer commits.
//! The pending write-op queue and undo log live in [`pending`].

use std::collections::{BTreeSet, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, params};

use crate::error::{Error, Result};
use crate::gmail::Label;
use crate::mime::ParsedMessage;

mod listing;
pub use listing::ThreadScope;
mod pending;

pub use drafts::OutboxStatus;
pub use pending::{
    ApplyRefusal, ApplyReport, ConfirmReport, FailedOp, UNDO_WINDOW_MS, UndoOutcome,
};
use pending::{reapply_pending, unwind_pending};

pub const UNREAD: &str = "UNREAD";

// Append-only: v1 is the shipped baseline (pinned by `v1_schema_is_pinned`).
// Change the schema by adding a new entry, never by editing an old one.
const MIGRATIONS: &[&str] = &[
    // v1
    r#"
    CREATE TABLE labels (
        id   TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        kind TEXT NOT NULL DEFAULT ''
    );
    CREATE TABLE threads (
        id            TEXT PRIMARY KEY,
        subject       TEXT NOT NULL DEFAULT '',
        snippet       TEXT NOT NULL DEFAULT '',
        senders       TEXT NOT NULL DEFAULT '',
        last_date     INTEGER NOT NULL DEFAULT 0,
        message_count INTEGER NOT NULL DEFAULT 0,
        unread_count  INTEGER NOT NULL DEFAULT 0,
        history_id    TEXT
    );
    -- seq is the stable rowid shared with the fts table.
    CREATE TABLE messages (
        seq           INTEGER PRIMARY KEY,
        id            TEXT NOT NULL UNIQUE,
        thread_id     TEXT NOT NULL,
        internal_date INTEGER NOT NULL DEFAULT 0,
        snippet       TEXT NOT NULL DEFAULT '',
        subject       TEXT NOT NULL DEFAULT '',
        from_addr     TEXT NOT NULL DEFAULT '',
        to_addr       TEXT NOT NULL DEFAULT '',
        cc_addr       TEXT NOT NULL DEFAULT '',
        date_header   TEXT NOT NULL DEFAULT '',
        -- 0 = body not stored yet; 1 = stored (or deliberately empty)
        body_state    INTEGER NOT NULL DEFAULT 0,
        body_failures INTEGER NOT NULL DEFAULT 0,
        -- unix seconds; failed bodies are retried with exponential backoff
        body_next_at  INTEGER NOT NULL DEFAULT 0,
        -- rowid of this message in fts: newest message = largest key
        fts_key       INTEGER
    );
    CREATE UNIQUE INDEX messages_fts_key ON messages(fts_key);
    CREATE INDEX messages_thread ON messages(thread_id, internal_date);
    CREATE INDEX messages_pending ON messages(internal_date DESC) WHERE body_state = 0;
    CREATE TABLE message_labels (
        message_id TEXT NOT NULL,
        label_id   TEXT NOT NULL,
        PRIMARY KEY (message_id, label_id)
    ) WITHOUT ROWID;
    -- Denormalised membership so a label listing is one index range scan.
    CREATE TABLE thread_labels (
        label_id  TEXT NOT NULL,
        thread_id TEXT NOT NULL,
        last_date INTEGER NOT NULL,
        PRIMARY KEY (label_id, thread_id)
    ) WITHOUT ROWID;
    CREATE INDEX thread_labels_date ON thread_labels(label_id, last_date DESC, thread_id DESC);
    CREATE TABLE bodies (
        message_id       TEXT PRIMARY KEY,
        text             TEXT,
        html_unsanitized TEXT,
        raw              BLOB,
        attachment_names TEXT NOT NULL DEFAULT ''
    );
    CREATE TABLE sync_state (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL
    ) WITHOUT ROWID;
    CREATE VIRTUAL TABLE fts USING fts5(
        subject, sender, recipients, body,
        tokenize = 'unicode61 remove_diacritics 2',
        prefix = '3 4'
    );
    "#,
    // v2 (M2): pending optimistic write operations. `messages` is JSON
    // [{"id","base":[labels],"target":null|[labels]}]: the exact label set of
    // each touched message before the op, refreshed by every rebase, so
    // revert and undo always restore the newest known server state; `target`
    // is only set on "restore" rows (the inverse of a sent op).
    r#"
    CREATE TABLE pending_ops (
        id         INTEGER PRIMARY KEY,
        group_id   INTEGER NOT NULL,
        -- "archive" | "move_to_inbox" | "trash" | "untrash" | "star" |
        -- "unstar" | "read" | "unread" | "add_label" | "remove_label" |
        -- "restore"
        kind       TEXT NOT NULL,
        thread_id  TEXT NOT NULL,
        -- message id for star/unread: the thread's last message at apply time
        target_id  TEXT,
        -- label id for add_label/remove_label
        label      TEXT,
        messages   TEXT NOT NULL DEFAULT '[]',
        -- 1 while the request is in flight. Cleared on retryable failure and
        -- at startup: a crashed flight simply re-sends (all sends are
        -- idempotent). Kept on success until sync sees the effect, so undo
        -- can still invert a confirmed op.
        sent       INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX pending_ops_group ON pending_ops(group_id);
    -- the sender scans for the head (lowest unsent id per thread)
    CREATE INDEX pending_ops_head ON pending_ops(sent, id);
    CREATE INDEX pending_ops_thread ON pending_ops(thread_id, id);
    "#,
    // v3 (M2 review): explicit op states. v2's single `sent` bit meant both
    // "in flight" and "confirmed", so a restart re-sent confirmed ops and a
    // confirmed op could never leave the table without a lucky sync write.
    // The table is rebuilt (the shape changes too much for ADD COLUMN) and
    // every v2 row becomes queued again: the sends are idempotent. The undo
    // log keeps each group's per-message delta (labels it actually added /
    // removed at apply time), independent of sync, for a fixed window.
    r#"
    CREATE TABLE pending_ops_v3 (
        id         INTEGER PRIMARY KEY,
        group_id   INTEGER NOT NULL,
        kind       TEXT NOT NULL,
        thread_id  TEXT NOT NULL,
        -- message id for star/unread: the thread's last visible message
        target_id  TEXT,
        -- label id for add_label/remove_label
        label      TEXT,
        -- JSON [{"id","base":[labels]}]: the exact label set of each touched
        -- message before the op, refreshed by every rebase, so a permanent
        -- failure reverts to the newest known server state.
        messages   TEXT NOT NULL DEFAULT '[]',
        -- the per-message delta of modify_messages rows (undo inverses)
        adds       TEXT NOT NULL DEFAULT '[]',
        removes    TEXT NOT NULL DEFAULT '[]',
        -- 'queued' | 'in_flight' | 'confirmed'
        state      TEXT NOT NULL DEFAULT 'queued',
        -- the confirmation's history id; threads.* responses carry it, the
        -- others get the next sync pass's id. Confirmed rows drop when a
        -- pass's history id has reached it; they are never re-sent or
        -- re-applied over sync.
        confirm_history_id INTEGER,
        -- per-row scheduling: no thread's backoff blocks another's head
        next_attempt_at    INTEGER NOT NULL DEFAULT 0,
        attempts           INTEGER NOT NULL DEFAULT 0
    );
    INSERT INTO pending_ops_v3 (id, group_id, kind, thread_id, target_id, label, messages)
        SELECT id, group_id, kind, thread_id, target_id, label, messages
        FROM pending_ops;
    DROP TABLE pending_ops;
    ALTER TABLE pending_ops_v3 RENAME TO pending_ops;
    CREATE INDEX pending_ops_group ON pending_ops(group_id);
    -- the sender scans for the earliest due head row of any thread
    CREATE INDEX pending_ops_head ON pending_ops(state, next_attempt_at, id);
    CREATE INDEX pending_ops_thread ON pending_ops(thread_id, id);
    -- one row per undo group: JSON [{"thread","messages":[{"id","added":[],
    -- "removed":[]}]}], written at apply time, kept UNDO_WINDOW_MS.
    CREATE TABLE undo_log (
        group_id INTEGER PRIMARY KEY,
        at_ms    INTEGER NOT NULL,
        threads  TEXT NOT NULL DEFAULT '[]'
    );
    "#,
    // v4: a draft and its queued send are mutually exclusive.
    r#"
    CREATE TABLE drafts (
        id TEXT PRIMARY KEY,
        content TEXT NOT NULL,
        updated_at INTEGER NOT NULL,
        remote_id TEXT UNIQUE,
        remote_message TEXT,
        revision INTEGER NOT NULL DEFAULT 0,
        state TEXT NOT NULL CHECK(state IN ('clean','dirty','delete','send','failed')),
        due INTEGER,
        attempts INTEGER NOT NULL DEFAULT 0,
        send_id TEXT UNIQUE,
        send_at INTEGER,
        conflict INTEGER NOT NULL DEFAULT 0,
        failure TEXT
    );
    CREATE INDEX drafts_due ON drafts(due) WHERE due IS NOT NULL;
    "#,
    // v5: undo effects survive sync cleanup, and a speculative inverse can
    // be cancelled if its in-flight original fails.
    r#"
    CREATE TABLE pending_ops_v5 (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        group_id INTEGER NOT NULL,
        kind TEXT NOT NULL,
        thread_id TEXT NOT NULL,
        target_id TEXT,
        label TEXT,
        messages TEXT NOT NULL DEFAULT '[]',
        adds TEXT NOT NULL DEFAULT '[]',
        removes TEXT NOT NULL DEFAULT '[]',
        state TEXT NOT NULL DEFAULT 'queued',
        confirm_history_id INTEGER,
        next_attempt_at INTEGER NOT NULL DEFAULT 0,
        attempts INTEGER NOT NULL DEFAULT 0,
        undo_of INTEGER
    );
    INSERT INTO pending_ops_v5
        (id, group_id, kind, thread_id, target_id, label, messages, adds, removes,
         state, confirm_history_id, next_attempt_at, attempts)
        SELECT id, group_id, kind, thread_id, target_id, label, messages, adds, removes,
               state, confirm_history_id, next_attempt_at, attempts
        FROM pending_ops;
    DROP TABLE pending_ops;
    ALTER TABLE pending_ops_v5 RENAME TO pending_ops;
    CREATE INDEX pending_ops_group ON pending_ops(group_id);
    CREATE INDEX pending_ops_head ON pending_ops(state, next_attempt_at, id);
    CREATE INDEX pending_ops_thread ON pending_ops(thread_id, id);
    CREATE INDEX pending_ops_undo_of ON pending_ops(undo_of) WHERE undo_of IS NOT NULL;
    CREATE TABLE undo_effects (
        group_id INTEGER NOT NULL REFERENCES undo_log(group_id) ON DELETE CASCADE,
        op_id INTEGER NOT NULL,
        thread_id TEXT NOT NULL,
        messages TEXT NOT NULL,
        PRIMARY KEY (group_id, op_id)
    );
    CREATE INDEX undo_effects_thread ON undo_effects(thread_id);
    "#,
    // v6: a persisted marker distinguishes an interrupted non-idempotent
    // request from an overdue operation that was never attempted.
    r#"
    ALTER TABLE drafts ADD COLUMN attempt TEXT CHECK(attempt IN ('send', 'create'));
    "#,
];

#[derive(Debug, Clone)]
pub struct NewMessage {
    pub id: String,
    pub thread_id: String,
    pub internal_date: i64,
    pub snippet: String,
    pub subject: String,
    pub from: String,
    pub to: String,
    pub cc: String,
    pub date_header: String,
    pub labels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadSummary {
    pub id: String,
    pub subject: String,
    pub snippet: String,
    pub senders: String,
    /// Epoch milliseconds of the newest message.
    pub last_date: i64,
    pub message_count: u32,
    pub unread_count: u32,
}

impl ThreadSummary {
    pub fn unread(&self) -> bool {
        self.unread_count > 0
    }

    /// Keyset cursor to fetch the page after this row.
    pub fn cursor(&self) -> Cursor {
        Cursor {
            last_date: self.last_date,
            thread_id: self.id.clone(),
        }
    }
}

/// Position in a label listing (newest first).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    pub last_date: i64,
    pub thread_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Body {
    pub text: Option<String>,
    /// Untrusted; sanitize before rendering.
    pub html_unsanitized: Option<String>,
    pub attachment_names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredMessage {
    pub id: String,
    pub thread_id: String,
    pub internal_date: i64,
    pub snippet: String,
    pub subject: String,
    pub from: String,
    pub to: String,
    pub cc: String,
    pub date_header: String,
    pub labels: Vec<String>,
    pub body: Option<Body>,
}

impl StoredMessage {
    pub fn unread(&self) -> bool {
        self.labels.iter().any(|l| l == UNREAD)
    }
}

/// One message of `Store::thread_outline`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageStub {
    pub id: String,
    pub unread: bool,
    pub has_body: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadDetail {
    pub summary: ThreadSummary,
    pub messages: Vec<StoredMessage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub thread: ThreadSummary,
    /// Matching excerpt with hits wrapped in `[` `]`.
    pub excerpt: String,
}

pub struct Store {
    conn: Connection,
    /// Invalidates uncached thread snapshots that overlap remote deletions.
    pub(crate) import_epoch: u64,
    /// Held for the writer's lifetime; released when the Store drops.
    _lock: Option<File>,
}

/// `$HOME/Library/Application Support/rune-mail/mail.db`, or `RUNE_MAIL_DB`.
pub fn default_db_path() -> PathBuf {
    if let Ok(p) = std::env::var("RUNE_MAIL_DB") {
        return PathBuf::from(p);
    }
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rune-mail")
        .join("mail.db")
}

impl Store {
    /// Opens the single writer connection, creating and migrating the file.
    /// Takes an exclusive lock (`<db>.lock`) held until the Store is dropped,
    /// so a second writer (another sync, `rmail login`) fails fast with
    /// [`Error::Locked`]. Read-only opens never lock.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut lock_name = path.as_os_str().to_owned();
        lock_name.push(".lock");
        let lock_path = PathBuf::from(lock_name);
        let lock = File::options().create(true).append(true).open(&lock_path)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(Error::Locked(lock_path.display().to_string()));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let mut s = Self {
            conn,
            import_epoch: 0,
            _lock: Some(lock),
        };
        s.migrate()?;
        Ok(s)
    }

    /// Read-only connection for the UI. The file must already exist.
    pub fn open_readonly(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(Duration::from_secs(5))?;
        Ok(Self {
            conn,
            import_epoch: 0,
            _lock: None,
        })
    }

    pub fn schema_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    fn migrate(&mut self) -> Result<()> {
        let current = self.schema_version()? as usize;
        if current > MIGRATIONS.len() {
            return Err(Error::SchemaTooNew {
                found: current as i64,
                supported: MIGRATIONS.len() as i64,
            });
        }
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(current) {
            let tx = self.conn.transaction()?;
            tx.execute_batch(sql)?;
            if i == 4 {
                pending::upgrade_pending_ops(&tx)?;
            }
            tx.pragma_update(None, "user_version", i as i64 + 1)?;
            tx.commit()?;
        }
        Ok(())
    }

    // ---- sync_state -------------------------------------------------

    fn state(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM sync_state WHERE key = ?", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    fn set_state(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sync_state(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [key, value],
        )?;
        Ok(())
    }

    pub fn history_id(&self) -> Result<Option<String>> {
        self.state("history_id")
    }
    pub fn set_history_id(&self, id: &str) -> Result<()> {
        self.set_state("history_id", id)
    }
    pub fn account(&self) -> Result<Option<String>> {
        self.state("account")
    }
    pub fn set_account(&self, email: &str) -> Result<()> {
        self.set_state("account", email)
    }

    /// An ownerless store with mail or queued work cannot be claimed safely.
    pub fn has_mailbox_data(&self) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM threads) OR EXISTS (SELECT 1 FROM messages)
                 OR EXISTS (SELECT 1 FROM labels) OR EXISTS (SELECT 1 FROM drafts)
                 OR EXISTS (SELECT 1 FROM pending_ops) OR EXISTS (SELECT 1 FROM undo_log)
                 OR EXISTS (SELECT 1 FROM undo_effects)
                 OR EXISTS (SELECT 1 FROM sync_state WHERE key = 'history_id')",
            [],
            |row| row.get(0),
        )?)
    }

    // ---- labels -----------------------------------------------------

    pub fn upsert_labels(&mut self, labels: &[Label]) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut st = tx.prepare(
                "INSERT INTO labels(id, name, kind) VALUES(?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name, kind = excluded.kind",
            )?;
            for l in labels {
                st.execute([&l.id, &l.name, &l.kind])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn labels(&self) -> Result<Vec<Label>> {
        let mut st = self
            .conn
            .prepare("SELECT id, name, kind FROM labels ORDER BY name")?;
        let rows = st.query_map([], |r| {
            Ok(Label {
                id: r.get(0)?,
                name: r.get(1)?,
                kind: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    // ---- writes -----------------------------------------------------

    /// Makes `messages` the complete message set of `thread_id`: upserts them
    /// and drops local messages of that thread that are no longer listed.
    /// `history_id` is the thread's remote history id, used to skip refetches.
    /// Idempotent.
    pub fn upsert_thread(
        &mut self,
        thread_id: &str,
        history_id: Option<&str>,
        messages: &[NewMessage],
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        let keep: std::collections::HashSet<&str> =
            messages.iter().map(|m| m.id.as_str()).collect();
        let existing: Vec<String> = {
            let mut st = tx.prepare("SELECT id FROM messages WHERE thread_id = ?")?;
            st.query_map([thread_id], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?
        };
        for id in existing.iter().filter(|id| !keep.contains(id.as_str())) {
            remove_message(&tx, id)?;
        }
        for m in messages {
            upsert_message(&tx, m)?;
        }
        recompute_thread(&tx, thread_id)?;
        tx.execute(
            "UPDATE threads SET history_id = ?2 WHERE id = ?1",
            params![thread_id, history_id],
        )?;
        // the server state just replaced this thread: rebuild the pending
        // ops' effects on top, so a queued op is never shown as undone
        let _ = reapply_pending(&tx, thread_id)?;
        tx.commit()?;
        Ok(())
    }

    /// Remote history id recorded when the thread was last fetched.
    pub fn thread_history_id(&self, thread_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT history_id FROM threads WHERE id = ?",
                [thread_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    pub fn set_body(&mut self, message_id: &str, parsed: &ParsedMessage, raw: &[u8]) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO bodies(message_id, text, html_unsanitized, raw, attachment_names)
             VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(message_id) DO UPDATE SET text = excluded.text,
               html_unsanitized = excluded.html_unsanitized,
               raw = excluded.raw, attachment_names = excluded.attachment_names",
            params![
                message_id,
                parsed.text,
                parsed.html,
                raw,
                parsed.attachment_names.join("\n")
            ],
        )?;
        tx.execute(
            "UPDATE messages SET body_state = 1 WHERE id = ?",
            [message_id],
        )?;
        reindex(&tx, message_id)?;
        tx.commit()?;
        Ok(())
    }

    /// Records that a message has no usable body (for example, deleted
    /// remotely), so it is not fetched again.
    pub fn set_empty_body(&mut self, message_id: &str) -> Result<()> {
        self.set_body(message_id, &ParsedMessage::default(), &[])
    }

    /// Counts a failed body fetch and schedules the next try: 5 min, doubling,
    /// capped at one day. `now` is unix seconds.
    pub fn record_body_failure(&self, message_id: &str, now: i64) -> Result<()> {
        let failures: i64 = self
            .conn
            .query_row(
                "UPDATE messages SET body_failures = body_failures + 1 WHERE id = ?
                 RETURNING body_failures",
                [message_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(1);
        let backoff = (300i64 << (failures - 1).clamp(0, 20)).min(86_400);
        self.conn.execute(
            "UPDATE messages SET body_next_at = ? WHERE id = ?",
            params![now + backoff, message_id],
        )?;
        Ok(())
    }

    /// Messages without a body whose retry time has come, newest first. The
    /// WHERE clause must match the partial index `messages_pending`.
    pub fn messages_missing_body(&self, now: i64) -> Result<Vec<String>> {
        let mut st = self.conn.prepare(MISSING_BODY_SQL)?;
        Ok(st
            .query_map([now], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?)
    }

    /// True while the message exists locally without a stored body.
    pub fn needs_body(&self, message_id: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT body_state = 0 FROM messages WHERE id = ?",
                [message_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// Rolls back a transaction left open by a panicking job.
    pub fn recover(&self) {
        if !self.conn.is_autocommit() {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
    }

    pub fn thread_of_message(&self, message_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT thread_id FROM messages WHERE id = ?",
                [message_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub(crate) fn count_new_unread_inbox(
        &self,
        ids: &HashSet<String>,
        since: i64,
    ) -> Result<usize> {
        let mut query = self.conn.prepare(
            "SELECT EXISTS (
                SELECT 1 FROM messages m
                JOIN message_labels inbox ON inbox.message_id = m.id AND inbox.label_id = 'INBOX'
                JOIN message_labels unread ON unread.message_id = m.id AND unread.label_id = 'UNREAD'
                WHERE m.id = ?1 AND m.internal_date >= ?2 AND NOT EXISTS (
                    SELECT 1 FROM message_labels
                    WHERE message_id = m.id AND label_id IN ('DRAFT', 'SENT', 'SPAM', 'TRASH')
                )
            )",
        )?;
        let mut count = 0;
        for id in ids {
            count += usize::from(query.query_row(params![id, since], |row| row.get::<_, bool>(0))?);
        }
        Ok(count)
    }

    /// Returns the thread id if the message was known.
    pub fn delete_message(&mut self, id: &str) -> Result<Option<String>> {
        let tx = self.conn.transaction()?;
        let thread: Option<String> = tx
            .query_row("SELECT thread_id FROM messages WHERE id = ?", [id], |r| {
                r.get(0)
            })
            .optional()?;
        if let Some(t) = &thread {
            remove_message(&tx, id)?;
            recompute_thread(&tx, t)?;
        }
        tx.commit()?;
        self.import_epoch = self.import_epoch.wrapping_add(1);
        Ok(thread)
    }

    pub fn delete_thread(&mut self, thread_id: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        let ids: Vec<String> = {
            let mut st = tx.prepare("SELECT id FROM messages WHERE thread_id = ?")?;
            st.query_map([thread_id], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?
        };
        for id in ids {
            remove_message(&tx, &id)?;
        }
        // The thread is gone from the server: its ops (any state) are moot.
        tx.execute("DELETE FROM pending_ops WHERE thread_id = ?", [thread_id])?;
        tx.execute("DELETE FROM undo_effects WHERE thread_id = ?", [thread_id])?;
        recompute_thread(&tx, thread_id)?;
        tx.commit()?;
        self.import_epoch = self.import_epoch.wrapping_add(1);
        Ok(())
    }

    /// Local threads that are not in `listed` (sweep candidates of a full
    /// resync; the caller confirms each with Gmail before deleting).
    pub fn threads_not_in(&self, listed: &BTreeSet<String>) -> Result<Vec<String>> {
        let mut st = self.conn.prepare("SELECT id FROM threads")?;
        let all: Vec<String> = st
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        Ok(all.into_iter().filter(|id| !listed.contains(id)).collect())
    }

    /// Applies a history label delta to a locally known message. Returns the
    /// thread id, or `None` when the message is not stored. The delta is a
    /// partial server write, so the thread's pending ops are unwound first
    /// and re-applied on top in the same transaction.
    pub fn apply_label_change(
        &mut self,
        message_id: &str,
        add: &[String],
        remove: &[String],
    ) -> Result<Option<String>> {
        let tx = self.conn.transaction()?;
        let thread: Option<String> = tx
            .query_row(
                "SELECT thread_id FROM messages WHERE id = ?",
                [message_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(t) = &thread {
            unwind_pending(&tx, t)?;
            for l in add {
                tx.execute(
                    "INSERT OR IGNORE INTO message_labels(message_id, label_id) VALUES(?, ?)",
                    [message_id, l],
                )?;
            }
            for l in remove {
                tx.execute(
                    "DELETE FROM message_labels WHERE message_id = ? AND label_id = ?",
                    [message_id, l],
                )?;
            }
            let _ = reapply_pending(&tx, t)?;
        }
        tx.commit()?;
        if thread.is_none() {
            self.import_epoch = self.import_epoch.wrapping_add(1);
        }
        Ok(thread)
    }

    /// Drops everything: mail, labels, history id, account, pending ops.
    pub fn reset(&mut self) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute_batch(
            "DELETE FROM fts; DELETE FROM bodies; DELETE FROM message_labels;
             DELETE FROM thread_labels; DELETE FROM messages; DELETE FROM threads;
             DELETE FROM labels; DELETE FROM sync_state; DELETE FROM pending_ops;
             DELETE FROM undo_log; DELETE FROM drafts;",
        )?;
        tx.commit()?;
        self.import_epoch = self.import_epoch.wrapping_add(1);
        Ok(())
    }

    /// Records the logged-in account. If it differs from the stored one, all
    /// data of the old account is dropped first; returns whether that happened.
    pub fn switch_account(&mut self, email: &str) -> Result<bool> {
        let changed = self.account()?.is_some_and(|old| old != email);
        if changed {
            self.reset()?;
        }
        self.set_account(email)?;
        Ok(changed)
    }

    // ---- reads ------------------------------------------------------

    /// Loads a thread summary without reading its messages or bodies.
    pub fn thread_summary(&self, id: &str) -> Result<Option<ThreadSummary>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT id, subject, snippet, senders, last_date, message_count, unread_count
             FROM threads WHERE id = ?",
            )?
            .query_row([id], summary_from_row)
            .optional()?)
    }

    pub fn get_thread(&self, id: &str) -> Result<Option<ThreadDetail>> {
        // one read transaction: summary and messages come from one snapshot
        let tx = self.conn.unchecked_transaction()?;
        let summary = tx
            .query_row(
                "SELECT id, subject, snippet, senders, last_date, message_count, unread_count
                 FROM threads WHERE id = ?",
                [id],
                summary_from_row,
            )
            .optional()?;
        let Some(summary) = summary else {
            return Ok(None);
        };
        let mut st = tx.prepare(
            "SELECT m.id, m.thread_id, m.internal_date, m.snippet, m.subject, m.from_addr, m.to_addr,
                    m.cc_addr, m.date_header, b.message_id IS NOT NULL, b.text, b.html_unsanitized,
                    b.attachment_names
             FROM messages m LEFT JOIN bodies b ON b.message_id = m.id
             WHERE m.thread_id = ? ORDER BY m.internal_date, m.seq",
        )?;
        let mut labels_st = tx.prepare(
            "SELECT label_id FROM message_labels WHERE message_id = ? ORDER BY label_id",
        )?;
        let mut messages = Vec::new();
        let mut rows = st.query([id])?;
        while let Some(r) = rows.next()? {
            let mid: String = r.get(0)?;
            let has_body: bool = r.get(9)?;
            let text: Option<String> = r.get(10)?;
            let html: Option<String> = r.get(11)?;
            let names: Option<String> = r.get(12)?;
            let labels = labels_st
                .query_map([&mid], |l| l.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            messages.push(StoredMessage {
                thread_id: r.get(1)?,
                internal_date: r.get(2)?,
                snippet: r.get(3)?,
                subject: r.get(4)?,
                from: r.get(5)?,
                to: r.get(6)?,
                cc: r.get(7)?,
                date_header: r.get(8)?,
                body: has_body.then(|| Body {
                    text,
                    html_unsanitized: html,
                    attachment_names: names
                        .unwrap_or_default()
                        .lines()
                        .map(str::to_string)
                        .collect(),
                }),
                labels,
                id: mid,
            });
        }
        Ok(Some(ThreadDetail { summary, messages }))
    }

    /// The messages of a thread in reading order, without any body text: id, unread and whether
    /// the body is stored. For callers that only plan work (prefetch) and must not read bodies.
    pub fn thread_outline(&self, id: &str) -> Result<Vec<MessageStub>> {
        let mut st = self.conn.prepare(
            "SELECT m.id,
                    EXISTS(SELECT 1 FROM message_labels l WHERE l.message_id = m.id AND l.label_id = ?2),
                    EXISTS(SELECT 1 FROM bodies b WHERE b.message_id = m.id)
             FROM messages m WHERE m.thread_id = ?1 ORDER BY m.internal_date, m.seq",
        )?;
        let rows = st.query_map(params![id, UNREAD], |r| {
            Ok(MessageStub {
                id: r.get(0)?,
                unread: r.get(1)?,
                has_body: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn get_raw(&self, message_id: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .query_row(
                "SELECT raw FROM bodies WHERE message_id = ?",
                [message_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    /// Distinct cached correspondents in descending message frequency. Count an address
    /// once per message, even when it appears in several headers.
    pub fn correspondents(&self) -> Result<Vec<crate::Mailbox>> {
        use crate::compose::addresses;
        use mail_parser::MessageParser;
        use std::collections::{HashMap, HashSet};

        let account = self.account()?.unwrap_or_default().to_ascii_lowercase();
        let mut query = self
            .conn
            .prepare("SELECT from_addr,to_addr,cc_addr FROM messages")?;
        let mut rows = query.query([])?;
        let parser = MessageParser::default();
        let mut counts = HashMap::<String, (crate::Mailbox, usize)>::new();
        while let Some(row) = rows.next()? {
            let header = format!(
                "From: {}\r\nTo: {}\r\nCc: {}\r\n\r\n",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            );
            let Some(message) = parser.parse_headers(header.as_bytes()) else {
                continue;
            };
            let mut seen = HashSet::new();
            for candidate in [message.from(), message.to(), message.cc()]
                .into_iter()
                .flat_map(addresses)
            {
                let key = candidate.address.to_ascii_lowercase();
                if key == account || !key.contains('@') || !seen.insert(key.clone()) {
                    continue;
                }
                let entry = counts.entry(key).or_insert_with(|| (candidate.clone(), 0));
                if entry.0.name.is_none() && candidate.name.is_some() {
                    entry.0 = candidate;
                }
                entry.1 += 1;
            }
        }
        let mut ranked: Vec<_> = counts.into_iter().collect();
        ranked.sort_unstable_by(|(a, (_, n)), (b, (_, m))| m.cmp(n).then_with(|| a.cmp(b)));
        Ok(ranked
            .into_iter()
            .map(|(_, (mailbox, _))| mailbox)
            .collect())
    }
}

const MISSING_BODY_SQL: &str = "SELECT id FROM messages
     WHERE body_state = 0 AND body_next_at <= ?1 ORDER BY internal_date DESC";

fn summary_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ThreadSummary> {
    Ok(ThreadSummary {
        id: r.get(0)?,
        subject: r.get(1)?,
        snippet: r.get(2)?,
        senders: r.get(3)?,
        last_date: r.get(4)?,
        message_count: r.get(5)?,
        unread_count: r.get(6)?,
    })
}

fn upsert_message(tx: &Transaction<'_>, m: &NewMessage) -> Result<()> {
    tx.execute(
        "INSERT INTO messages(id, thread_id, internal_date, snippet, subject,
                              from_addr, to_addr, cc_addr, date_header)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(id) DO UPDATE SET thread_id = excluded.thread_id,
           internal_date = excluded.internal_date,
           snippet = excluded.snippet, subject = excluded.subject, from_addr = excluded.from_addr,
           to_addr = excluded.to_addr, cc_addr = excluded.cc_addr, date_header = excluded.date_header",
        params![
            m.id,
            m.thread_id,
            m.internal_date,
            m.snippet,
            m.subject,
            m.from,
            m.to,
            m.cc,
            m.date_header
        ],
    )?;
    tx.execute("DELETE FROM message_labels WHERE message_id = ?", [&m.id])?;
    for l in &m.labels {
        tx.execute(
            "INSERT OR IGNORE INTO message_labels(message_id, label_id) VALUES(?, ?)",
            [&m.id, l],
        )?;
    }
    reindex(tx, &m.id)
}

fn remove_message(tx: &Transaction<'_>, id: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM fts WHERE rowid = (SELECT fts_key FROM messages WHERE id = ?)",
        [id],
    )?;
    tx.execute("DELETE FROM message_labels WHERE message_id = ?", [id])?;
    tx.execute("DELETE FROM bodies WHERE message_id = ?", [id])?;
    tx.execute("DELETE FROM messages WHERE id = ?", [id])?;
    Ok(())
}

const MAX_KEY_DATE: i64 = i64::MAX / 1024 - 8;

/// (Re)builds the fts row of a message. The fts rowid is
/// `internal_date * 1024 + (seq & 1023)`, so rowid order is date order and a
/// search can stream newest-first and stop early.
fn reindex(tx: &Transaction<'_>, message_id: &str) -> Result<()> {
    let (seq, date, old): (i64, i64, Option<i64>) = tx.query_row(
        "SELECT seq, internal_date, fts_key FROM messages WHERE id = ?",
        [message_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    // absurd remote dates must not overflow the key arithmetic
    let date = date.clamp(0, MAX_KEY_DATE);
    if let Some(old) = old {
        tx.execute("DELETE FROM fts WHERE rowid = ?", [old])?;
    }
    // Keep an existing key while it still sits at this date (it may have been
    // bumped into the next millisecond by a collision); keys are unique, so
    // there is nothing else to check.
    let key = match old {
        Some(k) if k >= date * 1024 && k < date * 1024 + 2048 => k,
        _ => {
            let mut k = date * 1024 + (seq & 1023);
            while tx
                .query_row(
                    "SELECT 1 FROM messages WHERE fts_key = ? AND seq <> ?",
                    params![k, seq],
                    |_| Ok(()),
                )
                .optional()?
                .is_some()
            {
                k += 1;
            }
            tx.execute(
                "UPDATE messages SET fts_key = ? WHERE seq = ?",
                params![k, seq],
            )?;
            k
        }
    };
    tx.execute(
        "INSERT INTO fts(rowid, subject, sender, recipients, body)
         SELECT ?2, m.subject, m.from_addr, m.to_addr || ' ' || m.cc_addr, COALESCE(b.text, '')
         FROM messages m LEFT JOIN bodies b ON b.message_id = m.id WHERE m.id = ?1",
        params![message_id, key],
    )?;
    Ok(())
}

struct ThreadRow {
    subject: String,
    snippet: String,
    date: i64,
    from: String,
    unread: bool,
    hidden: bool,
}

/// Rebuilds the derived thread row and its label membership from messages.
/// TRASH and SPAM messages stay in the thread but do not drive the unread
/// count, snippet, sender list or date (unless every message is hidden).
/// Only the TRASH and SPAM views use per-label dates (their own newest
/// message); every other label uses the thread date, so a reply you sent
/// bumps the thread in INBOX as Gmail does.
pub(crate) fn recompute_thread(tx: &Transaction<'_>, thread_id: &str) -> Result<()> {
    tx.execute("DELETE FROM thread_labels WHERE thread_id = ?", [thread_id])?;
    let rows: Vec<ThreadRow> = {
        let mut st = tx.prepare(
            "SELECT subject, snippet, internal_date, from_addr,
                    EXISTS(SELECT 1 FROM message_labels l WHERE l.message_id = messages.id AND l.label_id = ?2),
                    EXISTS(SELECT 1 FROM message_labels l WHERE l.message_id = messages.id
                           AND l.label_id IN ('TRASH', 'SPAM'))
             FROM messages WHERE thread_id = ?1 ORDER BY internal_date, seq",
        )?;
        st.query_map(params![thread_id, UNREAD], |r| {
            Ok(ThreadRow {
                subject: r.get(0)?,
                snippet: r.get(1)?,
                date: r.get(2)?,
                from: r.get(3)?,
                unread: r.get(4)?,
                hidden: r.get(5)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?
    };
    let Some(first) = rows.first() else {
        tx.execute("DELETE FROM threads WHERE id = ?", [thread_id])?;
        return Ok(());
    };
    let visible: Vec<&ThreadRow> = if rows.iter().all(|r| r.hidden) {
        rows.iter().collect()
    } else {
        rows.iter().filter(|r| !r.hidden).collect()
    };
    let last = visible.last().expect("visible is never empty");
    let mut senders: Vec<String> = Vec::new();
    for r in &visible {
        let name = sender_name(&r.from);
        if !name.is_empty() && !senders.contains(&name) {
            senders.push(name);
        }
    }
    let last_date = visible.iter().map(|r| r.date).max().unwrap_or(0);
    let unread = visible.iter().filter(|r| r.unread).count() as i64;
    tx.execute(
        "INSERT INTO threads(id, subject, snippet, senders, last_date, message_count, unread_count)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(id) DO UPDATE SET subject = excluded.subject, snippet = excluded.snippet,
           senders = excluded.senders, last_date = excluded.last_date,
           message_count = excluded.message_count, unread_count = excluded.unread_count",
        params![
            thread_id,
            first.subject,
            last.snippet,
            senders.join(", "),
            last_date,
            rows.len() as i64,
            unread
        ],
    )?;
    tx.execute(
        "INSERT INTO thread_labels(label_id, thread_id, last_date)
         SELECT l.label_id, ?1,
                CASE WHEN l.label_id IN ('TRASH', 'SPAM') THEN MAX(m.internal_date) ELSE ?2 END
         FROM message_labels l JOIN messages m ON m.id = l.message_id WHERE m.thread_id = ?1
         GROUP BY l.label_id",
        params![thread_id, last_date],
    )?;
    Ok(())
}

/// `Ann <ann@x.com>` -> `Ann`; `ann@x.com` -> `ann@x.com`.
fn sender_name(from: &str) -> String {
    match from.split_once('<') {
        Some((name, _)) if !name.trim().is_empty() => name.trim().trim_matches('"').to_string(),
        Some((_, rest)) => rest.trim_end_matches('>').trim().to_string(),
        None => from.trim().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: &str, thread: &str, date: i64, labels: &[&str]) -> NewMessage {
        NewMessage {
            id: id.into(),
            thread_id: thread.into(),
            internal_date: date,
            snippet: format!("snippet {id}"),
            subject: format!("Subject {thread}"),
            from: "Ann <ann@example.com>".into(),
            to: "bob@example.com".into(),
            cc: String::new(),
            date_header: String::new(),
            labels: labels.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn put(s: &mut Store, thread: &str, msgs: &[NewMessage]) {
        s.upsert_thread(thread, None, msgs).unwrap();
    }

    fn open() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("mail.db")).unwrap();
        (dir, s)
    }

    fn inbox(s: &Store) -> Vec<ThreadSummary> {
        s.list_threads("INBOX", 100, None).unwrap()
    }

    #[test]
    fn migrations_set_user_version_and_are_rerunnable() {
        let (dir, s) = open();
        assert_eq!(s.schema_version().unwrap(), MIGRATIONS.len() as i64);
        drop(s);
        let s = Store::open(&dir.path().join("mail.db")).unwrap();
        assert_eq!(s.schema_version().unwrap(), MIGRATIONS.len() as i64);
        let mode: String = s
            .conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
    }

    /// Dumps a database's schema for pinning.
    fn schema_dump(c: &Connection) -> String {
        let mut st = c
            .prepare(
                "SELECT type || ' ' || name || ': ' || COALESCE(sql, '') FROM sqlite_master
                 WHERE name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .unwrap();
        let dump: Vec<String> = st
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        dump.join("\n") + "\n"
    }

    /// Pins the schema produced by running `migrations` on a fresh database.
    /// Regenerate on purpose with `UPDATE_SCHEMA_SNAPSHOT=1`.
    fn assert_schema_pinned(migrations: &[&str], file: &str) {
        let c = Connection::open_in_memory().unwrap();
        for m in migrations {
            c.execute_batch(m).unwrap();
        }
        let dump = schema_dump(&c);
        let path = format!("{}/src/{file}", env!("CARGO_MANIFEST_DIR"));
        if std::env::var("UPDATE_SCHEMA_SNAPSHOT").is_ok() {
            std::fs::write(&path, &dump).unwrap();
            panic!("schema snapshot updated; rerun without UPDATE_SCHEMA_SNAPSHOT");
        }
        assert_eq!(
            dump,
            std::fs::read_to_string(&path).unwrap(),
            "{file} changed"
        );
    }

    /// v1 is the shipped baseline: changing it must fail CI. Add a new
    /// migration instead.
    #[test]
    fn v1_schema_is_pinned() {
        assert_schema_pinned(&MIGRATIONS[..1], "schema_v1.snapshot");
    }

    /// v2 adds the M2 pending-ops queue; pinned the same way.
    #[test]
    fn v2_schema_is_pinned() {
        assert_schema_pinned(&MIGRATIONS[..2], "schema_v2.snapshot");
    }

    /// v3 rebuilds `pending_ops` with explicit op states plus the undo log.
    #[test]
    fn v3_schema_is_pinned() {
        assert_schema_pinned(&MIGRATIONS[..3], "schema_v3.snapshot");
    }

    #[test]
    fn v4_schema_is_pinned() {
        assert_schema_pinned(&MIGRATIONS[..4], "schema_v4.snapshot");
    }

    #[test]
    fn v5_schema_is_pinned() {
        assert_schema_pinned(&MIGRATIONS[..5], "schema_v5.snapshot");
    }

    #[test]
    fn v6_schema_is_pinned() {
        assert_schema_pinned(&MIGRATIONS[..6], "schema_v6.snapshot");
    }

    #[test]
    fn v2_pending_restore_upgrades_to_ordered_message_deltas() {
        use crate::ops::Kind;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v2.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..2] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 2).unwrap();
        conn.execute_batch(
            r#"INSERT INTO threads(id) VALUES ('t');
            INSERT INTO messages(id, thread_id) VALUES ('m1', 't'), ('m2', 't');
            INSERT INTO message_labels VALUES ('m1', 'INBOX'), ('m1', 'STARRED'), ('m2', 'INBOX');
            INSERT INTO pending_ops(id, group_id, kind, thread_id, messages, sent) VALUES
                (4, 4, 'restore', 't',
                 '[{"id":"m1","base":["STARRED"],"target":["INBOX","STARRED"]},
                   {"id":"m2","base":["INBOX","UNREAD"],"target":["INBOX"]}]', 1),
                (9, 9, 'archive', 't', '[{"id":"m2","base":["INBOX"]}]', 0);"#,
        )
        .unwrap();
        drop(conn);

        let mut store = Store::open(&path).unwrap();
        let first = store.next_pending_op(0).unwrap().unwrap();
        assert_eq!(first.kind, Kind::ModifyMessages);
        assert_eq!(first.group.0, 4);
        assert_eq!(first.messages[0].id, "m1");
        assert_eq!(first.messages[0].base, ["STARRED"]);
        assert_eq!(first.adds, ["INBOX"]);
        assert!(first.removes.is_empty());
        store.mark_pending_sent(first.id).unwrap();
        store.confirm_op(first.id, "t", false, &[], None).unwrap();

        let second = store.next_pending_op(0).unwrap().unwrap();
        assert_eq!(second.kind, Kind::ModifyMessages);
        assert_eq!(second.group.0, 4);
        assert_eq!(second.messages[0].id, "m2");
        assert!(second.adds.is_empty());
        assert_eq!(second.removes, ["UNREAD"]);
        store.fail_op(second.id, "t").unwrap();
        let thread = store.get_thread("t").unwrap().unwrap();
        assert_eq!(thread.messages[0].labels, ["INBOX", "STARRED"]);
        assert_eq!(thread.messages[1].labels, ["UNREAD"]);
        assert_eq!(
            store.next_pending_op(0).unwrap().unwrap().kind,
            Kind::Archive
        );
    }

    #[test]
    fn newer_schema_is_a_typed_error() {
        let (dir, s) = open();
        s.conn.pragma_update(None, "user_version", 99).unwrap();
        drop(s);
        let e = Store::open(&dir.path().join("mail.db")).err().unwrap();
        assert!(matches!(e, Error::SchemaTooNew { found: 99, .. }));
    }

    #[test]
    fn outline_matches_get_thread_without_reading_bodies() {
        let (_d, mut s) = open();
        put(
            &mut s,
            "t1",
            &[
                msg("m1", "t1", 10, &["INBOX"]),
                msg("m2", "t1", 20, &["INBOX", "UNREAD"]),
            ],
        );
        let outline = s.thread_outline("t1").unwrap();
        let detail = s.get_thread("t1").unwrap().unwrap();
        assert_eq!(outline.len(), detail.messages.len());
        for (o, m) in outline.iter().zip(&detail.messages) {
            assert_eq!(o.id, m.id);
            assert_eq!(o.unread, m.unread());
            assert_eq!(o.has_body, m.body.is_some());
        }
        assert!(outline[1].unread && !outline[0].unread);
        assert!(s.thread_outline("nope").unwrap().is_empty());
    }

    #[test]
    fn list_by_ids_and_unread_count_follow_the_label() {
        let (_d, mut s) = open();
        put(&mut s, "t1", &[msg("m1", "t1", 10, &["INBOX", "UNREAD"])]);
        put(&mut s, "t2", &[msg("m2", "t2", 20, &["INBOX"])]);
        put(&mut s, "t3", &[msg("m3", "t3", 30, &["SENT", "UNREAD"])]);
        let ids: Vec<String> = ["t1", "t2", "t3", "nope"].map(String::from).to_vec();
        let mut got: Vec<String> = s
            .list_threads_by_ids("INBOX", &ids)
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        got.sort();
        assert_eq!(got, ["t1", "t2"]);
        assert_eq!(s.unread_thread_count("INBOX").unwrap(), 1);
        assert_eq!(s.unread_thread_count("SENT").unwrap(), 1);
        assert_eq!(s.unread_thread_count("DRAFT").unwrap(), 0);
    }

    #[test]
    fn positions_ranks_and_reverse_pages() {
        let (_d, mut s) = open();
        for i in 0..10 {
            let t = format!("t{i}");
            put(
                &mut s,
                &t,
                &[msg(&format!("m{i}"), &t, 100 + i, &["INBOX"])],
            );
        }
        put(&mut s, "x", &[msg("mx", "x", 500, &["SENT", "UNREAD"])]);
        assert_eq!(s.count_threads("INBOX").unwrap(), 10);
        let all = s.list_threads("INBOX", 100, None).unwrap();
        for (i, t) in all.iter().enumerate() {
            let c = s.thread_cursor_at("INBOX", i as u64).unwrap().unwrap();
            assert_eq!(c, t.cursor());
            assert_eq!(s.thread_rank("INBOX", &c).unwrap(), i as u64);
        }
        assert!(s.thread_cursor_at("INBOX", 10).unwrap().is_none());
        for i in 0..10u64 {
            assert_eq!(
                s.thread_cursor_at_in("INBOX", i, 10).unwrap(),
                s.thread_cursor_at("INBOX", i).unwrap()
            );
        }
        assert!(s.thread_cursor_at_in("INBOX", 10, 10).unwrap().is_none());
        // A hint that is far off still gives the right row.
        for i in 0..10u64 {
            assert_eq!(
                s.thread_cursor_at_in("INBOX", i, 4).unwrap(),
                s.thread_cursor_at("INBOX", i).unwrap()
            );
        }
        let c5 = all[5].cursor();
        let above = s.list_threads_before("INBOX", 3, &c5).unwrap();
        assert_eq!(above, all[2..5]);
        assert_eq!(
            s.list_threads_before("INBOX", 3, &all[0].cursor()).unwrap(),
            []
        );
        assert_eq!(s.list_threads_before("INBOX", 99, &c5).unwrap(), all[..5]);
        // unread ids follow the label
        put(&mut s, "u", &[msg("mu", "u", 700, &["INBOX", "UNREAD"])]);
        assert_eq!(s.unread_thread_ids("INBOX").unwrap(), ["u"]);
    }

    #[test]
    fn upserts_are_idempotent() {
        let (_d, mut s) = open();
        let ms = [
            msg("m1", "t1", 10, &["INBOX", "UNREAD"]),
            msg("m2", "t1", 20, &["INBOX"]),
        ];
        put(&mut s, "t1", &ms);
        let first = s.get_thread("t1").unwrap().unwrap();
        put(&mut s, "t1", &ms);
        put(&mut s, "t1", &ms);
        assert_eq!(s.get_thread("t1").unwrap().unwrap(), first);
        assert_eq!(inbox(&s).len(), 1);
        let n: i64 = s
            .conn
            .query_row("SELECT COUNT(*) FROM fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 2);
    }

    #[test]
    fn upsert_keeps_body_and_drops_missing_messages() {
        let (_d, mut s) = open();
        put(
            &mut s,
            "t1",
            &[
                msg("m1", "t1", 10, &["INBOX"]),
                msg("m2", "t1", 20, &["INBOX"]),
            ],
        );
        s.set_body(
            "m2",
            &ParsedMessage {
                text: Some("kept".into()),
                ..Default::default()
            },
            b"r",
        )
        .unwrap();
        put(&mut s, "t1", &[msg("m2", "t1", 20, &["INBOX"])]);
        let t = s.get_thread("t1").unwrap().unwrap();
        assert_eq!(t.messages.len(), 1);
        assert!(t.messages[0].body.is_some());
        assert!(s.messages_missing_body(0).unwrap().is_empty());
    }

    #[test]
    fn list_orders_by_last_date_and_tracks_unread() {
        let (_d, mut s) = open();
        put(&mut s, "old", &[msg("a", "old", 100, &["INBOX"])]);
        put(&mut s, "new", &[msg("b", "new", 300, &["INBOX", "UNREAD"])]);
        put(
            &mut s,
            "mid",
            &[
                msg("c", "mid", 150, &["INBOX"]),
                msg("d", "mid", 200, &["INBOX", "UNREAD"]),
            ],
        );
        put(&mut s, "sent", &[msg("e", "sent", 999, &["SENT"])]);
        let l = inbox(&s);
        let ids: Vec<_> = l.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["new", "mid", "old"]);
        assert!(l[0].unread() && l[1].unread() && !l[2].unread());
        assert_eq!(l[1].message_count, 2);
        assert_eq!(l[1].snippet, "snippet d");
    }

    #[test]
    fn keyset_paging_walks_all_rows_including_date_ties() {
        let (_d, mut s) = open();
        for i in 0..7 {
            let id = format!("t{i}");
            put(
                &mut s,
                &id,
                &[msg(&format!("m{i}"), &id, 100 + (i / 2) as i64, &["INBOX"])],
            );
        }
        let mut seen = Vec::new();
        let mut cursor = None;
        loop {
            let page = s.list_threads("INBOX", 3, cursor.as_ref()).unwrap();
            let Some(last) = page.last() else { break };
            cursor = Some(last.cursor());
            seen.extend(page.into_iter().map(|t| t.id));
        }
        assert_eq!(seen, ["t6", "t5", "t4", "t3", "t2", "t1", "t0"]);
    }

    #[test]
    fn query_plans_use_indexes() {
        let (_d, s) = open();
        let plan = |sql: &str| -> String {
            let mut st = s
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            let rows: Vec<String> = st
                .query_map(
                    rusqlite::params_from_iter(std::iter::repeat_n("x", sql.matches('?').count())),
                    |r| r.get::<_, String>(3),
                )
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            rows.join(" | ")
        };
        let p = plan(
            "SELECT t.id FROM thread_labels tl JOIN threads t ON t.id = tl.thread_id
             WHERE tl.label_id = ?1 ORDER BY tl.last_date DESC, tl.thread_id DESC LIMIT ?2",
        );
        assert!(
            p.contains("thread_labels_date") && !p.contains("TEMP B-TREE"),
            "{p}"
        );
        let p = plan(MISSING_BODY_SQL);
        assert!(
            p.contains("messages_pending") && !p.contains("TEMP B-TREE"),
            "{p}"
        );
    }

    #[test]
    fn label_changes_update_unread_and_membership() {
        let (_d, mut s) = open();
        put(&mut s, "t", &[msg("m", "t", 1, &["INBOX", "UNREAD"])]);
        s.apply_label_change("m", &[], &["UNREAD".into()]).unwrap();
        assert!(!inbox(&s)[0].unread());
        s.apply_label_change("m", &[], &["INBOX".into()]).unwrap();
        assert!(inbox(&s).is_empty());
        assert_eq!(s.apply_label_change("nope", &[], &[]).unwrap(), None);
    }

    #[test]
    fn trash_and_spam_messages_do_not_drive_unread_or_snippet() {
        let (_d, mut s) = open();
        put(
            &mut s,
            "t",
            &[
                msg("m1", "t", 10, &["INBOX"]),
                msg("m2", "t", 20, &["TRASH", "UNREAD"]),
                msg("m3", "t", 30, &["SPAM", "UNREAD"]),
            ],
        );
        let l = inbox(&s);
        assert_eq!(l[0].unread_count, 0);
        assert_eq!(l[0].snippet, "snippet m1");
        assert_eq!(l[0].last_date, 10);
        assert_eq!(l[0].message_count, 3);
        assert_eq!(s.get_thread("t").unwrap().unwrap().messages.len(), 3);
        // the trash view still sorts by its own messages
        assert_eq!(s.list_threads("TRASH", 10, None).unwrap()[0].last_date, 20);
        // an all-trash thread falls back to its real data
        put(&mut s, "u", &[msg("n1", "u", 5, &["TRASH", "UNREAD"])]);
        assert_eq!(s.get_thread("u").unwrap().unwrap().summary.unread_count, 1);
    }

    #[test]
    fn delete_last_message_removes_thread() {
        let (_d, mut s) = open();
        put(&mut s, "t", &[msg("m", "t", 1, &["INBOX"])]);
        assert_eq!(s.delete_message("m").unwrap().as_deref(), Some("t"));
        assert!(s.get_thread("t").unwrap().is_none());
        assert!(inbox(&s).is_empty());
    }

    #[test]
    fn sweep_candidates_are_the_unlisted_threads() {
        let (_d, mut s) = open();
        put(&mut s, "a", &[msg("m1", "a", 1, &["INBOX"])]);
        put(&mut s, "b", &[msg("m2", "b", 2, &["INBOX"])]);
        let listed: BTreeSet<String> = ["a".to_string()].into();
        assert_eq!(s.threads_not_in(&listed).unwrap(), ["b"]);
    }

    #[test]
    fn switching_account_resets_data() {
        let (_d, mut s) = open();
        assert!(!s.switch_account("a@x.com").unwrap());
        put(&mut s, "t", &[msg("m", "t", 1, &["INBOX"])]);
        s.set_history_id("5").unwrap();
        s.upsert_labels(&[Label {
            id: "INBOX".into(),
            name: "INBOX".into(),
            kind: "system".into(),
        }])
        .unwrap();
        assert!(!s.switch_account("a@x.com").unwrap());
        assert_eq!(inbox(&s).len(), 1);
        assert!(s.switch_account("b@x.com").unwrap());
        assert!(inbox(&s).is_empty() && s.labels().unwrap().is_empty());
        assert_eq!(s.history_id().unwrap(), None);
        assert_eq!(s.account().unwrap().as_deref(), Some("b@x.com"));
    }

    #[test]
    fn fts_finds_body_subject_and_sender() {
        let (_d, mut s) = open();
        put(&mut s, "t1", &[msg("m1", "t1", 1, &["INBOX"])]);
        let mut other = msg("m2", "t2", 2, &["INBOX"]);
        other.subject = "Invoice March".into();
        other.from = "Billing <billing@acme.io>".into();
        put(&mut s, "t2", &[other]);
        s.set_body(
            "m1",
            &ParsedMessage {
                text: Some("the quarterly zeppelin report".into()),
                ..Default::default()
            },
            b"raw",
        )
        .unwrap();
        let hit = s.search("zeppelin", 10).unwrap();
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].thread.id, "t1");
        assert!(hit[0].excerpt.contains("[zeppelin]"));
        assert_eq!(s.search("invoice", 10).unwrap()[0].thread.id, "t2");
        assert_eq!(s.search("billing@acme.io", 10).unwrap()[0].thread.id, "t2");
        assert_eq!(s.search("zepp", 10).unwrap().len(), 1);
        assert!(s.search("nothing-here", 10).unwrap().is_empty());
        assert!(s.search("   ", 10).unwrap().is_empty());
        assert_eq!(s.search("\"weird", 10).unwrap().len(), 0);
        s.set_body(
            "m1",
            &ParsedMessage {
                text: Some("only dirigible now".into()),
                ..Default::default()
            },
            b"",
        )
        .unwrap();
        assert!(s.search("zeppelin", 10).unwrap().is_empty());
        assert_eq!(s.search("dirigible", 10).unwrap().len(), 1);
    }

    #[test]
    fn missing_bodies_raw_roundtrip_and_backoff() {
        let (_d, mut s) = open();
        put(
            &mut s,
            "t",
            &[msg("m", "t", 1, &["INBOX"]), msg("n", "t", 2, &["INBOX"])],
        );
        assert_eq!(s.messages_missing_body(0).unwrap(), ["n", "m"]);
        s.set_body(
            "m",
            &ParsedMessage {
                text: Some("hi".into()),
                ..Default::default()
            },
            b"RAW",
        )
        .unwrap();
        assert_eq!(s.get_raw("m").unwrap().unwrap(), b"RAW");
        let d = s.get_thread("t").unwrap().unwrap();
        assert_eq!(
            d.messages[0].body.as_ref().unwrap().text.as_deref(),
            Some("hi")
        );
        // failures push the retry time out exponentially (5 min, 10 min, ...)
        s.record_body_failure("n", 1000).unwrap();
        assert!(s.messages_missing_body(1000 + 299).unwrap().is_empty());
        assert_eq!(s.messages_missing_body(1000 + 300).unwrap(), ["n"]);
        s.record_body_failure("n", 2000).unwrap();
        assert!(s.messages_missing_body(2000 + 599).unwrap().is_empty());
        assert_eq!(s.messages_missing_body(2000 + 600).unwrap(), ["n"]);
        for _ in 0..30 {
            s.record_body_failure("n", 0).unwrap();
        }
        assert_eq!(
            s.messages_missing_body(86_400).unwrap(),
            ["n"],
            "capped at a day"
        );
    }

    #[test]
    fn second_writer_fails_fast_but_readers_work() {
        let (dir, s) = open();
        let path = dir.path().join("mail.db");
        assert!(matches!(Store::open(&path), Err(Error::Locked(_))));
        Store::open_readonly(&path).unwrap();
        drop(s);
        Store::open(&path).unwrap();
    }

    #[test]
    fn own_reply_bumps_thread_in_inbox_and_dates_agree() {
        let (_d, mut s) = open();
        put(&mut s, "a", &[msg("a1", "a", 100, &["INBOX"])]);
        put(
            &mut s,
            "b",
            &[
                msg("b1", "b", 50, &["INBOX"]),
                msg("b2", "b", 200, &["SENT"]),
            ],
        );
        let l = inbox(&s);
        assert_eq!(l[0].id, "b");
        assert_eq!(l[0].last_date, 200);
        assert_eq!(s.get_thread("b").unwrap().unwrap().summary.last_date, 200);
    }

    #[test]
    fn search_ignores_trash_and_spam_and_short_words_are_exact() {
        let (_d, mut s) = open();
        let mut a = msg("a1", "a", 10, &["INBOX"]);
        a.subject = "quarterly invoice".into();
        let mut b = msg("b1", "b", 20, &["TRASH"]);
        b.subject = "deleted invoice".into();
        let mut c = msg("c1", "c", 30, &["SPAM"]);
        c.subject = "spam invoice".into();
        put(&mut s, "a", &[a]);
        put(&mut s, "b", &[b]);
        put(&mut s, "c", &[c]);
        let hits = s.search("invoice", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].thread.id, "a");
        // "in" is not a prefix of "invoice"
        assert!(s.search("in", 10).unwrap().is_empty());
        assert_eq!(s.search("inv", 10).unwrap().len(), 1);
    }

    #[test]
    fn search_returns_newest_threads_first_across_batches() {
        let (_d, mut s) = open();
        for i in 0..450 {
            let id = format!("t{i}");
            let mut m = msg(&format!("m{i}"), &id, 1000 + i as i64, &["INBOX"]);
            m.subject = "common".into();
            put(&mut s, &id, &[m]);
        }
        let hits = s.search("common", 410).unwrap();
        assert_eq!(hits.len(), 410);
        assert_eq!(hits[0].thread.id, "t449");
        assert_eq!(hits[409].thread.id, "t40");
        assert!(hits[0].excerpt.contains("[common]"));
    }

    #[test]
    fn absurd_dates_do_not_overflow() {
        let (_d, mut s) = open();
        for (i, d) in [i64::MAX, i64::MIN, 1 << 62].into_iter().enumerate() {
            let id = format!("t{i}");
            put(&mut s, &id, &[msg(&format!("m{i}"), &id, d, &["INBOX"])]);
            put(&mut s, &id, &[msg(&format!("m{i}"), &id, d, &["INBOX"])]);
        }
        assert_eq!(s.search("subject", 10).unwrap().len(), 3);
    }

    #[test]
    fn search_limit_zero_is_empty() {
        let (_d, mut s) = open();
        put(&mut s, "t", &[msg("m", "t", 1, &["INBOX"])]);
        assert!(s.search("subject", 0).unwrap().is_empty());
    }

    #[test]
    fn colliding_keys_are_stable_across_reindex() {
        let (_d, mut s) = open();
        // same date, seq differing by 1024 would collide; force by many messages
        let ms: Vec<NewMessage> = (0..1100)
            .map(|i| msg(&format!("m{i}"), "t", 5, &["INBOX"]))
            .collect();
        put(&mut s, "t", &ms);
        let keys = |s: &Store| -> Vec<i64> {
            let mut st = s
                .conn
                .prepare("SELECT fts_key FROM messages ORDER BY seq")
                .unwrap();
            st.query_map([], |r| r.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        let before = keys(&s);
        put(&mut s, "t", &ms);
        assert_eq!(before, keys(&s));
        let uniq: std::collections::HashSet<_> = before.iter().collect();
        assert_eq!(uniq.len(), before.len());
    }

    #[test]
    fn date_change_keeps_fts_consistent() {
        let (_d, mut s) = open();
        let mut m = msg("m", "t", 10, &["INBOX"]);
        m.subject = "zeppelin".into();
        put(&mut s, "t", &[m.clone()]);
        m.internal_date = 99;
        put(&mut s, "t", &[m]);
        assert_eq!(s.search("zeppelin", 10).unwrap().len(), 1);
        let n: i64 = s
            .conn
            .query_row("SELECT COUNT(*) FROM fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn readonly_connection_sees_writes_and_cannot_write() {
        let (dir, mut s) = open();
        let ro = Store::open_readonly(&dir.path().join("mail.db")).unwrap();
        put(&mut s, "t", &[msg("m", "t", 1, &["INBOX"])]);
        assert_eq!(inbox(&ro).len(), 1);
        assert!(ro.get_thread("t").unwrap().is_some());
        assert!(ro.set_history_id("5").is_err());
    }

    #[test]
    fn fts5_is_available() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE VIRTUAL TABLE x USING fts5(a)")
            .unwrap();
    }

    /// Zipf corpus: 100k messages in 40k threads, ~30k-word vocabulary,
    /// ~1.7 KB bodies. `cargo test -p mail-core --release --lib -- --ignored --nocapture search_bench`
    #[test]
    #[ignore]
    fn search_bench() {
        let (dir, mut s) = open();
        const V: usize = 30_000;
        let mut vocab: Vec<String> = (0..V).map(|i| format!("w{i}")).collect();
        for (rank, w) in [
            (0, "the"),
            (2, "for"),
            (3, "t"),
            (6, "me"),
            (40, "thanks"),
            (150, "meeting"),
            (300, "project"),
            (800, "meetup"),
            (900, "invoice"),
        ] {
            vocab[rank] = w.into();
        }
        let mut cum = Vec::with_capacity(V);
        let mut acc = 0.0f64;
        for r in 0..V {
            acc += 1.0 / (r as f64 + 1.0);
            cum.push(acc);
        }
        let mut x: u64 = 88172645463325252;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let t0 = std::time::Instant::now();
        let mut n = 0u64;
        for t in 0..40_000u64 {
            let tid = format!("t{t}");
            let k = 2 + (t % 2) as usize + usize::from(t % 5 == 0); // ~2.5 per thread
            let ms: Vec<NewMessage> = (0..k)
                .map(|j| {
                    n += 1;
                    msg(
                        &format!("m{t}_{j}"),
                        &tid,
                        1_700_000_000_000 + (n * 60_000) as i64,
                        &["INBOX"],
                    )
                })
                .collect();
            s.upsert_thread(&tid, None, &ms).unwrap();
            for m in &ms {
                let words: Vec<&str> = (0..250)
                    .map(|_| {
                        let u = (next() >> 11) as f64 / (1u64 << 53) as f64 * acc;
                        vocab[cum.partition_point(|&c| c < u).min(V - 1)].as_str()
                    })
                    .collect();
                s.set_body(
                    &m.id,
                    &ParsedMessage {
                        text: Some(words.join(" ")),
                        ..Default::default()
                    },
                    b"",
                )
                .unwrap();
            }
        }
        println!("built {n} messages in {:?}", t0.elapsed());
        let reader = Store::open_readonly(&dir.path().join("mail.db")).unwrap();
        for q in [
            "the",
            "meeting",
            "t",
            "me",
            "mee",
            "invoice",
            "project meeting",
            "thanks for the",
            r#""thanks for" -invoice"#,
            "from:ann to:bob meeting",
            "subject:subject after:2024-01-01",
            "label:inbox -invoice",
            "-invoice",
            "before:2023-11-15",
            "is:starred",
            "has:attachment",
            "the is:starred",
            "the has:attachment",
        ] {
            let hits = reader.search(q, 50).unwrap().len();
            let mut timings = Vec::new();
            for _ in 0..5 {
                let t = std::time::Instant::now();
                assert_eq!(reader.search(q, 50).unwrap().len(), hits);
                timings.push(t.elapsed());
            }
            timings.sort_unstable();
            println!(
                "search {q:?}: {hits} hits, median {:?}, max {:?}",
                timings[2], timings[4]
            );
        }
    }
}

pub(crate) mod drafts;
mod search;
