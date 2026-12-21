//! The persistent write-op queue (`pending_ops`) and the undo log. Ops move
//! through explicit states — queued → in flight → confirmed (with the
//! response's history id) — and every rule below hangs off that state:
//!
//! - Queued and in-flight rows are re-applied on top of every sync write for
//!   their thread (a pending change is never shown as undone) and are never
//!   dropped by sync; they leave only by being sent and confirmed, cancelled
//!   by undo, failing permanently, or the thread disappearing remotely.
//! - Confirmed rows are never re-sent and never re-applied over sync. They
//!   drop when a sync pass's history id has reached their confirmation's
//!   history id; rows whose response carried none (batchModify, undecodable
//!   bodies) adopt the next pass's id.
//! - Undo works from the undo log: each group's per-message delta, recorded
//!   at apply time, independent of sync, kept [`UNDO_WINDOW_MS`]. Undo
//!   cancels the group's queued rows (local revert by delta) and applies the
//!   inverse delta of the rest as a new group of `modify_messages` rows, so
//!   later changes by other devices survive and `u u` works.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::error::Result;
use crate::ops::{
    FORBIDDEN_LABELS, GroupId, Kind, Op, PendingMsg, PendingOp, UndoDelta, UndoMsg, apply_delta,
};
use crate::store::Store;

/// How long a group stays undoable after the action.
pub const UNDO_WINDOW_MS: i64 = 60_000;

/// Result of [`Store::apply_ops`].
#[derive(Debug, Clone, Default)]
pub struct ApplyReport {
    /// Threads whose local state changed, sorted; one `ThreadsChanged`.
    pub touched: Vec<String>,
    /// Rows now in `pending_ops`.
    pub pending: usize,
    /// Ops refused outright (bad label): nothing was applied or sent for
    /// them; the caller reports each as `Event::OpFailed`.
    pub refusals: Vec<ApplyRefusal>,
}

/// One op of an apply that was refused, for `Event::OpFailed`.
#[derive(Debug, Clone)]
pub struct ApplyRefusal {
    pub thread: String,
    pub reason: String,
}

/// Result of [`Store::undo_ops`].
#[derive(Debug, Clone)]
pub struct UndoOutcome {
    /// False when the group had no log entry or its window had expired:
    /// nothing was touched.
    pub ok: bool,
    pub touched: Vec<String>,
    pub pending: usize,
}

/// Result of [`Store::confirm_op`].
#[derive(Debug, Clone, Copy)]
pub struct ConfirmReport {
    /// Whether the write changed any local label (`ThreadsChanged` hint).
    pub changed: bool,
    pub pending: usize,
}

/// What [`Store::fail_op`] reverted, for `Event::OpFailed`.
#[derive(Debug, Clone)]
pub struct FailedOp {
    pub group: u64,
    pub thread: String,
    pub pending: usize,
}

/// What [`Store::moot_op`] dropped, for the re-read hint.
#[derive(Debug, Clone)]
pub struct MootOp {
    pub thread: String,
    pub pending: usize,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl Store {
    /// Next undo group id to hand out. The high-water mark is persisted, so
    /// ids stay unique across restarts.
    pub fn op_group_next(&self) -> Result<u64> {
        let stored = stored_group_mark(&self.conn)?;
        let max_row: Option<i64> = self
            .conn
            .query_row("SELECT MAX(group_id) FROM pending_ops", [], |r| {
                r.get::<_, Option<i64>>(0)
            })
            .optional()?
            .flatten();
        Ok(stored.max(max_row.unwrap_or(0)) as u64 + 1)
    }

    /// Applies every op locally in this one transaction (labels, thread
    /// summaries, unread counts; FTS is untouched), records the group in
    /// `pending_ops` with the exact previous label set of each touched
    /// message, writes the group's per-message delta into the undo log, and
    /// returns the touched thread ids plus any ops refused outright. Unknown
    /// threads (and threads with no visible message to act on) are skipped:
    /// there is nothing to show, revert or send.
    pub fn apply_ops(&mut self, group: u64, ops: &[Op]) -> Result<ApplyReport> {
        let mut report = ApplyReport::default();
        let tx = self.conn.transaction()?;
        expire_undo_log(&tx, now_ms())?;
        tx.execute(
            "INSERT INTO undo_log(group_id, at_ms) VALUES(?1, ?2)",
            params![group as i64, now_ms()],
        )?;
        let mut touched = BTreeSet::new();
        for op in ops {
            let (kind, mut target, label) = op.parts();
            let thread = op.thread();
            if let Some(reason) = check_label(&tx, kind, label.as_deref()) {
                report.refusals.push(ApplyRefusal {
                    thread: thread.to_string(),
                    reason,
                });
                continue;
            }
            if kind.last_message_only() {
                // as Gmail does: the newest message that is not trashed,
                // spam or a draft (recompute_thread's visibility rule)
                target = tx
                    .query_row(
                        "SELECT m.id FROM messages m WHERE m.thread_id = ?1
                         AND NOT EXISTS (SELECT 1 FROM message_labels l
                                         WHERE l.message_id = m.id
                                           AND l.label_id IN ('TRASH', 'SPAM', 'DRAFT'))
                         ORDER BY m.internal_date DESC, m.seq DESC LIMIT 1",
                        [thread],
                        |r| r.get(0),
                    )
                    .optional()?;
            }
            let msgs = touched_messages(&tx, kind, thread, target.as_deref())?;
            if msgs.is_empty() {
                continue;
            }
            let (adds, removes) = kind.delta(label.as_deref());
            let mut effects = Vec::new();
            for (id, cur) in &msgs {
                let new = apply_delta(cur, &adds, &removes);
                let delta = UndoDelta::record(cur, &new);
                if !delta.is_empty() {
                    set_labels(&tx, id, &new)?;
                    effects.push(UndoMsg {
                        id: id.clone(),
                        delta,
                    });
                }
            }
            let recorded: Vec<PendingMsg> = msgs
                .iter()
                .map(|(id, base)| PendingMsg {
                    id: id.clone(),
                    base: base.clone(),
                    target: None,
                })
                .collect();
            tx.execute(
                "INSERT INTO pending_ops(kind, group_id, thread_id, target_id, label, messages)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    kind.as_str(),
                    group as i64,
                    thread,
                    target,
                    label,
                    serde_json::to_string(&recorded)?
                ],
            )?;
            if !effects.is_empty() {
                tx.execute(
                    "INSERT INTO undo_effects(group_id, op_id, thread_id, messages)
                     VALUES(?1, ?2, ?3, ?4)",
                    params![
                        group as i64,
                        tx.last_insert_rowid(),
                        thread,
                        serde_json::to_string(&effects)?
                    ],
                )?;
            }
            touched.insert(thread.to_string());
        }
        for t in &touched {
            recompute_thread_pub(&tx, t)?;
        }
        persist_group_mark(&tx, group)?;
        report.touched = touched.into_iter().collect();
        report.pending = pending_count_tx(&tx)?;
        tx.commit()?;
        Ok(report)
    }

    /// Whether the group can still be undone (read-only): the undo log
    /// entry exists and its window has not passed.
    pub fn undoable(&self, group: u64) -> bool {
        let at: Option<i64> = self
            .conn
            .query_row(
                "SELECT at_ms FROM undo_log u WHERE group_id = ?1
                 AND EXISTS (SELECT 1 FROM undo_effects e WHERE e.group_id = u.group_id)",
                [group as i64],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        let Some(at) = at else {
            return false;
        };
        now_ms().saturating_sub(at) <= UNDO_WINDOW_MS
    }

    /// Cancels queued operations and enqueues inverses for effects that
    /// may have reached Gmail. The log retains those effects after sync
    /// removes their pending rows.
    pub fn undo_ops(&mut self, group: u64, undo_group: u64) -> Result<UndoOutcome> {
        let tx = self.conn.transaction()?;
        expire_undo_log(&tx, now_ms())?;
        let group = group as i64;
        let effects = load_undo_effects(&tx, group)?;
        let mut touched = BTreeSet::new();
        if !effects.is_empty() {
            {
                let mut stmt = tx.prepare(
                    "SELECT DISTINCT thread_id FROM pending_ops WHERE group_id = ?1 AND state = 'queued'",
                )?;
                for thread in stmt.query_map([group], |row| row.get::<_, String>(0))? {
                    touched.insert(thread?);
                }
            }
            touched.extend(effects.iter().map(|effect| effect.thread.clone()));
            for thread in &touched {
                unwind_pending(&tx, thread)?;
            }
            tx.execute(
                "DELETE FROM pending_ops WHERE group_id = ?1 AND state = 'queued'",
                [group],
            )?;
            for thread in &touched {
                reapply_pending(&tx, thread)?;
            }
            enqueue_inverses(&tx, undo_group, &effects)?;
            for thread in &touched {
                recompute_thread_pub(&tx, thread)?;
            }
        }
        tx.execute("DELETE FROM undo_log WHERE group_id = ?", [group])?;
        persist_group_mark(&tx, undo_group)?;
        let pending = pending_count_tx(&tx)?;
        tx.commit()?;
        Ok(UndoOutcome {
            ok: !effects.is_empty(),
            touched: touched.into_iter().collect(),
            pending,
        })
    }

    /// A send came back 2xx: the row becomes confirmed, carrying the
    /// response's history id when it has one. `labels` is the response's
    /// authoritative post-op state for the touched messages (empty when the
    /// response carries none: batchModify, or a body that failed to decode —
    /// the change happened either way). The thread's other queued and
    /// in-flight rows are rebuilt on the new state. Returns whether any
    /// local label changed, for a `ThreadsChanged` hint.
    pub fn confirm_op(
        &mut self,
        op_id: i64,
        thread: &str,
        thread_scope: bool,
        labels: &[(String, Vec<String>)],
        history_id: Option<&str>,
    ) -> Result<ConfirmReport> {
        let tx = self.conn.transaction()?;
        let hid = history_id.and_then(|h| h.parse::<i64>().ok());
        tx.execute(
            "UPDATE pending_ops SET state = 'confirmed', confirm_history_id = ?2
             WHERE id = ?1",
            params![op_id, hid],
        )?;
        tx.execute(
            "UPDATE pending_ops SET undo_of = NULL WHERE undo_of = ?",
            [op_id],
        )?;
        // the remaining rows are rebuilt on the response's state
        unwind_pending(&tx, thread)?;
        let mut changed = false;
        for (id, ls) in labels {
            if !message_exists(&tx, id)? {
                continue;
            }
            if labels_of(&tx, id)? != *ls {
                set_labels(&tx, id, ls)?;
                changed = true;
            }
        }
        changed |= reapply_pending(&tx, thread)?;
        if thread_scope && let Some(h) = history_id {
            tx.execute(
                "UPDATE threads SET history_id = ?2 WHERE id = ?1",
                params![thread, h],
            )?;
        }
        let pending = pending_count_tx(&tx)?;
        tx.commit()?;
        Ok(ConfirmReport { changed, pending })
    }

    /// A send failed permanently: the op is reverted locally from its
    /// recorded base (the unwind also refreshes every other pending row of
    /// the thread) and dropped. `None` when the row was undone or mooted
    /// while the request was in flight.
    pub fn fail_op(&mut self, op_id: i64, thread: &str) -> Result<Option<FailedOp>> {
        let tx = self.conn.transaction()?;
        let row = load_row(&tx, op_id)?;
        let Some(row) = row else {
            tx.commit()?;
            return Ok(None);
        };
        unwind_pending(&tx, thread)?;
        discard_op(&tx, &row)?;
        reapply_pending(&tx, thread)?;
        let pending = pending_count_tx(&tx)?;
        tx.commit()?;
        Ok(Some(FailedOp {
            group: row.group,
            thread: row.thread,
            pending,
        }))
    }

    /// The thread no longer exists on Gmail (404): the row is moot —
    /// dropped with no failure notice. Keep its local effect until the next
    /// sync deletes the thread, and cancel any speculative inverse.
    pub fn moot_op(&mut self, op_id: i64) -> Result<Option<MootOp>> {
        let tx = self.conn.transaction()?;
        let row = load_row(&tx, op_id)?;
        let Some(row) = row else {
            tx.commit()?;
            return Ok(None);
        };
        tx.execute(
            "UPDATE pending_ops SET state = 'confirmed' WHERE id = ?",
            [op_id],
        )?;
        unwind_pending(&tx, &row.thread)?;
        discard_op(&tx, &row)?;
        reapply_pending(&tx, &row.thread)?;
        let pending = pending_count_tx(&tx)?;
        tx.commit()?;
        Ok(Some(MootOp {
            thread: row.thread,
            pending,
        }))
    }

    /// Marks one op as in flight; false when it was undone or mooted in the
    /// meantime, in which case the sender must not send it.
    pub fn mark_pending_sent(&mut self, id: i64) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE pending_ops SET state = 'in_flight' WHERE id = ?1 AND state = 'queued'",
            [id],
        )? == 1)
    }

    /// A retryable failure: the op goes back to the queue, due at
    /// `next_attempt_at`. Returns the attempt count after this one.
    pub fn requeue_op(&mut self, id: i64, next_attempt_at: i64) -> Result<u32> {
        self.conn.execute(
            "UPDATE pending_ops SET state = 'queued', next_attempt_at = ?2,
                    attempts = attempts + 1 WHERE id = ?1",
            params![id, next_attempt_at],
        )?;
        let attempts = self
            .conn
            .query_row("SELECT attempts FROM pending_ops WHERE id = ?", [id], |r| {
                r.get::<_, i64>(0)
            })
            .optional()?
            .unwrap_or(0);
        Ok(attempts as u32)
    }

    /// Startup: a previous session may have died with a request in flight.
    /// Those simply re-run (the sends are idempotent); confirmed rows stay
    /// confirmed and are never re-sent.
    pub fn clear_pending_inflight(&self) -> Result<()> {
        self.conn.execute(
            "UPDATE pending_ops SET state = 'queued' WHERE state = 'in_flight'",
            [],
        )?;
        Ok(())
    }

    /// The next op to send: the earliest due head row of any thread. The
    /// head is the lowest-id queued or in-flight row of its thread, so
    /// sends stay in order per thread while one thread's backoff never
    /// blocks another's.
    pub fn next_pending_op(&self, now: i64) -> Result<Option<PendingOp>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT id, group_id, kind, thread_id, target_id, label, messages, adds, removes,
                    attempts, state
             FROM pending_ops p
             WHERE {QUEUE_HEAD} AND p.next_attempt_at <= ?1
             ORDER BY p.next_attempt_at, p.id LIMIT 1"
        ))?;
        let raw = st
            .query_map(params![now], pending_row_raw)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(raw.into_iter().next().map(|r| r.op()))
    }

    /// When the earliest queued retry is due, for the sender's sleep.
    pub fn next_due_ms(&self) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT MIN(p.next_attempt_at) FROM pending_ops p WHERE {QUEUE_HEAD}"),
                [],
                |r| r.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Rows recorded but not confirmed by sync (status line).
    pub fn pending_count(&self) -> Result<usize> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM pending_ops", [], |r| {
                r.get::<_, i64>(0)
            })? as usize)
    }

    /// The end of a sync pass whose history id is `history_id`: confirmed
    /// rows whose response carried no id adopt it (the pass ran after
    /// them), and every confirmed row the pass has covered leaves the
    /// table. Also prunes expired undo-log entries. Returns how many rows
    /// dropped; the caller turns that into `OpsPending`.
    pub fn confirm_sync_pass(&mut self, history_id: Option<&str>) -> Result<usize> {
        let tx = self.conn.transaction()?;
        expire_undo_log(&tx, now_ms())?;
        let Some(h) = history_id.and_then(|s| s.parse::<i64>().ok()) else {
            tx.commit()?;
            return Ok(0);
        };
        tx.execute(
            "UPDATE pending_ops SET confirm_history_id = ?1
             WHERE state = 'confirmed' AND confirm_history_id IS NULL",
            [h],
        )?;
        let dropped = tx.execute(
            "DELETE FROM pending_ops WHERE state = 'confirmed' AND confirm_history_id <= ?1",
            [h],
        )?;
        tx.commit()?;
        Ok(dropped)
    }
}

/// One row of `pending_ops`, as the store works with it.
#[derive(Debug, Clone)]
struct PendingRow {
    id: i64,
    group: u64,
    kind: Kind,
    thread: String,
    target: Option<String>,
    label: Option<String>,
    messages: Vec<PendingMsg>,
    adds: Vec<String>,
    removes: Vec<String>,
    attempts: u32,
    /// Only queued and in-flight rows are mutable; confirmed rows are
    /// server truth and are skipped by every rebase.
    mutable: bool,
}

impl PendingRow {
    fn op(&self) -> PendingOp {
        PendingOp {
            id: self.id,
            group: GroupId(self.group),
            kind: self.kind,
            thread: self.thread.clone(),
            target: self.target.clone(),
            label: self.label.clone(),
            messages: self.messages.clone(),
            adds: self.adds.clone(),
            removes: self.removes.clone(),
            attempts: self.attempts,
        }
    }

    /// The labels one message has after this row's effect.
    fn effect(&self, current: &[String]) -> Vec<String> {
        match self.kind {
            Kind::ModifyMessages => apply_delta(current, &self.adds, &self.removes),
            k => {
                let (adds, removes) = k.delta(self.label.as_deref());
                apply_delta(current, &adds, &removes)
            }
        }
    }
}

const ROW_COLS: &str = "id, group_id, kind, thread_id, target_id, label, messages, adds, \
                        removes, attempts, state";

const QUEUE_HEAD: &str = "p.state = 'queued'
    AND NOT EXISTS (SELECT 1 FROM pending_ops q
                    WHERE q.thread_id = p.thread_id AND q.id < p.id
                      AND q.state IN ('queued', 'in_flight'))";

pub(super) fn upgrade_pending_ops(tx: &Transaction<'_>) -> Result<()> {
    // The old log did not record which removed rows succeeded or failed.
    // Its short-lived entries cannot safely produce remote inverses.
    tx.execute("DELETE FROM undo_log", [])?;
    let has_restores: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pending_ops WHERE kind = 'restore')",
        [],
        |row| row.get(0),
    )?;
    if !has_restores {
        return Ok(());
    }
    let rows = {
        let mut stmt = tx.prepare("SELECT id, kind, messages FROM pending_ops ORDER BY id")?;
        stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    // Allocate consecutive IDs in the old queue order, with room for
    // each legacy restore row to split into independently retried deltas.
    tx.execute("UPDATE pending_ops SET id = -id", [])?;
    let mut next = 1;
    for (id, kind, messages) in rows {
        if kind != "restore" {
            tx.execute("UPDATE pending_ops SET id = ?1 WHERE id = ?2", [next, -id])?;
            next += 1;
            continue;
        }
        let messages: Vec<PendingMsg> = serde_json::from_str(&messages)?;
        for mut message in messages {
            let Some(target) = message.target.take() else {
                continue;
            };
            let delta = UndoDelta::record(&message.base, &target);
            if delta.is_empty() {
                continue;
            }
            tx.execute(
                "INSERT INTO pending_ops(id, group_id, kind, thread_id, messages, adds, removes,
                                         state, confirm_history_id, next_attempt_at, attempts)
                 SELECT ?1, group_id, 'modify_messages', thread_id, ?2, ?3, ?4,
                        state, confirm_history_id, next_attempt_at, attempts
                 FROM pending_ops WHERE id = ?5",
                params![
                    next,
                    serde_json::to_string(&[message])?,
                    serde_json::to_string(&delta.added)?,
                    serde_json::to_string(&delta.removed)?,
                    -id,
                ],
            )?;
            next += 1;
        }
        tx.execute("DELETE FROM pending_ops WHERE id = ?", [-id])?;
    }
    Ok(())
}

fn pending_row_raw(r: &rusqlite::Row<'_>) -> rusqlite::Result<PendingRow> {
    let kind: String = r.get("kind")?;
    let messages: String = r.get("messages")?;
    let adds: String = r.get("adds")?;
    let removes: String = r.get("removes")?;
    let state: String = r.get("state")?;
    Ok(PendingRow {
        id: r.get("id")?,
        group: r.get::<_, i64>("group_id")? as u64,
        kind: Kind::parse(&kind).map_err(conv_err)?,
        thread: r.get("thread_id")?,
        target: r.get("target_id")?,
        label: r.get("label")?,
        messages: serde_json::from_str(&messages).map_err(conv_err)?,
        adds: serde_json::from_str(&adds).map_err(conv_err)?,
        removes: serde_json::from_str(&removes).map_err(conv_err)?,
        attempts: r.get::<_, i64>("attempts")? as u32,
        mutable: state != "confirmed",
    })
}

fn conv_err(e: impl std::error::Error + Send + Sync + 'static) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
}

fn load_thread_rows(tx: &Transaction<'_>, thread_id: &str) -> Result<Vec<PendingRow>> {
    let mut st = tx.prepare(&format!(
        "SELECT {ROW_COLS} FROM pending_ops WHERE thread_id = ? ORDER BY id"
    ))?;
    Ok(st
        .query_map([thread_id], pending_row_raw)?
        .collect::<std::result::Result<_, _>>()?)
}

fn load_row(tx: &Transaction<'_>, id: i64) -> Result<Option<PendingRow>> {
    let mut st = tx.prepare(&format!("SELECT {ROW_COLS} FROM pending_ops WHERE id = ?"))?;
    Ok(st
        .query_map([id], pending_row_raw)?
        .collect::<std::result::Result<Vec<_>, _>>()?
        .into_iter()
        .next())
}

fn discard_op(tx: &Transaction<'_>, row: &PendingRow) -> Result<()> {
    tx.execute(
        "DELETE FROM undo_effects WHERE group_id = ?1 AND op_id = ?2",
        params![row.group as i64, row.id],
    )?;
    tx.execute(
        "DELETE FROM pending_ops WHERE id = ?1 OR undo_of = ?1",
        [row.id],
    )?;
    Ok(())
}

pub(crate) fn message_exists(tx: &Transaction<'_>, id: &str) -> Result<bool> {
    Ok(tx
        .query_row("SELECT 1 FROM messages WHERE id = ?", [id], |_| Ok(()))
        .optional()?
        .is_some())
}

fn labels_of(tx: &Transaction<'_>, id: &str) -> Result<Vec<String>> {
    let mut st = tx.prepare_cached(
        "SELECT label_id FROM message_labels WHERE message_id = ? ORDER BY label_id",
    )?;
    Ok(st
        .query_map([id], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?)
}

fn set_labels(tx: &Transaction<'_>, id: &str, labels: &[String]) -> Result<()> {
    tx.execute("DELETE FROM message_labels WHERE message_id = ?", [id])?;
    let mut st = tx.prepare_cached(
        "INSERT OR IGNORE INTO message_labels(message_id, label_id) VALUES(?, ?)",
    )?;
    for l in labels {
        st.execute(params![id, l])?;
    }
    Ok(())
}

fn pending_count_tx(tx: &Transaction<'_>) -> Result<usize> {
    Ok(tx.query_row("SELECT COUNT(*) FROM pending_ops", [], |r| {
        r.get::<_, i64>(0)
    })? as usize)
}

fn stored_group_mark(conn: &Connection) -> Result<i64> {
    Ok(conn
        .query_row(
            "SELECT value FROM sync_state WHERE key = 'op_group'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0))
}

/// Keeps the persisted group-id high-water mark monotonic even if two
/// applies raced on the caller's side.
fn persist_group_mark(tx: &Transaction<'_>, group: u64) -> Result<()> {
    let cur = stored_group_mark(tx)?;
    if group as i64 > cur {
        tx.execute(
            "INSERT INTO sync_state(key, value) VALUES('op_group', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [group.to_string()],
        )?;
    }
    Ok(())
}

fn expire_undo_log(tx: &Transaction<'_>, now: i64) -> Result<()> {
    tx.execute(
        "DELETE FROM undo_log WHERE at_ms < ?1",
        params![now - UNDO_WINDOW_MS],
    )?;
    Ok(())
}

struct UndoEffect {
    thread: String,
    op_id: i64,
    state: Option<String>,
    messages: Vec<UndoMsg>,
}

fn load_undo_effects(tx: &Transaction<'_>, group: i64) -> Result<Vec<UndoEffect>> {
    let mut stmt = tx.prepare(
        "SELECT e.thread_id, e.op_id, p.state, e.messages FROM undo_effects e
         LEFT JOIN pending_ops p ON p.group_id = e.group_id AND p.id = e.op_id
         WHERE e.group_id = ?1 ORDER BY e.op_id DESC",
    )?;
    let rows = stmt.query_map([group], |row| {
        let raw: String = row.get(3)?;
        Ok(UndoEffect {
            thread: row.get(0)?,
            op_id: row.get(1)?,
            state: row.get(2)?,
            messages: serde_json::from_str(&raw).map_err(conv_err)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

fn enqueue_inverses(tx: &Transaction<'_>, group: u64, effects: &[UndoEffect]) -> Result<()> {
    let mut confirmed: BTreeMap<&str, BTreeMap<String, UndoDelta>> = BTreeMap::new();
    for effect in effects {
        match effect.state.as_deref() {
            Some("queued") => {}
            // This inverse depends on the original succeeding. Keep it
            // separate so permanent failure can discard only its deltas.
            Some("in_flight") => {
                enqueue_inverse(
                    tx,
                    group,
                    &effect.thread,
                    &effect.messages,
                    Some(effect.op_id),
                )?;
            }
            _ => {
                let thread = confirmed.entry(&effect.thread).or_default();
                for message in &effect.messages {
                    thread
                        .entry(message.id.clone())
                        .or_default()
                        .compose(&message.delta);
                }
            }
        }
    }
    for (thread, deltas) in confirmed {
        let messages: Vec<_> = deltas
            .into_iter()
            .filter(|(_, delta)| !delta.is_empty())
            .map(|(id, delta)| UndoMsg { id, delta })
            .collect();
        enqueue_inverse(tx, group, thread, &messages, None)?;
    }
    Ok(())
}

fn enqueue_inverse(
    tx: &Transaction<'_>,
    group: u64,
    thread: &str,
    effects: &[UndoMsg],
    undo_of: Option<i64>,
) -> Result<()> {
    let mut batches: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for message in effects {
        if !message_exists(tx, &message.id)? {
            continue;
        }
        let base = labels_of(tx, &message.id)?;
        let adds = &message.delta.removed;
        let removes = &message.delta.added;
        let restored = apply_delta(&base, adds, removes);
        if restored != base {
            set_labels(tx, &message.id, &restored)?;
        }
        batches
            .entry((adds, removes))
            .or_default()
            .push(PendingMsg {
                id: message.id.clone(),
                base,
                target: None,
            });
    }
    for ((adds, removes), messages) in batches {
        tx.execute(
            "INSERT INTO pending_ops(kind, group_id, thread_id, messages, adds, removes, undo_of)
             VALUES('modify_messages', ?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                group as i64,
                thread,
                serde_json::to_string(&messages)?,
                serde_json::to_string(adds)?,
                serde_json::to_string(removes)?,
                undo_of,
            ],
        )?;
    }
    Ok(())
}

/// A label op's label must be known (when the account has any labels) and
/// must not be one Gmail only sets itself. Returns the refusal reason.
fn check_label(tx: &Transaction<'_>, kind: Kind, label: Option<&str>) -> Option<String> {
    if !matches!(kind, Kind::AddLabel | Kind::RemoveLabel) {
        return None;
    }
    let Some(label) = label else {
        return Some("missing label".into());
    };
    if FORBIDDEN_LABELS.contains(&label) || label.starts_with("CATEGORY_") {
        return Some(format!("label {label} cannot be applied"));
    }
    let known: i64 = tx
        .query_row("SELECT COUNT(*) FROM labels", [], |r| r.get(0))
        .unwrap_or(0);
    if known > 0 {
        let present: Option<i64> = tx
            .query_row("SELECT 1 FROM labels WHERE id = ?", [label], |r| r.get(0))
            .unwrap_or(None);
        if present.is_none() {
            return Some(format!("unknown label {label}"));
        }
    }
    None
}

/// The messages an op touches, with their current labels as the base.
fn touched_messages(
    tx: &Transaction<'_>,
    kind: Kind,
    thread: &str,
    target: Option<&str>,
) -> Result<Vec<(String, Vec<String>)>> {
    if kind.last_message_only() {
        let Some(id) = target else {
            return Ok(Vec::new());
        };
        return Ok(vec![(id.to_string(), labels_of(tx, id)?)]);
    }
    let ids: Vec<String> = {
        let mut st =
            tx.prepare("SELECT id FROM messages WHERE thread_id = ? ORDER BY internal_date, seq")?;
        st.query_map([thread], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?
    };
    ids.iter()
        .map(|id| Ok((id.clone(), labels_of(tx, id)?)))
        .collect()
}

/// Strips every queued or in-flight op's local effect from a thread, in
/// reverse id order, by restoring each row's recorded bases. Confirmed rows
/// are skipped: their effect is server truth now. After this the thread
/// shows the last known server state (plus writes made since).
pub(crate) fn unwind_pending(tx: &Transaction<'_>, thread_id: &str) -> Result<()> {
    let rows = load_thread_rows(tx, thread_id)?;
    for row in rows.iter().rev() {
        if !row.mutable {
            continue;
        }
        for m in &row.messages {
            if message_exists(tx, &m.id)? {
                set_labels(tx, &m.id, &m.base)?;
            }
        }
    }
    Ok(())
}

/// Replays a thread's queued and in-flight ops on top of just-written server
/// state, in id order, refreshing each row's recorded base so a permanent
/// failure reverts to the newest known server state. Confirmed rows are
/// skipped entirely. Never drops a row: queued rows leave only by being
/// confirmed, cancelled by undo, or failing permanently. Returns whether
/// any label changed.
pub(crate) fn reapply_pending(tx: &Transaction<'_>, thread_id: &str) -> Result<bool> {
    let rows = load_thread_rows(tx, thread_id)?;
    let mut changed = false;
    for row in rows {
        if !row.mutable {
            continue;
        }
        let mut msgs = row.messages.clone();
        let mut row_changed = false;
        for m in &mut msgs {
            if !message_exists(tx, &m.id)? {
                continue;
            }
            let cur = labels_of(tx, &m.id)?;
            m.base = cur.clone();
            let new = row.effect(&cur);
            if new != cur {
                set_labels(tx, &m.id, &new)?;
                row_changed = true;
            }
        }
        if msgs != row.messages {
            tx.execute(
                "UPDATE pending_ops SET messages = ?2 WHERE id = ?1",
                params![row.id, serde_json::to_string(&msgs)?],
            )?;
        }
        changed |= row_changed;
    }
    recompute_thread_pub(tx, thread_id)?;
    Ok(changed)
}

fn recompute_thread_pub(tx: &Transaction<'_>, thread_id: &str) -> Result<()> {
    crate::store::recompute_thread(tx, thread_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::NewMessage;

    const LABELS_JSON: &str = "[{\"id\":\"Label_1\",\"name\":\"Work\",\"kind\":\"user\"},{\"id\":\"INBOX\",\"name\":\"INBOX\",\"kind\":\"system\"}]";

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

    fn open() -> (tempfile::TempDir, Store) {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(&d.path().join("mail.db")).unwrap();
        (d, s)
    }

    fn labels_of_msg(s: &Store, id: &str) -> Vec<String> {
        let t = s.thread_of_message(id).unwrap().unwrap();
        s.get_thread(&t)
            .unwrap()
            .unwrap()
            .messages
            .iter()
            .find(|m| m.id == id)
            .unwrap()
            .labels
            .clone()
    }

    #[test]
    fn ops_apply_locally_and_record_the_exact_bases() {
        let (_d, mut s) = open();
        s.upsert_thread(
            "t",
            None,
            &[
                msg("m1", "t", 10, &["INBOX", "UNREAD"]),
                msg("m2", "t", 20, &["INBOX"]),
            ],
        )
        .unwrap();
        let r = s.apply_ops(7, &[Op::Star { thread: "t".into() }]).unwrap();
        assert_eq!(r.touched, ["t"]);
        assert_eq!(r.pending, 1);
        assert!(r.refusals.is_empty());
        // star goes to the last visible message only, as Gmail does
        assert_eq!(labels_of_msg(&s, "m2"), ["INBOX", "STARRED"]);
        assert_eq!(labels_of_msg(&s, "m1"), ["INBOX", "UNREAD"]);
        // the row records m2's exact previous labels
        let op = s.next_pending_op(i64::MAX).unwrap().unwrap();
        assert_eq!(
            serde_json::to_string(&op.messages).unwrap(),
            r#"[{"id":"m2","base":["INBOX"]}]"#
        );
        assert_eq!(op.attempts, 0);
        // a group over several threads is one transaction and one report
        s.upsert_thread("u", None, &[msg("n1", "u", 5, &["INBOX"])])
            .unwrap();
        let r = s
            .apply_ops(
                8,
                &[
                    Op::Archive { thread: "t".into() },
                    Op::Read { thread: "u".into() },
                ],
            )
            .unwrap();
        assert_eq!(r.touched, ["t", "u"]);
        assert_eq!(r.pending, 3);
        assert_eq!(labels_of_msg(&s, "m1"), ["UNREAD"]);
        assert_eq!(labels_of_msg(&s, "n1"), ["INBOX"]);
    }

    #[test]
    fn ops_on_unknown_threads_are_skipped() {
        let (_d, mut s) = open();
        let r = s
            .apply_ops(
                1,
                &[Op::Archive {
                    thread: "ghost".into(),
                }],
            )
            .unwrap();
        assert!(r.touched.is_empty());
        assert_eq!(r.pending, 0);
        assert!(!s.undoable(1), "nothing to undo");
    }

    #[test]
    fn star_and_unread_target_the_last_visible_message() {
        let (_d, mut s) = open();
        s.upsert_thread(
            "t",
            None,
            &[
                msg("m1", "t", 10, &["INBOX"]),
                msg("m2", "t", 20, &["TRASH"]),
            ],
        )
        .unwrap();
        s.upsert_thread(
            "u",
            None,
            &[
                msg("n1", "u", 10, &["INBOX"]),
                msg("d1", "u", 20, &["DRAFT"]),
            ],
        )
        .unwrap();
        s.apply_ops(1, &[Op::Unread { thread: "t".into() }])
            .unwrap();
        s.apply_ops(2, &[Op::Star { thread: "u".into() }]).unwrap();
        // the trashed and draft messages are not targets
        assert_eq!(
            s.next_pending_op(i64::MAX).unwrap().unwrap().target,
            Some("m1".into())
        );
        assert_eq!(
            s.pending_count().unwrap(),
            2,
            "the second row is behind the first thread's head"
        );
        let rows = load_thread_rows(&s.conn.transaction().unwrap(), "u").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].target.as_deref(), Some("n1"));
        assert_eq!(labels_of_msg(&s, "m1"), ["INBOX", "UNREAD"]);
        assert_eq!(labels_of_msg(&s, "n1"), ["INBOX", "STARRED"]);
    }

    #[test]
    fn bad_labels_are_refused_at_apply() {
        let (_d, mut s) = open();
        s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX"])])
            .unwrap();
        let labels: Vec<crate::gmail::Label> =
            serde_json::from_str(LABELS_JSON).expect("static json parses");
        s.upsert_labels(&labels).unwrap();
        let r = s
            .apply_ops(
                1,
                &[
                    Op::AddLabel {
                        thread: "t".into(),
                        label: "SENT".into(),
                    },
                    Op::Archive { thread: "t".into() },
                ],
            )
            .unwrap();
        // SENT is refused, the archive in the same call still applies
        assert_eq!(r.refusals.len(), 1);
        assert!(r.refusals[0].reason.contains("cannot be applied"));
        assert_eq!(r.touched, ["t"]);
        let r = s
            .apply_ops(
                2,
                &[Op::AddLabel {
                    thread: "t".into(),
                    label: "Label_9".into(),
                }],
            )
            .unwrap();
        assert_eq!(r.pending, 1, "only the earlier row: the op was refused");
        assert!(r.refusals[0].reason.contains("unknown label"));
        assert_eq!(labels_of_msg(&s, "m1"), Vec::<String>::new());
    }

    #[test]
    fn undo_before_send_reverts_by_delta_and_cancels_the_rows() {
        let (_d, mut s) = open();
        s.upsert_thread(
            "t",
            None,
            &[
                msg("m1", "t", 10, &["INBOX", "UNREAD"]),
                msg("m2", "t", 20, &["INBOX"]),
            ],
        )
        .unwrap();
        let r = s
            .apply_ops(
                1,
                &[
                    Op::Archive { thread: "t".into() },
                    Op::Read { thread: "t".into() },
                ],
            )
            .unwrap();
        assert_eq!(r.pending, 2);
        assert_eq!(labels_of_msg(&s, "m1"), Vec::<String>::new());
        assert!(s.undoable(1));
        let r = s.undo_ops(1, 2).unwrap();
        assert!(r.ok);
        assert_eq!(r.touched, ["t"]);
        assert_eq!(r.pending, 0, "queued rows are cancelled");
        assert_eq!(labels_of_msg(&s, "m1"), ["INBOX", "UNREAD"]);
        assert_eq!(labels_of_msg(&s, "m2"), ["INBOX"]);
        // the log entry is consumed
        assert!(!s.undoable(1));
        let r = s.undo_ops(1, 3).unwrap();
        assert!(!r.ok);
    }

    #[test]
    fn undo_after_send_restores_the_delta_and_queues_the_inverse() {
        let (_d, mut s) = open();
        s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX", "UNREAD"])])
            .unwrap();
        s.apply_ops(1, &[Op::Archive { thread: "t".into() }])
            .unwrap();
        let id = s.next_pending_op(i64::MAX).unwrap().unwrap().id;
        assert!(s.mark_pending_sent(id).unwrap());
        let r = s.undo_ops(1, 2).unwrap();
        assert!(r.ok);
        // the labels are back, exactly, right away
        assert_eq!(labels_of_msg(&s, "m1"), ["INBOX", "UNREAD"]);
        // the inverse is a modify_messages row queued behind the original,
        // which is still in flight: per-thread order, the undo lands after
        assert!(s.next_pending_op(i64::MAX).unwrap().is_none());
        let rows = load_thread_rows(&s.conn.transaction().unwrap(), "t").unwrap();
        let inverse = rows
            .iter()
            .find(|r| r.kind == Kind::ModifyMessages)
            .unwrap();
        assert_eq!(inverse.adds, ["INBOX"]);
        assert!(inverse.removes.is_empty());
        assert_eq!(inverse.messages.len(), 1);
        // the original's late success frees the head
        let original = rows.iter().find(|r| r.kind == Kind::Archive).unwrap();
        s.confirm_op(original.id, "t", false, &[], None).unwrap();
        let op = s.next_pending_op(i64::MAX).unwrap().unwrap();
        assert_eq!(op.kind, Kind::ModifyMessages);
    }

    #[test]
    fn undo_of_a_read_keeps_a_later_remote_change() {
        let (_d, mut s) = open();
        s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX", "UNREAD"])])
            .unwrap();
        s.apply_ops(1, &[Op::Read { thread: "t".into() }]).unwrap();
        // a later change the group never touched
        s.apply_label_change("m1", &["Label_1".into()], &[])
            .unwrap();
        let r = s.undo_ops(1, 2).unwrap();
        assert!(r.ok);
        let l = labels_of_msg(&s, "m1");
        assert!(l.contains(&"Label_1".to_string()), "later change survives");
        assert!(l.contains(&"UNREAD".to_string()), "the read is undone");
    }

    #[test]
    fn undo_window_expires() {
        let (_d, mut s) = open();
        s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX", "UNREAD"])])
            .unwrap();
        s.apply_ops(1, &[Op::Read { thread: "t".into() }]).unwrap();
        // backdate the log entry past the window
        s.conn
            .execute(
                "UPDATE undo_log SET at_ms = ?1",
                params![now_ms() - UNDO_WINDOW_MS - 1],
            )
            .unwrap();
        assert!(!s.undoable(1));
        let r = s.undo_ops(1, 2).unwrap();
        assert!(!r.ok);
        assert_eq!(labels_of_msg(&s, "m1"), ["INBOX"], "nothing was touched");
        // the expired entry is pruned
        let n: i64 = s
            .conn
            .query_row("SELECT COUNT(*) FROM undo_log", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn undoable_works_on_the_read_only_connection() {
        let (dir, mut s) = open();
        s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX", "UNREAD"])])
            .unwrap();
        s.apply_ops(4, &[Op::Read { thread: "t".into() }]).unwrap();
        let ro = Store::open_readonly(&dir.path().join("mail.db")).unwrap();
        assert!(ro.undoable(4));
        assert!(!ro.undoable(5));
    }

    #[test]
    fn fail_reverts_from_the_recorded_base_and_reapplies_the_rest() {
        let (_d, mut s) = open();
        s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX", "UNREAD"])])
            .unwrap();
        s.apply_ops(1, &[Op::Archive { thread: "t".into() }])
            .unwrap();
        let id = s.next_pending_op(i64::MAX).unwrap().unwrap().id;
        s.mark_pending_sent(id).unwrap();
        // a later op on the same thread stays applied, on a fresh base
        s.apply_ops(
            2,
            &[Op::AddLabel {
                thread: "t".into(),
                label: "Label_1".into(),
            }],
        )
        .unwrap();
        assert_eq!(labels_of_msg(&s, "m1"), ["Label_1", "UNREAD"]);
        let f = s.fail_op(id, "t").unwrap().unwrap();
        assert_eq!(f.group, 1);
        assert_eq!(f.pending, 1);
        // archive reverted exactly, the later add-label kept
        assert_eq!(labels_of_msg(&s, "m1"), ["INBOX", "Label_1", "UNREAD"]);
    }

    #[test]
    fn history_deltas_rebase_pending_ops_and_never_drop_them() {
        let (_d, mut s) = open();
        s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX", "UNREAD"])])
            .unwrap();
        s.apply_ops(1, &[Op::Archive { thread: "t".into() }])
            .unwrap();
        // someone archived on the phone, then moved it back: the middle
        // state shows the op's effect, and the pending archive survives both
        s.apply_label_change("m1", &[], &["INBOX".into()]).unwrap();
        assert_eq!(labels_of_msg(&s, "m1"), ["UNREAD"]);
        s.apply_label_change("m1", &["INBOX".into()], &[]).unwrap();
        assert_eq!(
            labels_of_msg(&s, "m1"),
            ["UNREAD"],
            "queued rows are never dropped or shown undone"
        );
        assert_eq!(s.pending_count().unwrap(), 1);
    }

    #[test]
    fn full_writes_rebase_pending_ops_and_never_drop_them() {
        let (_d, mut s) = open();
        s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX", "UNREAD"])])
            .unwrap();
        s.apply_ops(1, &[Op::Archive { thread: "t".into() }])
            .unwrap();
        // sync writes the archived state (the op already landed elsewhere):
        // the row survives, still queued, its effect re-applied on top
        s.upsert_thread("t", None, &[msg("m1", "t", 10, &["UNREAD"])])
            .unwrap();
        assert_eq!(labels_of_msg(&s, "m1"), ["UNREAD"]);
        assert_eq!(s.pending_count().unwrap(), 1);
        assert_eq!(
            s.next_pending_op(i64::MAX).unwrap().unwrap().kind,
            Kind::Archive
        );
    }

    #[test]
    fn confirmed_rows_are_never_reapplied_over_sync() {
        let (_d, mut s) = open();
        s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX", "UNREAD"])])
            .unwrap();
        s.apply_ops(1, &[Op::Archive { thread: "t".into() }])
            .unwrap();
        let id = s.next_pending_op(i64::MAX).unwrap().unwrap().id;
        s.mark_pending_sent(id).unwrap();
        s.confirm_op(id, "t", false, &[], None).unwrap();
        // the phone moved it back to the inbox: sync wins over nothing, the
        // confirmed op is not re-applied on top
        s.apply_label_change("m1", &["INBOX".into()], &[]).unwrap();
        assert_eq!(
            labels_of_msg(&s, "m1"),
            ["INBOX", "UNREAD"],
            "confirmed rows are never re-applied over sync"
        );
    }

    #[test]
    fn confirmed_rows_are_never_resent_and_drop_at_a_covering_pass() {
        let (_d, mut s) = open();
        s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX"])])
            .unwrap();
        s.apply_ops(1, &[Op::Archive { thread: "t".into() }])
            .unwrap();
        let id = s.next_pending_op(i64::MAX).unwrap().unwrap().id;
        s.mark_pending_sent(id).unwrap();
        s.confirm_op(id, "t", false, &[], None).unwrap();
        // restart: in-flight rows re-queue, confirmed ones never re-send
        s.clear_pending_inflight().unwrap();
        assert!(
            s.next_pending_op(i64::MAX).unwrap().is_none(),
            "the confirmed row is not re-sent"
        );
        assert_eq!(s.pending_count().unwrap(), 1);
        // the confirm carried no id: the next pass adopts its history id
        // and drops the row in that same pass
        assert_eq!(s.confirm_sync_pass(Some("200")).unwrap(), 1);
        assert_eq!(s.pending_count().unwrap(), 0);
    }

    #[test]
    fn confirm_ids_from_thread_responses_drop_exactly_when_covered() {
        let (_d, mut s) = open();
        s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX"])])
            .unwrap();
        s.apply_ops(1, &[Op::Trash { thread: "t".into() }]).unwrap();
        let id = s.next_pending_op(i64::MAX).unwrap().unwrap().id;
        s.mark_pending_sent(id).unwrap();
        s.confirm_op(
            id,
            "t",
            true,
            &[("m1".into(), vec!["TRASH".into()])],
            Some("500"),
        )
        .unwrap();
        assert_eq!(s.confirm_sync_pass(Some("499")).unwrap(), 0);
        assert_eq!(s.confirm_sync_pass(Some("500")).unwrap(), 1);
    }

    #[test]
    fn delete_thread_drops_pending_rows() {
        let (_d, mut s) = open();
        s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX"])])
            .unwrap();
        s.apply_ops(1, &[Op::Archive { thread: "t".into() }])
            .unwrap();
        s.delete_thread("t").unwrap();
        assert_eq!(s.pending_count().unwrap(), 0);
    }

    #[test]
    fn moot_op_drops_the_row_without_touching_labels() {
        let (_d, mut s) = open();
        s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX"])])
            .unwrap();
        s.apply_ops(1, &[Op::Archive { thread: "t".into() }])
            .unwrap();
        let id = s.next_pending_op(i64::MAX).unwrap().unwrap().id;
        s.mark_pending_sent(id).unwrap();
        let m = s.moot_op(id).unwrap().unwrap();
        assert_eq!(m.thread, "t");
        assert_eq!(m.pending, 0);
        assert_eq!(
            labels_of_msg(&s, "m1"),
            Vec::<String>::new(),
            "left as it was"
        );
    }

    #[test]
    fn scheduling_picks_the_earliest_due_head_of_any_thread() {
        let (_d, mut s) = open();
        s.upsert_thread("a", None, &[msg("a1", "a", 10, &["INBOX"])])
            .unwrap();
        s.upsert_thread("b", None, &[msg("b1", "b", 20, &["INBOX"])])
            .unwrap();
        s.apply_ops(1, &[Op::Archive { thread: "a".into() }])
            .unwrap();
        s.apply_ops(2, &[Op::Archive { thread: "b".into() }])
            .unwrap();
        // a's head is backing off; b's is due and is picked
        let a_id = s.next_pending_op(i64::MAX).unwrap().unwrap().id;
        s.mark_pending_sent(a_id).unwrap();
        let due = now_ms() + 60_000;
        s.requeue_op(a_id, due).unwrap();
        let next = s.next_pending_op(now_ms()).unwrap().unwrap();
        assert_eq!(next.kind, Kind::Archive);
        assert_eq!(next.thread, "b");
        // a second row on b is not a head while b's first is in flight
        s.apply_ops(3, &[Op::Read { thread: "b".into() }]).unwrap();
        s.mark_pending_sent(next.id).unwrap();
        assert!(s.next_pending_op(now_ms()).unwrap().is_none());
        assert_eq!(s.next_due_ms().unwrap(), Some(due));
    }

    #[test]
    fn requeue_counts_attempts_until_it_is_due_again() {
        let (_d, mut s) = open();
        s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX"])])
            .unwrap();
        s.apply_ops(1, &[Op::Archive { thread: "t".into() }])
            .unwrap();
        let id = s.next_pending_op(i64::MAX).unwrap().unwrap().id;
        s.mark_pending_sent(id).unwrap();
        assert_eq!(s.requeue_op(id, 5).unwrap(), 1);
        assert!(s.next_pending_op(4).unwrap().is_none());
        assert!(s.next_pending_op(5).unwrap().is_some());
    }

    #[test]
    fn inflight_rows_requeue_at_startup_confirmed_ones_do_not() {
        let (_d, mut s) = open();
        s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX"])])
            .unwrap();
        s.upsert_thread("u", None, &[msg("u1", "u", 10, &["INBOX"])])
            .unwrap();
        s.apply_ops(1, &[Op::Archive { thread: "t".into() }])
            .unwrap();
        s.apply_ops(2, &[Op::Archive { thread: "u".into() }])
            .unwrap();
        let t = s.next_pending_op(i64::MAX).unwrap().unwrap();
        s.mark_pending_sent(t.id).unwrap();
        s.confirm_op(t.id, "t", false, &[], None).unwrap();
        let u = s.next_pending_op(i64::MAX).unwrap().unwrap();
        s.mark_pending_sent(u.id).unwrap();
        s.clear_pending_inflight().unwrap();
        let next = s.next_pending_op(i64::MAX).unwrap().unwrap();
        assert_eq!(next.thread, "u", "in flight re-queues, confirmed does not");
    }

    #[test]
    fn group_ids_never_rewind_across_reopen() {
        let (dir, mut s) = open();
        s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX"])])
            .unwrap();
        s.apply_ops(5, &[Op::Archive { thread: "t".into() }])
            .unwrap();
        s.undo_ops(5, 6).unwrap();
        assert_eq!(s.op_group_next().unwrap(), 7);
        drop(s);
        let s = Store::open(&dir.path().join("mail.db")).unwrap();
        assert_eq!(s.op_group_next().unwrap(), 7);
    }
}
