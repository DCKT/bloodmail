//! Gmail -> SQLite synchronisation. Network work happens here, in the
//! caller's task; every store access is a short job on the writer thread
//! (`StoreHandle::with`), so no `&mut Store` is held across an await.

use std::collections::{BTreeSet, HashSet};
use std::time::Duration;

use futures::stream::{self, StreamExt};

use crate::actor::{Emit, Event, Phase, StoreHandle, SyncState};
use crate::error::{Error, Result};
use crate::gmail::{GmailClient, HistoryRecord, MessageMeta, Thread, ThreadRef};
use crate::mime::{self, ParsedMessage, decode_header};
use crate::store::{NewMessage, Store};

pub const CONCURRENCY: usize = 8;
/// Events are flushed in batches of this many threads or bodies.
const EVENT_BATCH: usize = 25;

#[derive(Debug, Clone)]
pub struct SyncOptions {
    /// Initial sync window: threads newer than this many days. Only applies
    /// to the first sync and to full resyncs.
    pub days: u32,
    pub concurrency: usize,
    /// Labels kept in sync. A label event for an unknown message that adds
    /// one of these pulls its thread in (e.g. archived mail moved back to
    /// the inbox).
    pub tracked_labels: Vec<String>,
    /// Period of automatic metadata sync while the core is running.
    pub poll_interval: Duration,
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self {
            days: 30,
            concurrency: CONCURRENCY,
            tracked_labels: vec!["INBOX".into()],
            poll_interval: Duration::from_secs(15),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncKind {
    Initial,
    Incremental,
    /// History id expired; everything was re-listed and stale threads swept.
    FullResync,
}

#[derive(Debug, Clone)]
pub struct SyncReport {
    pub kind: SyncKind,
    /// Threads inserted, updated or removed locally, sorted. The UI re-reads
    /// these.
    pub changed_threads: Vec<String>,
    /// True after a full resync: unchanged threads were skipped, so
    /// `changed_threads` is not exhaustive and the UI should reload its lists.
    pub full_reload: bool,
    pub bodies_fetched: usize,
    /// Bodies that failed this pass; each is retried later with backoff.
    pub bodies_failed: usize,
}

/// One sync pass: initial when no history id is stored, otherwise incremental
/// with a fallback to a full resync.
pub async fn sync(
    gmail: &GmailClient,
    store: &StoreHandle,
    opts: &SyncOptions,
) -> Result<SyncReport> {
    sync_with(gmail, store, opts, &|_| {}).await
}

/// Full pass including bodies (what `sync` and CLI-style callers want).
pub(crate) async fn sync_with(
    gmail: &GmailClient,
    store: &StoreHandle,
    opts: &SyncOptions,
    emit: Emit<'_>,
) -> Result<SyncReport> {
    run_sync(gmail, store, opts, emit, true, None).await
}

/// Metadata only; the `Core` runs the body pass as its own background task so
/// polling continues while bodies download.
pub(crate) async fn sync_metadata(
    gmail: &GmailClient,
    store: &StoreHandle,
    opts: &SyncOptions,
    emit: Emit<'_>,
    arrivals_since: i64,
) -> Result<SyncReport> {
    run_sync(gmail, store, opts, emit, false, Some(arrivals_since)).await
}

async fn run_sync(
    gmail: &GmailClient,
    store: &StoreHandle,
    opts: &SyncOptions,
    emit: Emit<'_>,
    bodies: bool,
    arrivals_since: Option<i64>,
) -> Result<SyncReport> {
    phase(emit, Phase::Listing);
    let Some(start) = store.with(|s| s.history_id()).await? else {
        return initial(gmail, store, opts, SyncKind::Initial, emit, bodies).await;
    };
    match incremental(gmail, store, opts, &start, emit, bodies, arrivals_since).await {
        Err(Error::HistoryExpired) => {
            tracing::warn!("history id expired, running a full resync");
            // Mark and sweep: local mail stays until the new listing is in.
            initial(gmail, store, opts, SyncKind::FullResync, emit, bodies).await
        }
        other => other,
    }
}

fn phase(emit: Emit<'_>, phase: Phase) {
    emit(Event::SyncState(SyncState::Syncing { phase }));
}

async fn refresh_labels(gmail: &GmailClient, store: &StoreHandle) -> Result<()> {
    let labels = gmail.list_labels().await?;
    store.with(move |s| s.upsert_labels(&labels)).await
}

async fn initial(
    gmail: &GmailClient,
    store: &StoreHandle,
    opts: &SyncOptions,
    kind: SyncKind,
    emit: Emit<'_>,
    bodies: bool,
) -> Result<SyncReport> {
    // Capture the history id before listing: anything that changes while we
    // list is then replayed by the first incremental pass.
    let profile = gmail.get_profile().await?;
    let email = profile.email_address.clone();
    store
        .with(move |s| {
            match s.account()? {
                Some(owner) if !owner.eq_ignore_ascii_case(&email) => {
                    return Err(Error::Auth(
                        "Gmail account does not match the local mailbox".into(),
                    ));
                }
                Some(_) => {}
                None => s.set_account(&email)?,
            }
            Ok(())
        })
        .await?;
    refresh_labels(gmail, store).await?;

    let q = format!("newer_than:{}d", opts.days);
    let mut refs: Vec<ThreadRef> = Vec::new();
    let mut seen = HashSet::new();
    for label in &opts.tracked_labels {
        for r in gmail.list_all_threads(&[label.as_str()], Some(&q)).await? {
            if seen.insert(r.id.clone()) {
                refs.push(r);
            }
        }
    }
    let listed: BTreeSet<String> = refs.iter().map(|r| r.id.clone()).collect();
    // A thread whose remote history id matches what we stored is unchanged;
    // this is what makes a rerun of an interrupted first sync cheap.
    let stale: Vec<String> = store
        .with(move |s| {
            let mut stale = Vec::new();
            for r in &refs {
                let local = s.thread_history_id(&r.id)?;
                if r.history_id.is_none() || local != r.history_id {
                    stale.push(r.id.clone());
                }
            }
            Ok(stale)
        })
        .await?;

    phase(emit, Phase::Threads);
    let mut changed = fetch_and_store_threads(gmail, store, &stale, opts.concurrency, emit).await?;
    if kind == SyncKind::FullResync {
        // Local threads the listing did not return may still be live (an old
        // thread unarchived into INBOX, SENT-only, DRAFT-only): confirm each
        // with Gmail. 404 deletes it, anything else refreshes it.
        let candidates = store.with(move |s| s.threads_not_in(&listed)).await?;
        changed.extend(
            fetch_and_store_threads(gmail, store, &candidates, opts.concurrency, emit).await?,
        );
        emit(Event::ThreadsChanged {
            ids: Vec::new(),
            full_reload: true,
        });
    }
    // Persisted once metadata is in; bodies below are best-effort and resume
    // on the next pass. An interrupted listing never gets here and restarts.
    sync_drafts(gmail, store, emit).await?;
    let h = profile.history_id.clone();
    store
        .with(move |s| {
            s.set_history_id(&h)?;
            s.confirm_sync_pass(Some(&h))
        })
        .await?;

    let (bodies_fetched, bodies_failed) = if bodies {
        let p = fetch_bodies_pass(
            gmail,
            store,
            opts.concurrency,
            now_secs(),
            emit,
            mime::parse_raw,
        )
        .await?;
        (p.fetched, p.failed)
    } else {
        (0, 0)
    };
    Ok(SyncReport {
        kind,
        changed_threads: changed.into_iter().collect(),
        full_reload: kind == SyncKind::FullResync,
        bodies_fetched,
        bodies_failed,
    })
}

async fn incremental(
    gmail: &GmailClient,
    store: &StoreHandle,
    opts: &SyncOptions,
    start: &str,
    emit: Emit<'_>,
    bodies: bool,
    arrivals_since: Option<i64>,
) -> Result<SyncReport> {
    let batch = gmail.history_since(start).await?;
    refresh_labels(gmail, store).await?;
    let tracked = opts.tracked_labels.clone();
    let records = batch.records;
    let track_arrivals =
        arrivals_since.is_some() && batch.history_id.as_deref().is_some_and(|id| id != start);
    let (mut changed, refetch, arrivals) = store
        .with(move |s| {
            let mut changed = BTreeSet::new();
            let mut refetch = BTreeSet::new();
            let mut arrivals = HashSet::new();
            if track_arrivals {
                for added in records.iter().flat_map(|rec| &rec.messages_added) {
                    if s.thread_of_message(&added.message.id)?.is_none() {
                        arrivals.insert(added.message.id.clone());
                    }
                }
                for deleted in records.iter().flat_map(|rec| &rec.messages_deleted) {
                    arrivals.remove(&deleted.message.id);
                }
            }
            for rec in &records {
                apply_record(s, rec, &tracked, &mut changed, &mut refetch)?;
            }
            Ok((changed, refetch, arrivals))
        })
        .await?;
    if !changed.is_empty() {
        emit(Event::ThreadsChanged {
            ids: changed.iter().cloned().collect(),
            full_reload: false,
        });
    }
    phase(emit, Phase::Threads);
    let ids: Vec<String> = refetch.into_iter().collect();
    changed.extend(fetch_and_store_threads(gmail, store, &ids, opts.concurrency, emit).await?);
    sync_drafts(gmail, store, emit).await?;
    if let Some(h) = batch.history_id {
        let count = store
            .with(move |s| {
                let count = match arrivals_since {
                    Some(since) => s.count_new_unread_inbox(&arrivals, since)?,
                    None => 0,
                };
                s.set_history_id(&h)?;
                s.confirm_sync_pass(Some(&h))?;
                Ok(count)
            })
            .await?;
        if count > 0 {
            emit(Event::NewInboxMail(count));
        }
    }
    let (bodies_fetched, bodies_failed) = if bodies {
        let p = fetch_bodies_pass(
            gmail,
            store,
            opts.concurrency,
            now_secs(),
            emit,
            mime::parse_raw,
        )
        .await?;
        (p.fetched, p.failed)
    } else {
        (0, 0)
    };
    Ok(SyncReport {
        kind: SyncKind::Incremental,
        changed_threads: changed.into_iter().collect(),
        full_reload: false,
        bodies_fetched,
        bodies_failed,
    })
}

/// Label and delete events are applied locally. New messages cannot be
/// reconstructed from the event, so their threads are queued for a refetch.
fn apply_record(
    store: &mut Store,
    rec: &HistoryRecord,
    tracked: &[String],
    changed: &mut BTreeSet<String>,
    refetch: &mut BTreeSet<String>,
) -> Result<()> {
    for e in &rec.messages_added {
        refetch.insert(e.message.thread_id.clone());
    }
    for e in &rec.messages_deleted {
        if let Some(t) = store.delete_message(&e.message.id)? {
            changed.insert(t);
        }
    }
    for e in &rec.labels_added {
        match store.apply_label_change(&e.message.id, &e.label_ids, &[])? {
            Some(t) => {
                changed.insert(t);
            }
            None if e.label_ids.iter().any(|l| tracked.contains(l)) => {
                refetch.insert(e.message.thread_id.clone());
            }
            None => {}
        }
    }
    for e in &rec.labels_removed {
        if let Some(t) = store.apply_label_change(&e.message.id, &[], &e.label_ids)? {
            changed.insert(t);
        }
    }
    Ok(())
}

/// Fetches thread metadata with bounded concurrency and stores each thread in
/// its own short write. The write runs inside the buffered future, so other
/// fetches keep progressing meanwhile. A thread that 404s was deleted
/// remotely and is removed locally. Emits one `ThreadsChanged` per batch.
async fn fetch_and_store_threads(
    gmail: &GmailClient,
    store: &StoreHandle,
    ids: &[String],
    concurrency: usize,
    emit: Emit<'_>,
) -> Result<BTreeSet<String>> {
    let mut changed = BTreeSet::new();
    let mut batch: Vec<String> = Vec::new();
    let mut results = stream::iter(ids.iter().cloned())
        .map(|id| async move {
            let r = match gmail.get_thread_metadata(&id).await {
                Ok(thread) => {
                    let (tid, hid, msgs) = thread_parts(&thread);
                    store
                        .with(move |s| s.upsert_thread(&tid, hid.as_deref(), &msgs))
                        .await
                }
                Err(Error::Api { status: 404, .. }) => {
                    let tid = id.clone();
                    store.with(move |s| s.delete_thread(&tid)).await
                }
                Err(e) => Err(e),
            };
            (id, r)
        })
        .buffer_unordered(concurrency.max(1));
    while let Some((id, r)) = results.next().await {
        if let Err(e) = r {
            flush(emit, &mut batch);
            return Err(e);
        }
        changed.insert(id.clone());
        batch.push(id);
        if batch.len() >= EVENT_BATCH {
            flush(emit, &mut batch);
        }
    }
    flush(emit, &mut batch);
    Ok(changed)
}

fn flush(emit: Emit<'_>, batch: &mut Vec<String>) {
    if !batch.is_empty() {
        emit(Event::ThreadsChanged {
            ids: std::mem::take(batch),
            full_reload: false,
        });
    }
}

pub(crate) fn thread_parts(thread: &Thread) -> (String, Option<String>, Vec<NewMessage>) {
    (
        thread.id.clone(),
        thread.history_id.clone(),
        thread.messages.iter().map(to_new_message).collect(),
    )
}

fn to_new_message(m: &MessageMeta) -> NewMessage {
    let h = |name: &str| {
        m.header(name)
            .map(|v| decode_header(name, v))
            .unwrap_or_default()
    };
    NewMessage {
        id: m.id.clone(),
        thread_id: m.thread_id.clone(),
        internal_date: m
            .internal_date
            .as_deref()
            .and_then(|d| d.parse().ok())
            .unwrap_or(0),
        snippet: m.snippet.clone(),
        subject: h("Subject"),
        from: h("From"),
        to: h("To"),
        cc: h("Cc"),
        date_header: m.header("Date").unwrap_or_default().to_string(),
        labels: m.label_ids.clone(),
    }
}

pub(crate) fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Result of a body pass.
#[derive(Debug, Clone, Default)]
pub struct BodyPass {
    pub fetched: usize,
    pub failed: usize,
    /// The pass stopped because the network is unreachable.
    pub offline: bool,
}

type Parser = fn(&[u8]) -> Option<ParsedMessage>;

enum Outcome {
    Stored(Option<String>),
    Skipped,
    Failed(Error),
}

/// Best-effort body pass; returns (fetched, failed). See [`BodyPass`].
pub async fn fetch_bodies(
    gmail: &GmailClient,
    store: &StoreHandle,
    concurrency: usize,
    now: i64,
) -> Result<(usize, usize)> {
    let p = fetch_bodies_pass(gmail, store, concurrency, now, &|_| {}, mime::parse_raw).await?;
    Ok((p.fetched, p.failed))
}

/// Test hook: like [`fetch_bodies`] with an injectable parser.
#[doc(hidden)]
pub async fn fetch_bodies_with_parser(
    gmail: &GmailClient,
    store: &StoreHandle,
    concurrency: usize,
    now: i64,
    parser: fn(&[u8]) -> Option<ParsedMessage>,
) -> Result<BodyPass> {
    fetch_bodies_pass(gmail, store, concurrency, now, &|_| {}, parser).await
}

/// A message-level error (decode, 4xx, repeated 5xx, timeout, parser panic)
/// is counted and rescheduled with backoff. A connect error means the
/// network is down: the pass stops without charging any message and reports
/// `offline`. An auth failure is fatal. Pending events are flushed on every
/// exit path.
pub(crate) async fn fetch_bodies_pass(
    gmail: &GmailClient,
    store: &StoreHandle,
    concurrency: usize,
    now: i64,
    emit: Emit<'_>,
    parser: Parser,
) -> Result<BodyPass> {
    let ids = store.with(move |s| s.messages_missing_body(now)).await?;
    let mut pass = BodyPass::default();
    if ids.is_empty() {
        return Ok(pass);
    }
    phase(emit, Phase::Bodies);
    // distinct threads per batch: one UI refresh per thread per flush
    let mut batch: BTreeSet<String> = BTreeSet::new();
    let flush_set = |batch: &mut BTreeSet<String>| {
        if !batch.is_empty() {
            emit(Event::ThreadsChanged {
                ids: std::mem::take(batch).into_iter().collect(),
                full_reload: false,
            });
        }
    };
    let mut results = stream::iter(ids)
        .map(|id| async move {
            // another task (an opened message) may be on it, or have finished
            // it since this list was captured
            let Some(_claim) = store.claim_body(&id) else {
                return (id, Outcome::Skipped);
            };
            let mid = id.clone();
            match store.with(move |s| s.needs_body(&mid)).await {
                Ok(true) => {}
                Ok(false) => return (id, Outcome::Skipped),
                Err(e) => return (id, Outcome::Failed(e)),
            }
            let out = match gmail.get_message_raw(&id).await {
                Ok(raw) => match store_body(store, &id, raw, parser).await {
                    Ok(t) => Outcome::Stored(t),
                    Err(e) => Outcome::Failed(e),
                },
                // deleted between metadata and body fetch; the next history
                // pass removes the message
                Err(Error::Api { status: 404, .. }) => {
                    let mid = id.clone();
                    match store.with(move |s| s.set_empty_body(&mid)).await {
                        Ok(()) => Outcome::Stored(None),
                        Err(e) => Outcome::Failed(e),
                    }
                }
                Err(e) => Outcome::Failed(e),
            };
            (id, out)
        })
        .buffer_unordered(concurrency.max(1));
    while let Some((id, out)) = results.next().await {
        match out {
            Outcome::Stored(t) => {
                pass.fetched += 1;
                batch.extend(t);
            }
            Outcome::Skipped => {}
            Outcome::Failed(e @ (Error::Auth(_) | Error::Closed)) => {
                flush_set(&mut batch);
                return Err(e);
            }
            Outcome::Failed(Error::Http(e)) if e.is_connect() => {
                tracing::warn!(error = %e, "network unavailable, stopping the body pass");
                pass.offline = true;
                break;
            }
            Outcome::Failed(e) => {
                tracing::warn!(message = %id, error = %e, "body fetch failed");
                if let Err(e) = store.with(move |s| s.record_body_failure(&id, now)).await {
                    flush_set(&mut batch);
                    return Err(e);
                }
                pass.failed += 1;
            }
        }
        if batch.len() >= EVENT_BATCH {
            flush_set(&mut batch);
        }
    }
    flush_set(&mut batch);
    Ok(pass)
}

/// Parses off the async workers and survives a parser panic (reported as an
/// error, so the message is charged with backoff instead of wedging a pass).
async fn store_body(
    store: &StoreHandle,
    id: &str,
    raw: Vec<u8>,
    parser: Parser,
) -> Result<Option<String>> {
    let (raw, parsed) = tokio::task::spawn_blocking(move || {
        let parsed = parser(&raw).unwrap_or_default();
        (raw, parsed)
    })
    .await
    .map_err(|e| Error::Internal(format!("body parser panicked: {e}")))?;
    let id = id.to_string();
    store
        .with(move |s| {
            if !s.needs_body(&id)? {
                return Ok(None);
            }
            s.set_body(&id, &parsed, &raw)?;
            s.thread_of_message(&id)
        })
        .await
}

/// Fetches one body immediately, ignoring the retry schedule. If a body pass
/// or another call is already downloading it, waits for that and does not
/// download again. A message Gmail no longer has gets an empty body. The UI
/// reaches this through `CoreHandle::fetch_body_now`.
pub async fn fetch_body_now(
    gmail: &GmailClient,
    store: &StoreHandle,
    message_id: &str,
) -> Result<()> {
    let mut waited = 0;
    let _claim = loop {
        if let Some(c) = store.claim_body(message_id) {
            break c;
        }
        waited += 1;
        if waited > 2400 {
            return Err(Error::Internal(
                "timed out waiting for a body download".into(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let mid = message_id.to_string();
    let (known, needed) = store
        .with(move |s| Ok((s.thread_of_message(&mid)?.is_some(), s.needs_body(&mid)?)))
        .await?;
    if !known {
        return Err(Error::NotFound(format!("message {message_id}")));
    }
    if !needed {
        return Ok(());
    }
    match gmail.get_message_raw(message_id).await {
        Ok(raw) => {
            store_body(store, message_id, raw, mime::parse_raw).await?;
            Ok(())
        }
        Err(Error::Api { status: 404, .. }) => {
            let mid = message_id.to_string();
            store.with(move |s| s.set_empty_body(&mid)).await
        }
        Err(e) => Err(e),
    }
}

// History refers to replaceable message ids. Only drafts.list associates
// them with the stable draft ids, including after a missed deletion.
async fn sync_drafts(gmail: &GmailClient, store: &StoreHandle, emit: Emit<'_>) -> Result<()> {
    let _guard = store.draft_lock.lock().await;
    let mut known = store.with(|s| s.remote_versions()).await?;
    let mut updates = vec![];
    for d in gmail.drafts().await? {
        if known.remove(&d.id).as_ref() == Some(&d.message.id) {
            continue;
        }
        let raw = match gmail.get_message_raw(&d.message.id).await {
            Err(Error::Api { status: 404, .. }) => continue,
            Err(Error::Decode(_)) => {
                tracing::warn!("skipping an unreadable remote draft");
                continue;
            }
            Err(Error::Http(e)) if e.is_decode() => {
                tracing::warn!("skipping an unreadable remote draft");
                continue;
            }
            other => other?,
        };
        let Ok(draft) = crate::Draft::remote(&raw, d.message.thread_id) else {
            tracing::warn!("skipping an unreadable remote draft");
            continue;
        };
        updates.push((d.id, d.message.id, draft));
    }
    if store
        .with(move |s| s.reconcile(known.into_keys().collect(), updates))
        .await?
    {
        emit(Event::DraftsChanged)
    }
    Ok(())
}
