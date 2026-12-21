use rusqlite::{OptionalExtension, params};

use super::{Cursor, Store, ThreadSummary, summary_from_row};
use crate::Result;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThreadScope<'a> {
    Label(&'a str),
    Folder(&'a str),
    AllMail,
}

impl<'a> From<&'a str> for ThreadScope<'a> {
    fn from(label: &'a str) -> Self {
        Self::Label(label)
    }
}

impl<'a> From<&'a String> for ThreadScope<'a> {
    fn from(label: &'a String) -> Self {
        Self::Label(label.as_str())
    }
}

#[derive(Clone, Copy)]
struct Listing<'a> {
    label: Option<&'a str>,
    source: &'static str,
    rows: &'static str,
    date: &'static str,
    id: &'static str,
    condition: &'static str,
    unread: &'static str,
}

impl<'a> From<ThreadScope<'a>> for Listing<'a> {
    fn from(scope: ThreadScope<'a>) -> Self {
        match scope {
            ThreadScope::Label(label) | ThreadScope::Folder(label) => Self {
                label: Some(label),
                source: "thread_labels tl",
                rows: "thread_labels tl JOIN threads t ON t.id = tl.thread_id",
                date: "tl.last_date",
                id: "tl.thread_id",
                condition: if matches!(scope, ThreadScope::Folder(_))
                    && !matches!(label, "INBOX" | "SPAM" | "TRASH")
                {
                    "tl.label_id = ?1 AND EXISTS (
                        SELECT 1 FROM messages m
                          JOIN message_labels membership ON membership.message_id = m.id AND membership.label_id = ?1
                        WHERE m.thread_id = tl.thread_id AND NOT EXISTS (
                            SELECT 1 FROM message_labels hidden WHERE hidden.message_id = m.id
                              AND hidden.label_id IN ('SPAM', 'TRASH')
                        )
                    )"
                } else {
                    "tl.label_id = ?1"
                },
                unread: if matches!(scope, ThreadScope::Folder("SPAM" | "TRASH")) {
                    "(SELECT COUNT(*) FROM messages m
                      JOIN message_labels folder ON folder.message_id = m.id AND folder.label_id = ?1
                      JOIN message_labels unread ON unread.message_id = m.id AND unread.label_id = 'UNREAD'
                      WHERE m.thread_id = t.id)"
                } else {
                    "t.unread_count"
                },
            },
            ThreadScope::AllMail => Self {
                label: None,
                source: "threads t",
                rows: "threads t",
                date: "t.last_date",
                id: "t.id",
                condition: "?1 IS NULL AND EXISTS (
                    SELECT 1 FROM messages m WHERE m.thread_id = t.id
                      AND NOT EXISTS (
                          SELECT 1 FROM message_labels l WHERE l.message_id = m.id
                            AND l.label_id IN ('SPAM', 'TRASH', 'DRAFT')
                      )
                )",
                unread: "t.unread_count",
            },
        }
    }
}

impl Listing<'_> {
    fn select_rows(self) -> String {
        format!(
            "SELECT t.id, t.subject, t.snippet, t.senders, {}, t.message_count, {}
             FROM {} WHERE {}",
            self.date, self.unread, self.rows, self.condition
        )
    }

    fn key(self) -> String {
        format!("({}, {})", self.date, self.id)
    }

    fn order(self, direction: &str) -> String {
        format!(
            "ORDER BY {} {direction}, {} {direction}",
            self.date, self.id
        )
    }

    fn count(self) -> String {
        format!(
            "SELECT COUNT(*) FROM {} WHERE {}",
            self.source, self.condition
        )
    }
}

impl Store {
    /// Ordered lightweight keys for the All Mail view, including unread state.
    pub fn all_mail_index(&self) -> Result<Vec<(Cursor, bool)>> {
        self.mailbox_index(ThreadScope::AllMail)
    }

    /// Ordered lightweight keys and unread state for a mailbox view.
    pub fn mailbox_index<'a>(
        &self,
        scope: impl Into<ThreadScope<'a>>,
    ) -> Result<Vec<(Cursor, bool)>> {
        let listing = Listing::from(scope.into());
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {}, {}, {} > 0 FROM {} WHERE {} {}",
            listing.date,
            listing.id,
            listing.unread,
            listing.rows,
            listing.condition,
            listing.order("DESC"),
        ))?;
        Ok(stmt
            .query_map([listing.label], |row| {
                Ok((
                    Cursor {
                        last_date: row.get(0)?,
                        thread_id: row.get(1)?,
                    },
                    row.get(2)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Newest threads in a label or in All Mail, using a cursor from the same scope.
    pub fn list_threads<'a>(
        &self,
        scope: impl Into<ThreadScope<'a>>,
        limit: u32,
        after: Option<&Cursor>,
    ) -> Result<Vec<ThreadSummary>> {
        let listing = Listing::from(scope.into());
        let select = listing.select_rows();
        let order = listing.order("DESC");
        match after {
            None => {
                let mut stmt = self
                    .conn
                    .prepare_cached(&format!("{select} {order} LIMIT ?2"))?;
                Ok(stmt
                    .query_map(params![listing.label, limit], summary_from_row)?
                    .collect::<rusqlite::Result<_>>()?)
            }
            Some(cursor) => {
                let key = listing.key();
                let mut stmt = self
                    .conn
                    .prepare_cached(&format!("{select} AND {key} < (?2, ?3) {order} LIMIT ?4"))?;
                Ok(stmt
                    .query_map(
                        params![listing.label, cursor.last_date, cursor.thread_id, limit],
                        summary_from_row,
                    )?
                    .collect::<rusqlite::Result<_>>()?)
            }
        }
    }

    /// Read the total, start rank and a bounded page in one WAL snapshot.
    /// A missing anchor pins the page to the newest mail. Near the end,
    /// fill from above so deleting the last page still leaves a neighbour.
    pub fn thread_window(
        &self,
        scope: ThreadScope<'_>,
        anchor: Option<&Cursor>,
        limit: u32,
    ) -> Result<(u64, u64, Vec<ThreadSummary>)> {
        let tx = self.conn.unchecked_transaction()?;
        let total = self.count_threads(scope)?;
        let start = match anchor {
            Some(first) => self
                .thread_rank(scope, first)?
                .min(total.saturating_sub(u64::from(limit))),
            None => 0,
        };
        let after = if start == 0 {
            None
        } else if start <= total / 2 {
            cursor_at(&tx, scope.into(), start - 1, "DESC")?
        } else {
            cursor_at(&tx, scope.into(), total - start, "ASC")?
        };
        let rows = self.list_threads(scope, limit, after.as_ref())?;
        Ok((total, start, rows))
    }

    /// The page above a cursor, returned in newest-first listing order.
    pub fn list_threads_before<'a>(
        &self,
        scope: impl Into<ThreadScope<'a>>,
        limit: u32,
        before: &Cursor,
    ) -> Result<Vec<ThreadSummary>> {
        let listing = Listing::from(scope.into());
        let mut stmt = self.conn.prepare_cached(&format!(
            "{} AND {} > (?2, ?3) {} LIMIT ?4",
            listing.select_rows(),
            listing.key(),
            listing.order("ASC")
        ))?;
        let mut rows: Vec<_> = stmt
            .query_map(
                params![listing.label, before.last_date, before.thread_id, limit],
                summary_from_row,
            )?
            .collect::<rusqlite::Result<_>>()?;
        rows.reverse();
        Ok(rows)
    }

    /// Re-reads the named rows in scope without paging or loading bodies.
    pub fn list_threads_by_ids<'a>(
        &self,
        scope: impl Into<ThreadScope<'a>>,
        ids: &[String],
    ) -> Result<Vec<ThreadSummary>> {
        let listing = Listing::from(scope.into());
        let mut stmt = self.conn.prepare_cached(&format!(
            "{} AND {} = ?2",
            listing.select_rows(),
            listing.id
        ))?;
        let mut rows = Vec::new();
        for id in ids {
            if let Some(summary) = stmt
                .query_row(params![listing.label, id], summary_from_row)
                .optional()?
            {
                rows.push(summary);
            }
        }
        Ok(rows)
    }

    pub fn count_threads<'a>(&self, scope: impl Into<ThreadScope<'a>>) -> Result<u64> {
        let listing = Listing::from(scope.into());
        Ok(self
            .conn
            .prepare_cached(&listing.count())?
            .query_row([listing.label], |r| r.get::<_, i64>(0))? as u64)
    }

    pub fn thread_cursor_at<'a>(
        &self,
        scope: impl Into<ThreadScope<'a>>,
        index: u64,
    ) -> Result<Option<Cursor>> {
        let listing = Listing::from(scope.into());
        cursor_at(&self.conn, listing, index, "DESC")
    }

    /// Seeks from the closer end. Reads the count and the reverse offset in one snapshot.
    pub fn thread_cursor_at_in<'a>(
        &self,
        scope: impl Into<ThreadScope<'a>>,
        index: u64,
        total_hint: u64,
    ) -> Result<Option<Cursor>> {
        let listing = Listing::from(scope.into());
        if index < total_hint / 2 {
            return cursor_at(&self.conn, listing, index, "DESC");
        }
        let tx = self.conn.unchecked_transaction()?;
        let total = tx
            .prepare_cached(&listing.count())?
            .query_row([listing.label], |r| r.get::<_, i64>(0))? as u64;
        if index >= total {
            return Ok(None);
        }
        cursor_at(&tx, listing, total - 1 - index, "ASC")
    }

    pub fn thread_rank<'a>(
        &self,
        scope: impl Into<ThreadScope<'a>>,
        cursor: &Cursor,
    ) -> Result<u64> {
        let listing = Listing::from(scope.into());
        Ok(self
            .conn
            .prepare_cached(&format!(
                "{} AND {} > (?2, ?3)",
                listing.count(),
                listing.key()
            ))?
            .query_row(
                params![listing.label, cursor.last_date, cursor.thread_id],
                |r| r.get::<_, i64>(0),
            )? as u64)
    }

    pub fn thread_ids_from<'a>(
        &self,
        scope: impl Into<ThreadScope<'a>>,
        start: &str,
        limit: u32,
    ) -> Result<Vec<String>> {
        let Listing {
            label,
            source,
            condition,
            date,
            id,
            ..
        } = Listing::from(scope.into());
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {id} FROM {source} WHERE {condition}
               AND ({date}, {id}) <=
                   (SELECT {date}, {id} FROM {source} WHERE {condition} AND {id} = ?2)
             ORDER BY {date} DESC, {id} DESC LIMIT ?3"
        ))?;
        Ok(stmt
            .query_map(params![label, start, limit], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn thread_ids_between<'a>(
        &self,
        scope: impl Into<ThreadScope<'a>>,
        a: &str,
        b: &str,
    ) -> Result<Vec<String>> {
        let Listing {
            label,
            source,
            condition,
            date,
            id,
            ..
        } = Listing::from(scope.into());
        let mut stmt = self.conn.prepare_cached(&format!(
            "WITH ends(date, id) AS (
                SELECT {date}, {id} FROM {source} WHERE {condition} AND {id} IN (?2, ?3)
             )
             SELECT {id} FROM {source} WHERE {condition}
               AND (SELECT COUNT(*) FROM ends) = CASE WHEN ?2 = ?3 THEN 1 ELSE 2 END
               AND ({date}, {id}) <= (SELECT date, id FROM ends ORDER BY date DESC, id DESC LIMIT 1)
               AND ({date}, {id}) >= (SELECT date, id FROM ends ORDER BY date, id LIMIT 1)
             ORDER BY {date} DESC, {id} DESC"
        ))?;
        Ok(stmt
            .query_map(params![label, a, b], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn unread_thread_ids<'a>(&self, scope: impl Into<ThreadScope<'a>>) -> Result<Vec<String>> {
        let Listing {
            label,
            rows,
            condition,
            unread,
            id,
            ..
        } = Listing::from(scope.into());
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {id} FROM {rows} WHERE {condition} AND {unread} > 0"
        ))?;
        Ok(stmt
            .query_map([label], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn unread_thread_count<'a>(&self, scope: impl Into<ThreadScope<'a>>) -> Result<u32> {
        let Listing {
            label,
            rows,
            condition,
            unread,
            ..
        } = Listing::from(scope.into());
        Ok(self
            .conn
            .prepare_cached(&format!(
                "SELECT COUNT(*) FROM {rows} WHERE {condition} AND {unread} > 0"
            ))?
            .query_row([label], |r| r.get(0))?)
    }
}

fn cursor_at(
    conn: &rusqlite::Connection,
    listing: Listing<'_>,
    index: u64,
    direction: &str,
) -> Result<Option<Cursor>> {
    let Listing {
        label,
        source,
        condition,
        date,
        id,
        ..
    } = listing;
    let Ok(index) = i64::try_from(index) else {
        return Ok(None);
    };
    Ok(conn
        .prepare_cached(&format!(
            "SELECT {date}, {id} FROM {source} WHERE {condition} {} LIMIT 1 OFFSET ?2",
            listing.order(direction)
        ))?
        .query_row(params![label, index], |r| {
            Ok(Cursor {
                last_date: r.get(0)?,
                thread_id: r.get(1)?,
            })
        })
        .optional()?)
}
