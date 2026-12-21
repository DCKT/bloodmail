use std::collections::HashMap;

use chrono::NaiveDate;
use rusqlite::{OptionalExtension, ToSql, params_from_iter, types::Value};

use super::{MAX_KEY_DATE, SearchHit, Store, ThreadSummary, summary_from_row};
use crate::Result;

#[derive(Clone, Copy)]
enum Field {
    Text(Option<&'static str>),
    Label,
    Is,
    Has,
    Before,
    After,
}

struct Clause<'a> {
    field: Field,
    value: &'a str,
    negated: bool,
    phrase: bool,
}

fn field(text: &str) -> Option<Field> {
    Some(match text.to_ascii_lowercase().as_str() {
        "from" => Field::Text(Some("sender")),
        "to" => Field::Text(Some("recipients")),
        "subject" => Field::Text(Some("subject")),
        "label" => Field::Label,
        "is" => Field::Is,
        "has" => Field::Has,
        "before" => Field::Before,
        "after" => Field::After,
        _ => return None,
    })
}

fn parse(mut input: &str) -> Option<Vec<Clause<'_>>> {
    let mut clauses = Vec::new();
    while !input.trim_start().is_empty() {
        input = input.trim_start();
        let negated = input.starts_with('-');
        if negated {
            input = &input[1..];
        }
        let end = input.find(char::is_whitespace).unwrap_or(input.len());
        let operator = input[..end]
            .split_once(':')
            .and_then(|(name, _)| field(name).map(|field| (name.len(), field)));
        let field = if let Some((len, field)) = operator {
            input = &input[len + 1..];
            field
        } else {
            Field::Text(None)
        };

        let (value, rest, phrase) = if let Some(quoted) = input.strip_prefix('"') {
            let (value, rest) = quoted.split_once('"')?;
            if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
                return None;
            }
            (value, rest, true)
        } else {
            let end = input.find(char::is_whitespace).unwrap_or(input.len());
            (&input[..end], &input[end..], false)
        };
        let has_value = match field {
            Field::Text(_) => value.chars().any(char::is_alphanumeric),
            _ => !value.trim().is_empty(),
        };
        if !has_value {
            if negated || phrase || operator.is_some() {
                return None;
            }
            // Standalone punctuation in plain text supplies no FTS token.
            input = rest;
            continue;
        }
        if value.contains(['"', '\0']) {
            return None;
        }
        clauses.push(Clause {
            field,
            value,
            negated,
            phrase,
        });
        input = rest;
    }
    (!clauses.is_empty()).then_some(clauses)
}

fn date_bound(value: &str) -> Option<i64> {
    let [a, b, c, d, sep, e, f, other, g, h] = *value.as_bytes() else {
        return None;
    };
    if !matches!(sep, b'/' | b'-')
        || sep != other
        || ![a, b, c, d, e, f, g, h].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let format = if sep == b'/' { "%Y/%m/%d" } else { "%Y-%m-%d" };
    Some(
        NaiveDate::parse_from_str(value, format)
            .ok()?
            .and_hms_opt(0, 0, 0)?
            .and_utc()
            .timestamp_millis(),
    )
}

fn label_ids(labels: &[crate::gmail::Label], value: &str) -> Vec<String> {
    let name = value.to_lowercase();
    let mut ids: Vec<_> = labels
        .iter()
        .filter(|label| label.id.eq_ignore_ascii_case(value) || label.name.to_lowercase() == name)
        .map(|label| label.id.clone())
        .collect();
    if let Some(system_id) = [
        "INBOX",
        "SPAM",
        "TRASH",
        "UNREAD",
        "STARRED",
        "SENT",
        "DRAFT",
        "IMPORTANT",
        "CATEGORY_PERSONAL",
        "CATEGORY_SOCIAL",
        "CATEGORY_PROMOTIONS",
        "CATEGORY_UPDATES",
        "CATEGORY_FORUMS",
        "CHAT",
    ]
    .into_iter()
    .find(|id| id.eq_ignore_ascii_case(value))
        && ids.iter().all(|id| id != system_id)
    {
        ids.push(system_id.into());
    }
    ids
}

const BATCH: usize = 400;

#[derive(Default)]
struct Query {
    positive: Vec<String>,
    negative: Vec<String>,
    conditions: String,
    params: Vec<Value>,
    include_spam: bool,
    include_trash: bool,
    narrow_keys: Option<Vec<i64>>,
}

impl Query {
    fn new(store: &Store, clauses: &[Clause<'_>]) -> Result<Option<Self>> {
        let labels = if clauses
            .iter()
            .any(|clause| matches!(clause.field, Field::Label))
        {
            store.labels()?
        } else {
            vec![]
        };
        let last_text = clauses
            .iter()
            .rposition(|clause| matches!(clause.field, Field::Text(_)));
        let mut query = Self::default();
        for (index, clause) in clauses.iter().enumerate() {
            let Clause {
                field,
                value,
                negated,
                phrase,
            } = *clause;
            match field {
                Field::Text(column) => {
                    let prefix = Some(index) == last_text
                        && !negated
                        && !phrase
                        && value.chars().count() >= 3;
                    let column = column.map_or(String::new(), |column| format!("{column}:"));
                    let term = format!("{column}\"{value}\"{}", if prefix { "*" } else { "" });
                    if negated {
                        query.negative.push(term);
                    } else {
                        query.positive.push(term);
                    }
                }
                Field::Label => {
                    let ids = label_ids(&labels, value);
                    if ids.is_empty() {
                        return Ok(None);
                    }
                    if !negated {
                        query.include_spam |= ids.iter().any(|id| id == "SPAM");
                        query.include_trash |= ids.iter().any(|id| id == "TRASH");
                    }
                    query.add_labels(store, &ids, negated)?;
                }
                Field::Is => {
                    let id = match value.to_ascii_lowercase().as_str() {
                        "unread" => "UNREAD",
                        "starred" => "STARRED",
                        _ => return Ok(None),
                    };
                    query.add_labels(store, &[id.to_string()], negated)?;
                }
                Field::Has if value.eq_ignore_ascii_case("attachment") => {
                    query.add_condition(
                        "EXISTS (SELECT 1 FROM bodies b WHERE b.message_id = m.id AND b.attachment_names <> '')",
                        negated,
                    );
                    if !negated && !query.narrow_keys.as_ref().is_some_and(Vec::is_empty) {
                        let sql = format!(
                            "SELECT m.fts_key FROM bodies b CROSS JOIN messages m ON m.id = b.message_id
                             WHERE b.attachment_names <> '' AND m.fts_key IS NOT NULL LIMIT {}",
                            BATCH + 1
                        );
                        query.consider_keys(store, &sql, &[])?;
                    }
                }
                Field::Before | Field::After => {
                    let Some(date) = date_bound(value) else {
                        return Ok(None);
                    };
                    query.add_condition(
                        if matches!(field, Field::Before) {
                            "m.internal_date < ?"
                        } else {
                            "m.internal_date >= ?"
                        },
                        negated,
                    );
                    query.params.push(date.into());
                }
                Field::Has => return Ok(None),
            }
        }
        if !query.include_spam {
            query.add_condition("EXISTS (SELECT 1 FROM message_labels l WHERE l.message_id = m.id AND l.label_id = 'SPAM')", true);
        }
        if !query.include_trash {
            query.add_condition("EXISTS (SELECT 1 FROM message_labels l WHERE l.message_id = m.id AND l.label_id = 'TRASH')", true);
        }
        Ok(Some(query))
    }

    fn add_condition(&mut self, sql: &str, negated: bool) {
        self.conditions
            .push_str(if negated { " AND NOT (" } else { " AND (" });
        self.conditions.push_str(sql);
        self.conditions.push(')');
    }

    fn add_labels(&mut self, store: &Store, ids: &[String], negated: bool) -> Result<()> {
        let (placeholders, has_label) = label_condition(ids.len());
        self.add_condition(&has_label, negated);
        self.params.extend(ids.iter().cloned().map(Value::Text));
        if !negated && !self.narrow_keys.as_ref().is_some_and(Vec::is_empty) {
            // thread_labels has an index by label and includes hidden messages.
            // Filter by message labels before treating any candidate as a match.
            let sql = format!(
                "SELECT m.fts_key FROM thread_labels tl CROSS JOIN messages m ON m.thread_id = tl.thread_id
                 WHERE tl.label_id IN ({placeholders}) AND {has_label} AND m.fts_key IS NOT NULL LIMIT {}",
                BATCH + 1
            );
            let ids: Vec<_> = ids.iter().cycle().take(ids.len() * 2).collect();
            self.consider_keys(store, &sql, &ids)?;
        }
        Ok(())
    }

    fn consider_keys(&mut self, store: &Store, sql: &str, values: &[&String]) -> Result<()> {
        let mut stmt = store.conn.prepare_cached(sql)?;
        let keys: Vec<i64> = stmt
            .query_map(params_from_iter(values), |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if keys.len() <= BATCH
            && self
                .narrow_keys
                .as_ref()
                .is_none_or(|old| keys.len() < old.len())
        {
            self.narrow_keys = Some(keys);
        }
        Ok(())
    }
}

fn label_condition(count: usize) -> (String, String) {
    let placeholders = vec!["?"; count].join(",");
    let condition = format!(
        "EXISTS (SELECT 1 FROM message_labels l WHERE l.message_id = m.id AND l.label_id IN ({placeholders}))"
    );
    (placeholders, condition)
}

struct Candidate {
    key: i64,
    date: i64,
    seq: i64,
    snippet: String,
}

impl Store {
    /// Re-reads Gmail candidates without bodies. For simple conjunctions, local
    /// label state can disqualify an older Gmail match. Other operators remain
    /// Gmail's responsibility, including text that is absent from the cache.
    pub fn remote_search_summaries(
        &self,
        query: &str,
        ids: &[String],
    ) -> Result<Vec<ThreadSummary>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let read = self.conn.unchecked_transaction()?;
        let clauses = parse(query).filter(|clauses| {
            !query.contains(['{', '}', '(', ')'])
                && !clauses.iter().any(|c| {
                    matches!(c.field, Field::Text(None))
                        && !c.phrase
                        && c.value.eq_ignore_ascii_case("OR")
                })
        });
        let mut filter = Query::default();
        let mut allow_hidden = false;
        if let Some(clauses) = clauses {
            let labels = if clauses.iter().any(|c| matches!(c.field, Field::Label)) {
                self.labels()?
            } else {
                vec![]
            };
            for clause in clauses {
                let mut negated = clause.negated;
                let ids = match clause.field {
                    Field::Label => label_ids(&labels, clause.value),
                    Field::Is => match clause.value.to_ascii_lowercase().as_str() {
                        "read" => {
                            negated = !negated;
                            vec!["UNREAD".into()]
                        }
                        "unread" => vec!["UNREAD".into()],
                        "starred" => vec!["STARRED".into()],
                        "important" => vec!["IMPORTANT".into()],
                        _ => continue,
                    },
                    Field::Text(None) if !clause.phrase => {
                        let Some((operator, value)) = clause.value.split_once(':') else {
                            continue;
                        };
                        if !operator.eq_ignore_ascii_case("in") {
                            continue;
                        }
                        let value = value.to_ascii_uppercase();
                        if value == "ANYWHERE" && !negated {
                            allow_hidden = true;
                        }
                        match value.as_str() {
                            "INBOX" | "SENT" | "SPAM" | "TRASH" => vec![value],
                            _ => continue,
                        }
                    }
                    _ => continue,
                };
                if ids.is_empty() {
                    continue;
                }
                filter.include_spam |= !negated && ids.iter().any(|id| id == "SPAM");
                filter.include_trash |= !negated && ids.iter().any(|id| id == "TRASH");
                filter.add_condition(&label_condition(ids.len()).1, negated);
                filter.params.extend(ids.into_iter().map(Value::Text));
            }
        } else {
            allow_hidden = query.to_ascii_lowercase().contains("in:anywhere")
                || query.to_ascii_lowercase().contains("in:spam")
                || query.to_ascii_lowercase().contains("in:trash");
        }
        for (included, label) in [
            (filter.include_spam, "SPAM"),
            (filter.include_trash, "TRASH"),
        ] {
            if !allow_hidden && !included {
                filter.add_condition(&label_condition(1).1, true);
                filter.params.push(label.to_owned().into());
            }
        }
        let sql = format!(
            "SELECT id, subject, snippet, senders, last_date, message_count, unread_count
             FROM threads WHERE id = ? AND EXISTS (
                 SELECT 1 FROM messages m WHERE m.thread_id = threads.id{}
             )",
            filter.conditions
        );
        let mut stmt = read.prepare_cached(&sql)?;
        let mut rows = Vec::new();
        for id in ids {
            if let Some(summary) = stmt
                .query_row(
                    params_from_iter(
                        std::iter::once(id as &dyn ToSql)
                            .chain(filter.params.iter().map(|param| param as &dyn ToSql)),
                    ),
                    summary_from_row,
                )
                .optional()?
            {
                rows.push(summary);
            }
        }
        Ok(rows)
    }

    /// Local message search with Gmail-style filters. The newest matching
    /// message supplies each thread's excerpt and position in the result.
    pub fn search(&self, query: &str, limit: u32) -> Result<Vec<SearchHit>> {
        if limit == 0 {
            return Ok(vec![]);
        }
        let Some(clauses) = parse(query) else {
            return Ok(vec![]);
        };
        // Candidate rows, labels, snippets and summaries must agree even if
        // the actor commits new metadata while a search is reading.
        let read = self.conn.unchecked_transaction()?;
        let Some(Query {
            positive,
            negative,
            mut conditions,
            mut params,
            narrow_keys,
            ..
        }) = Query::new(self, &clauses)?
        else {
            return Ok(vec![]);
        };
        let positive = positive.join(" AND ");
        let negative = negative.join(" OR ");
        let matches = match (positive.is_empty(), negative.is_empty()) {
            (true, _) => String::new(),
            (false, true) => positive,
            (false, false) => format!("({positive}) NOT ({negative})"),
        };
        let has_positive = !matches.is_empty();
        let source = if has_positive {
            "fts CROSS JOIN messages m ON m.fts_key = fts.rowid WHERE fts MATCH ? AND fts.rowid < ?"
        } else if negative.is_empty() {
            "messages m WHERE m.fts_key < ?"
        } else {
            "messages m WHERE m.fts_key NOT IN (SELECT rowid FROM fts WHERE fts MATCH ?) AND m.fts_key < ?"
        };
        let keys = if has_positive {
            "fts.rowid"
        } else {
            "m.fts_key"
        };
        if let Some(keys_sample) = &narrow_keys {
            if keys_sample.is_empty() {
                return Ok(vec![]);
            }
            conditions.push_str(&format!(" AND {keys} IN (SELECT value FROM json_each(?))"));
            params.push(serde_json::to_string(keys_sample)?.into());
        }
        let snippet = match (has_positive, narrow_keys.is_some()) {
            (true, true) => "snippet(fts, -1, '[', ']', '…', 12)",
            (true, false) => "''",
            (false, _) => "m.snippet",
        };
        let sql = format!(
            "SELECT m.thread_id, {keys}, m.internal_date, m.seq, {snippet} FROM {source}
             {conditions} ORDER BY {keys} DESC LIMIT {BATCH}"
        );
        let mut search = read.prepare_cached(&sql)?;
        let mut before = i64::MAX;
        let mut chosen: HashMap<String, Candidate> = HashMap::new();
        let limit = limit as usize;
        loop {
            let text = if has_positive {
                Some(&matches)
            } else {
                (!negative.is_empty()).then_some(&negative)
            };
            let bound = Value::Integer(before);
            let mut rows = search.query(params_from_iter(
                text.into_iter()
                    .map(|text| text as &dyn ToSql)
                    .chain([&bound as &dyn ToSql])
                    .chain(params.iter().map(|value| value as &dyn ToSql)),
            ))?;
            let mut count = 0;
            while let Some(row) = rows.next()? {
                let thread = row.get(0)?;
                let candidate = Candidate {
                    key: row.get(1)?,
                    date: row.get(2)?,
                    seq: row.get(3)?,
                    snippet: row.get(4)?,
                };
                before = candidate.key;
                count += 1;
                match chosen.entry(thread) {
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(candidate);
                    }
                    std::collections::hash_map::Entry::Occupied(mut entry) => {
                        let previous = entry.get();
                        if (candidate.date, candidate.seq) > (previous.date, previous.seq) {
                            entry.insert(candidate);
                        }
                    }
                }
            }
            if count < BATCH {
                break;
            }
            // Keys may move forward on collision (or be clamped for extreme
            // dates). Stop only once unseen keys cannot beat the cutoff date.
            let bound = (before - 1).div_euclid(1024);
            if bound < MAX_KEY_DATE
                && chosen.values().filter(|hit| hit.date > bound).count() >= limit
            {
                break;
            }
        }
        let mut chosen: Vec<_> = chosen.into_iter().collect();
        chosen.sort_unstable_by_key(|(_, hit)| std::cmp::Reverse((hit.date, hit.seq)));
        chosen.truncate(limit);

        if has_positive && narrow_keys.is_none() && !chosen.is_empty() {
            let mut indices: HashMap<_, _> = chosen
                .iter()
                .enumerate()
                .map(|(i, (_, hit))| (hit.key, i))
                .collect();
            let keys = chosen
                .iter()
                .map(|(_, hit)| hit.key.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let lo = *indices.keys().min().unwrap();
            let hi = *indices.keys().max().unwrap();
            // The MATCH runs once, even when the excerpts come from distant rows.
            let mut snippets = read.prepare(&format!(
                "SELECT rowid, CASE WHEN rowid IN ({keys}) THEN snippet(fts, -1, '[', ']', '…', 12) END
                 FROM fts WHERE fts MATCH ? AND rowid BETWEEN ? AND ?"
            ))?;
            let mut rows = snippets.query(rusqlite::params![matches, lo, hi])?;
            while let Some(row) = rows.next()? {
                let key: i64 = row.get(0)?;
                if let Some(index) = indices.remove(&key) {
                    chosen[index].1.snippet = row.get(1)?;
                }
            }
        }
        let mut summary = read.prepare_cached(
            "SELECT id, subject, snippet, senders, last_date, message_count, unread_count FROM threads WHERE id = ?",
        )?;
        chosen
            .into_iter()
            .map(|(id, hit)| {
                Ok(SearchHit {
                    thread: summary.query_row([id], summary_from_row)?,
                    excerpt: hit.snippet,
                })
            })
            .collect()
    }
}
