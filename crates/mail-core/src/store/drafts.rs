use super::Store;
use crate::{Draft, Error, Result, SendId, actor::Event};
use rusqlite::{OptionalExtension, params};
use std::collections::{HashMap, HashSet};

pub(crate) enum Edit {
    Save(Box<Draft>, Option<(SendId, i64)>),
    Delete(String),
    Cancel(SendId, i64),
    Resolve { id: String, keep_local: bool },
}

pub(crate) struct Work {
    pub draft: Draft,
    pub remote: Option<String>,
    pub delete: bool,
    pub send: Option<(SendId, i64)>,
    pub attempts: u32,
    pub revision: i64,
    pub account: Option<String>,
}

pub(crate) enum Outcome {
    Uploaded(String, String),
    Deleted,
    Delivered(String),
    Missing,
    Retry(i64),
    Failed(String),
    Uncertain,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboxStatus {
    Pending,
    Sending,
    Uncertain { reason: String },
}

impl Work {
    pub fn attempt(&self) -> Option<&'static str> {
        if self.send.is_some() {
            Some("send")
        } else if self.remote.is_none() && !self.delete {
            Some("create")
        } else {
            None
        }
    }
}

fn parse_id(s: &str) -> Result<SendId> {
    s.parse()
        .map(SendId)
        .map_err(|_| Error::Decode("invalid send id".into()))
}

impl Store {
    pub fn list_drafts(&self) -> Result<Vec<Draft>> {
        let mut st = self.conn.prepare(
            "SELECT content FROM drafts WHERE state NOT IN ('delete','send')
             ORDER BY updated_at DESC,id",
        )?;
        st.query_map([], |r| r.get::<_, String>(0))?
            .map(|v| Ok(serde_json::from_str(&v?)?))
            .collect()
    }
    pub fn list_outbox(&self) -> Result<Vec<(SendId, i64, Draft)>> {
        let mut st = self.conn.prepare(
            "SELECT send_id,send_at,content FROM drafts WHERE state='send' ORDER BY send_at",
        )?;
        st.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get(1)?, r.get::<_, String>(2)?))
        })?
        .map(|v| {
            let (id, at, data) = v?;
            Ok((parse_id(&id)?, at, serde_json::from_str(&data)?))
        })
        .collect()
    }

    pub fn outbox_status(&self, id: SendId) -> Result<Option<OutboxStatus>> {
        Ok(self
            .conn
            .query_row(
                "SELECT attempt, due, failure FROM drafts WHERE state='send' AND send_id=?",
                [id.0.to_string()],
                |r| {
                    let attempt: Option<String> = r.get(0)?;
                    let due: Option<i64> = r.get(1)?;
                    if attempt.is_some() && due.is_none() {
                        Ok(OutboxStatus::Uncertain { reason: r.get(2)? })
                    } else if attempt.as_deref() == Some("send") {
                        Ok(OutboxStatus::Sending)
                    } else {
                        Ok(OutboxStatus::Pending)
                    }
                },
            )
            .optional()?)
    }
    pub fn draft_conflict(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT conflict FROM drafts WHERE id=?", [id], |r| r.get(0))
            .optional()?
            .unwrap_or(false))
    }
    pub fn draft_failure(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT failure FROM drafts WHERE id=?", [id], |r| r.get(0))
            .optional()?
            .flatten())
    }

    pub fn draft_by_id(&self, id: &str) -> Result<Option<Draft>> {
        let content: Option<String> = self
            .conn
            .query_row(
                "SELECT content FROM drafts WHERE id=? AND state NOT IN ('delete','send')",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(content.map(|s| serde_json::from_str(&s)).transpose()?)
    }

    /// A draft-create attempt is held until the user checks Gmail and resolves it.
    pub fn draft_create_uncertain(&self, id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM drafts WHERE id=? AND state NOT IN ('delete','send')
             AND attempt='create' AND due IS NULL)",
            [id],
            |r| r.get(0),
        )?)
    }
    pub(crate) fn edit(&self, edit: Edit, now: i64) -> Result<Option<Event>> {
        match edit {
            Edit::Save(mut d, send) => {
                d.updated_at = now;
                let due = send.map_or(now + 2000, |(_, at)| at);
                let changed = self.conn.execute(
                    "INSERT INTO drafts(id,content,updated_at,state,due,send_id,send_at)
                    VALUES (?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET content=excluded.content,
                    updated_at=excluded.updated_at,state=excluded.state,due=excluded.due,
                    send_id=excluded.send_id,send_at=excluded.send_at,attempts=0,failure=NULL,
                    revision=revision+1 WHERE state!='send'
                    AND (attempt IS NULL OR due IS NOT NULL)",
                    params![
                        d.id,
                        serde_json::to_string(&d)?,
                        now,
                        if send.is_some() { "send" } else { "dirty" },
                        due,
                        send.map(|(id, _)| id.0.to_string()),
                        send.map(|(_, at)| at)
                    ],
                )?;
                if changed == 0 {
                    return Err(Error::Sync(
                        "draft is queued or held for an uncertain request".into(),
                    ));
                }
                return Ok(send.map(|(id, send_at)| Event::SendQueued { id, send_at }));
            }
            Edit::Cancel(id, requested_at) => {
                self.conn.execute(
                    "UPDATE drafts SET state='dirty',send_id=NULL,send_at=NULL,
                     due=CASE WHEN attempt='create' AND due IS NULL THEN NULL ELSE ?1 END,
                     revision=revision+1 WHERE send_id=?2 AND send_at>?3 AND attempt IS NOT 'send'",
                    params![now + 2000, id.0.to_string(), requested_at],
                )?;
            }
            Edit::Delete(id) => {
                self.conn.execute(
                    "UPDATE drafts SET state='delete',due=?,revision=revision+1,
                     attempts=0 WHERE id=? AND state!='send' AND (attempt IS NULL OR due IS NOT NULL)",
                    params![now + 2000, id],
                )?;
            }
            Edit::Resolve { id, keep_local } => {
                if keep_local {
                    self.conn.execute(
                        "UPDATE drafts SET state='failed',attempt=NULL,attempts=0,
                         remote_id=NULL,remote_message=NULL,send_id=NULL,send_at=NULL,
                         failure=NULL,revision=revision+1
                         WHERE id=? AND attempt IS NOT NULL AND due IS NULL",
                        [id],
                    )?;
                } else {
                    self.conn.execute(
                        "DELETE FROM drafts WHERE id=? AND attempt IS NOT NULL AND due IS NULL",
                        [id],
                    )?;
                }
            }
        }
        Ok(None)
    }
    pub(crate) fn draft_due(&self) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row("SELECT min(due) FROM drafts", [], |r| r.get(0))?)
    }
    fn draft_work(&self, now: i64) -> Result<Option<Work>> {
        let row = self
            .conn
            .query_row(
                "SELECT content, remote_id, state='delete', send_id, send_at, attempts, revision
             FROM drafts WHERE due <= ? AND attempt IS NULL ORDER BY due LIMIT 1",
                [now],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()?;
        let Some((data, remote, delete, id, at, attempts, revision)) = row else {
            return Ok(None);
        };
        Ok(Some(Work {
            draft: serde_json::from_str(&data)?,
            remote,
            delete,
            send: id.as_deref().map(parse_id).transpose()?.zip(at),
            attempts,
            revision,
            account: self.account()?,
        }))
    }

    pub(crate) fn claim_draft_work(&self, now: i64) -> Result<Option<Work>> {
        let work = self.draft_work(now)?;
        if let Some(w) = &work
            && let Some(attempt) = w.attempt()
        {
            self.conn.execute(
                "UPDATE drafts SET attempt=? WHERE id=?",
                params![attempt, w.draft.id],
            )?;
        }
        Ok(work)
    }

    pub(crate) fn interrupted_drafts(&self) -> Result<Vec<(String, Option<SendId>)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, CASE WHEN attempt='send' THEN send_id END FROM drafts
             WHERE attempt IS NOT NULL AND due IS NOT NULL",
        )?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get::<_, Option<String>>(1)?)))?
            .map(|r| {
                let (id, send_id) = r?;
                Ok((id, send_id.as_deref().map(parse_id).transpose()?))
            })
            .collect()
    }

    pub(crate) fn settle_attempt(
        &self,
        draft_id: &str,
        delivered: Option<String>,
    ) -> Result<Option<Event>> {
        if let Some(thread) = delivered {
            let send: String = self.conn.query_row(
                "DELETE FROM drafts WHERE id=? AND attempt='send' RETURNING send_id",
                [draft_id],
                |r| r.get(0),
            )?;
            return Ok(Some(Event::Sent {
                id: parse_id(&send)?,
                thread,
            }));
        }
        let (send, reason): (Option<String>, String) = self.conn.query_row(
            "UPDATE drafts SET due=NULL, state=CASE WHEN state='delete' THEN 'failed' ELSE state END,
             failure=CASE attempt
                WHEN 'send' THEN 'Delivery uncertain. Check Gmail Sent before resending.'
                ELSE 'Draft creation uncertain. Check Gmail Drafts before creating another copy.'
             END WHERE id=? AND attempt IS NOT NULL RETURNING send_id,failure",
            [draft_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(Some(match send {
            Some(send) => Event::SendFailed {
                id: parse_id(&send)?,
                reason,
            },
            None => Event::DraftsChanged,
        }))
    }
    pub(crate) fn finish_draft(
        &self,
        w: Work,
        outcome: Outcome,
        now: i64,
    ) -> Result<Option<Event>> {
        let id = w.draft.id;
        let rev = w.revision;
        match outcome {
            Outcome::Uploaded(remote, msg) => {
                // A later edit still needs the id returned by the first create.
                self.conn.execute(
                    "UPDATE drafts SET remote_id=?1,remote_message=?2,attempt=NULL,
                    state=CASE WHEN revision=?3 THEN 'clean' ELSE state END,
                    due=CASE WHEN revision=?3 THEN NULL ELSE due END WHERE id=?4",
                    params![remote, msg, rev, id],
                )?;
            }
            Outcome::Delivered(thread) => {
                self.conn.execute("DELETE FROM drafts WHERE id=?", [id])?;
                return Ok(Some(Event::Sent {
                    id: w.send.unwrap().0,
                    thread,
                }));
            }
            Outcome::Deleted => {
                self.conn.execute(
                    "DELETE FROM drafts WHERE id=? AND revision=?",
                    params![id, rev],
                )?;
                self.conn.execute(
                    "UPDATE drafts SET remote_id=NULL,remote_message=NULL WHERE id=?",
                    [id],
                )?;
            }
            Outcome::Missing => {
                self.conn.execute(
                    "UPDATE drafts SET remote_id=NULL,remote_message=NULL,conflict=1 WHERE id=?",
                    [id],
                )?;
            }
            Outcome::Retry(at) => {
                self.conn.execute(
                    "UPDATE drafts SET attempt=NULL,
                     due=CASE WHEN revision=?3 THEN ?1 ELSE due END,
                     attempts=CASE WHEN revision=?3 THEN attempts+1 ELSE attempts END WHERE id=?2",
                    params![at, id, rev],
                )?;
                return Ok(None);
            }
            Outcome::Failed(reason) => {
                self.conn.execute(
                    "UPDATE drafts SET state=?,send_id=NULL,send_at=NULL,due=?,
                    attempts=0,failure=?,attempt=NULL WHERE id=? AND revision=?",
                    params![
                        if w.send.is_some() { "dirty" } else { "failed" },
                        w.send.map(|_| now + 2000),
                        reason,
                        id,
                        rev
                    ],
                )?;
                self.conn.execute(
                    "UPDATE drafts SET attempt=NULL WHERE id=? AND revision!=?",
                    params![id, rev],
                )?;
                if let Some((id, _)) = w.send {
                    return Ok(Some(Event::SendFailed { id, reason }));
                }
            }
            Outcome::Uncertain => return self.settle_attempt(&id, None),
        }
        Ok(Some(Event::DraftsChanged))
    }
    pub(crate) fn remote_versions(&self) -> Result<HashMap<String, String>> {
        let mut st = self
            .conn
            .prepare("SELECT remote_id, CASE WHEN state='clean' AND json_type(content,'$.attachments') IS NULL
                      THEN '' ELSE remote_message END FROM drafts WHERE remote_id IS NOT NULL")?;
        Ok(st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub(crate) fn reconcile(
        &mut self,
        missing: HashSet<String>,
        updates: Vec<(String, String, Draft)>,
    ) -> Result<bool> {
        let tx = self.conn.transaction()?;
        let mut changed = false;
        for (remote, msg, mut d) in updates {
            if let Some((id, state, data)) = tx
                .query_row(
                    "SELECT id,state,content FROM drafts WHERE remote_id=?",
                    [&remote],
                    |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
                )
                .optional()?
            {
                if state != "clean" {
                    tx.execute(
                        "UPDATE drafts SET conflict=1,remote_message=? WHERE remote_id=?",
                        params![msg, remote],
                    )?;
                    changed = true;
                    continue;
                }
                d.id = id;
                d.kind = serde_json::from_str::<Draft>(&data)?.kind;
            }
            tx.execute(
                "INSERT INTO drafts(id,content,updated_at,state,remote_id,remote_message)
                VALUES(?,?,?,'clean',?,?) ON CONFLICT(id) DO UPDATE SET content=excluded.content,
                updated_at=excluded.updated_at,remote_message=excluded.remote_message",
                params![d.id, serde_json::to_string(&d)?, d.updated_at, remote, msg],
            )?;
            changed = true;
        }
        for remote in missing {
            // Older clients could mark a create clean without a usable remote
            // ID. Its absence from a listing proves nothing about that copy.
            if remote.trim().is_empty() {
                changed |= tx.execute(
                    "UPDATE drafts SET state='failed',remote_id=NULL,remote_message=NULL,due=NULL,
                     failure='Missing draft ID. Check Gmail Drafts before editing the local copy.'
                     WHERE remote_id=? AND state='clean'",
                    [&remote],
                )? != 0;
                continue;
            }
            tx.execute(
                "DELETE FROM drafts WHERE remote_id=? AND state IN ('clean','delete')",
                [&remote],
            )?;
            // A missing queued draft might already have been delivered.
            // Keep its id so we never switch that retry to messages.send.
            tx.execute(
                "UPDATE drafts SET remote_id=CASE WHEN state='send' THEN remote_id END,
                 remote_message=CASE WHEN state='send' THEN remote_message END,
                 conflict=1 WHERE remote_id=?",
                [remote],
            )?;
            changed = true;
        }
        tx.commit()?;
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn save(s: &Store, d: &Draft, at: i64) {
        s.edit(Edit::Save(Box::new(d.clone()), None), at).unwrap();
    }
    #[test]
    fn edit_during_create_keeps_new_content_and_remote_id() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("db")).unwrap();
        let mut d = Draft::new();
        save(&s, &d, 0);
        let create = s.draft_work(2000).unwrap().unwrap();
        d.body = "latest".into();
        save(&s, &d, 2050);
        s.finish_draft(create, Outcome::Uploaded("remote".into(), "m".into()), 2100)
            .unwrap();
        assert!(s.draft_work(4049).unwrap().is_none());
        let next = s.draft_work(4050).unwrap().unwrap();
        assert_eq!(next.draft.body, "latest");
        assert_eq!(next.remote.as_deref(), Some("remote"));
    }

    #[test]
    fn expired_cancel_and_stale_autosave_cannot_replace_send_and_reset_clears_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(&dir.path().join("db")).unwrap();
        let mut d = Draft::new();
        s.edit(Edit::Save(Box::new(d.clone()), Some((SendId(1), 100))), 0)
            .unwrap();
        s.edit(Edit::Cancel(SendId(1), 100), 100).unwrap();
        d.body = "stale".into();
        assert!(s.edit(Edit::Save(Box::new(d), None), 101).is_err());
        assert_eq!(s.list_outbox().unwrap()[0].2.body, "");
        save(&s, &Draft::new(), 0);
        s.reset().unwrap();
        assert!(s.list_outbox().unwrap().is_empty() && s.list_drafts().unwrap().is_empty());
    }

    #[test]
    fn a_claim_uses_its_queued_cutoff_and_a_cancel_uses_its_request_time() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("db")).unwrap();
        let d = Draft::new();
        let id = SendId(1);
        s.edit(Edit::Save(Box::new(d.clone()), Some((id, 100))), 0)
            .unwrap();
        assert!(s.claim_draft_work(99).unwrap().is_none());
        s.edit(Edit::Cancel(id, 99), 150).unwrap();
        assert!(s.list_outbox().unwrap().is_empty());
        assert_eq!(s.list_drafts().unwrap()[0].id, d.id);
        assert_eq!(s.draft_due().unwrap(), Some(2150));
    }

    #[test]
    fn interrupted_create_survives_an_edit_or_send_queued_during_upload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let s = Store::open(&path).unwrap();
        let mut d = Draft::new();
        save(&s, &d, 0);
        assert_eq!(
            s.claim_draft_work(2000).unwrap().unwrap().attempt(),
            Some("create")
        );
        d.body = "latest".into();
        let send = SendId(1);
        s.edit(Edit::Save(Box::new(d.clone()), Some((send, 2100))), 2050)
            .unwrap();
        drop(s);

        let s = Store::open(&path).unwrap();
        assert_eq!(s.interrupted_drafts().unwrap(), [(d.id.clone(), None)]);
        assert!(s.claim_draft_work(10_000).unwrap().is_none());
        assert!(
            matches!(s.settle_attempt(&d.id, None).unwrap(), Some(Event::SendFailed { id, .. }) if id == send)
        );
        assert!(matches!(
            s.outbox_status(send).unwrap(),
            Some(OutboxStatus::Uncertain { .. })
        ));
        assert_eq!(s.list_outbox().unwrap()[0].2.body, "latest");
        assert!(s.edit(Edit::Save(Box::new(d), None), 10_000).is_err());
    }
    #[test]
    fn version_five_queue_without_markers_keeps_deadlines_and_payload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let db = rusqlite::Connection::open(&path).unwrap();
        for migration in &super::super::MIGRATIONS[..5] {
            db.execute_batch(migration).unwrap();
        }
        db.pragma_update(None, "user_version", 5).unwrap();
        let mut d = Draft::new();
        d.to.push("to@example.com".into());
        d.body = "older payload".into();
        let mut legacy = serde_json::to_value(&d).unwrap();
        legacy.as_object_mut().unwrap().remove("attachments");
        db.execute(
            "INSERT INTO drafts(id,content,updated_at,state,due,send_id,send_at)
                    VALUES(?,?,0,'send',100,'17',100)",
            params![d.id, legacy.to_string()],
        )
        .unwrap();
        drop(db);
        let s = Store::open(&path).unwrap();
        assert_eq!(
            s.outbox_status(SendId(17)).unwrap(),
            Some(OutboxStatus::Pending)
        );
        assert!(s.claim_draft_work(99).unwrap().is_none());
        let work = s.claim_draft_work(101).unwrap().unwrap();
        assert_eq!(work.draft, d);
        assert_eq!(work.send, Some((SendId(17), 100)));
        drop(s);
        let s = Store::open(&path).unwrap();
        assert_eq!(s.interrupted_drafts().unwrap(), [(d.id, Some(SendId(17)))]);
        assert!(s.claim_draft_work(200).unwrap().is_none());
    }

    #[test]
    fn missing_invalid_remote_id_preserves_legacy_local_copy_without_upload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let mut s = Store::open(&path).unwrap();
        let d = Draft::new();
        let other = Draft::new();
        for (draft, remote) in [(&d, ""), (&other, "valid")] {
            s.conn
                .execute(
                    "INSERT INTO drafts(id,content,updated_at,state,remote_id,remote_message)
                            VALUES(?,?,0,'clean',?,'msg')",
                    params![draft.id, serde_json::to_string(draft).unwrap(), remote],
                )
                .unwrap();
        }
        s.reconcile(HashSet::from(["".into(), "valid".into()]), vec![])
            .unwrap();
        drop(s);
        let s = Store::open(&path).unwrap();
        assert_eq!(s.list_drafts().unwrap(), std::slice::from_ref(&d));
        assert!(s.draft_failure(&d.id).unwrap().is_some());
        assert!(s.remote_versions().unwrap().is_empty());
        assert!(s.claim_draft_work(i64::MAX).unwrap().is_none());
    }
}
