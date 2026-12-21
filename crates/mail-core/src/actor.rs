//! The single writer. `Core::spawn` runs sync and body fetches on a private
//! tokio runtime thread; the `Store` lives on its own thread and applies
//! short write jobs, so no `&mut Store` is ever held across a network wait.
//! The UI talks to it with `CoreHandle` commands and receives `Event`s; it
//! reads data through its own `Store::open_readonly` connection.

mod drafts;
mod search;
use crate::{
    Draft, SendId,
    store::drafts::{Edit, Work},
};
use std::collections::HashSet;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::sync::mpsc::{
    UnboundedReceiver, UnboundedSender, WeakUnboundedSender, unbounded_channel,
};
use tokio::task::JoinHandle;

use crate::error::{Error, Result};
use crate::gmail::GmailClient;
use crate::ops::{GroupId, Op};
use crate::store::Store;
use crate::sync::{
    BodyPass, SyncOptions, SyncReport, fetch_bodies_pass, fetch_body_now, now_secs, sync_metadata,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Profile, labels, listing or history.
    Listing,
    Threads,
    Bodies,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncState {
    /// Nothing is running (metadata and bodies are both done).
    Idle,
    Syncing {
        phase: Phase,
    },
    /// Network unreachable; the next poll or `sync_now` retries.
    Offline,
    Error(String),
}

/// What the core tells the app. The contract:
///
/// - Events are **re-read hints, not data**: on one, re-read through your
///   read-only `Store` connection.
/// - Every event is sent **after** the write it announces has committed.
/// - Events are batched per write batch, never per message.
/// - `Stopped` is always the last event.
/// - Order is kept within one task but not across tasks: a `BodyReady` can
///   arrive before the `ThreadsChanged` that announces its thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    DraftsChanged,
    SendQueued {
        id: SendId,
        send_at: i64,
    },
    Sent {
        id: SendId,
        thread: String,
    },
    SendFailed {
        id: SendId,
        reason: String,
    },
    /// Re-read these threads. `full_reload`: re-read every list.
    ThreadsChanged {
        ids: Vec<String>,
        full_reload: bool,
    },
    /// Number of new unread inbox messages committed in an incremental pass.
    NewInboxMail(usize),
    /// Gmail search IDs that are available in the cache. A failed search can
    /// include partial results. The generation belongs to the caller.
    RemoteSearchFinished {
        generation: u64,
        ids: Vec<String>,
        failed: bool,
    },
    /// A body requested with `fetch_body_now` is stored (possibly empty if
    /// Gmail no longer has the message).
    BodyReady(String),
    /// A body requested with `fetch_body_now` could not be fetched.
    BodyFailed {
        id: String,
        offline: bool,
    },
    SyncState(SyncState),
    /// The refresh token is missing or revoked: run `rmail login`.
    AuthRequired,
    /// An optimistic op failed permanently on Gmail and was reverted
    /// locally from its recorded previous labels: re-read `thread`, show a
    /// notice, and forget the undo toast for `group`. Also used for ops
    /// refused outright at apply (a bad label): nothing was applied.
    OpFailed {
        group: GroupId,
        thread: String,
        reason: String,
    },
    /// The answer to `CoreHandle::undo`: `ok=false` when the group had
    /// nothing left to undo or its undo window (60 s) had expired.
    Undone {
        group: GroupId,
        ok: bool,
    },
    /// Number of ops recorded but not yet confirmed by a sync pass; for the
    /// status line. Emitted after the write that changed the queue.
    OpsPending(usize),
    /// The core has stopped and the database lock is released. Last event.
    Stopped,
}

pub(crate) type Emit<'a> = &'a (dyn Fn(Event) + Send + Sync);

type Job = Box<dyn FnOnce(&mut Store) + Send>;

/// Cloneable handle to the writer thread that owns the `Store`.
#[derive(Clone)]
pub struct StoreHandle {
    tx: mpsc::Sender<Job>,
    pub(crate) draft_lock: Arc<tokio::sync::Mutex<()>>,
    claims: Arc<Mutex<HashSet<String>>>,
}

/// Exclusive right to download one message body; released on drop.
pub struct BodyClaim {
    claims: Arc<Mutex<HashSet<String>>>,
    id: String,
}

impl Drop for BodyClaim {
    fn drop(&mut self) {
        self.claims.lock().unwrap().remove(&self.id);
    }
}

impl StoreHandle {
    /// Moves the store onto its own thread. The join handle completes once
    /// every `StoreHandle` clone is dropped; the writer lock is released then.
    pub fn spawn(mut store: Store) -> (Self, std::thread::JoinHandle<()>) {
        let (tx, rx) = mpsc::channel::<Job>();
        let join = std::thread::Builder::new()
            .name("rune-mail-store".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    job(&mut store);
                }
            })
            .expect("spawn store thread");
        let claims = Arc::new(Mutex::new(HashSet::new()));
        (
            Self {
                tx,
                claims,
                draft_lock: Arc::default(),
            },
            join,
        )
    }

    /// Runs `f` on the writer thread and awaits its result. Keep `f` short.
    /// A panic inside `f` is caught: any open transaction is rolled back and
    /// this call returns `Error::Internal`; the store keeps working.
    pub async fn with<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Store) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        let (otx, orx) = tokio::sync::oneshot::channel();
        self.tx
            .send(Box::new(move |s| {
                let r = match std::panic::catch_unwind(AssertUnwindSafe(|| f(&mut *s))) {
                    Ok(r) => r,
                    Err(_) => {
                        s.recover();
                        Err(Error::Internal("store job panicked".into()))
                    }
                };
                let _ = otx.send(r);
            }))
            .map_err(|_| Error::Closed)?;
        orx.await.map_err(|_| Error::Closed)?
    }

    /// Claims the download of one message body, or `None` if someone else
    /// (the body pass or another `fetch_body_now`) already has it.
    pub fn claim_body(&self, id: &str) -> Option<BodyClaim> {
        self.claims
            .lock()
            .unwrap()
            .insert(id.to_string())
            .then(|| BodyClaim {
                claims: self.claims.clone(),
                id: id.to_string(),
            })
    }
}

/// Local draft writer for an offline app. It has no Gmail client or sender.
pub struct LocalDraftWriter {
    store: StoreHandle,
    thread: std::thread::JoinHandle<()>,
    emit: Arc<dyn Fn(Event) + Send + Sync>,
}

impl LocalDraftWriter {
    pub fn spawn(store: Store, emit: impl Fn(Event) + Send + Sync + 'static) -> Self {
        let (store, thread) = StoreHandle::spawn(store);
        Self {
            store,
            thread,
            emit: Arc::new(emit),
        }
    }

    fn edit(&self, edit: Edit) {
        self.update_store(move |store| store.edit(edit, now_ms()).map(|_| Event::DraftsChanged));
    }

    /// Enqueues a local transaction and announces its committed result on the event sink.
    #[doc(hidden)]
    pub fn update_store(&self, update: impl FnOnce(&mut Store) -> Result<Event> + Send + 'static) {
        let emit = self.emit.clone();
        let _ = self
            .store
            .tx
            .send(Box::new(move |store| match update(store) {
                Ok(event) => emit(event),
                Err(error) => emit(Event::SyncState(SyncState::Error(error.to_string()))),
            }));
    }

    pub fn save_draft(&self, draft: Draft) {
        self.edit(Edit::Save(Box::new(draft), None));
    }

    pub fn delete_draft(&self, id: String) {
        self.edit(Edit::Delete(id));
    }

    pub fn resolve_uncertain_draft(&self, id: String, keep_local: bool) {
        self.edit(Edit::Resolve { id, keep_local });
    }

    /// Drains queued edits and releases the database writer lock.
    pub fn shutdown(self) {
        drop(self.store);
        let _ = self.thread.join();
    }
}

enum Command {
    Draft(Edit),
    ClaimDraft {
        requested_at: i64,
        reply: tokio::sync::oneshot::Sender<Result<Option<Work>>>,
    },
    SyncNow,
    SetFocused(bool),
    FetchBodyNow(String),
    Apply {
        group: u64,
        ops: Vec<Op>,
    },
    Undo {
        group: u64,
        undo_group: u64,
    },
    Shutdown,
}

/// Cloneable, `Send`, non-blocking: safe to call from the UI thread.
#[derive(Clone)]
pub struct CoreHandle {
    tx: UnboundedSender<Command>,
    stopped: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    /// Next `GroupId` to hand out; seeded once at spawn from the store's
    /// persisted high-water mark, so ids stay unique across restarts.
    groups: Arc<AtomicU64>,
    delay: Arc<AtomicU64>,
    remote_search: tokio::sync::watch::Sender<Option<search::Request>>,
}

impl CoreHandle {
    pub fn save_draft(&self, draft: Draft) {
        let _ = self
            .tx
            .send(Command::Draft(Edit::Save(Box::new(draft), None)));
    }
    pub fn delete_draft(&self, id: impl Into<String>) {
        let _ = self.tx.send(Command::Draft(Edit::Delete(id.into())));
    }
    /// Applies to subsequent sends only. Default 10 seconds.
    pub fn set_send_delay(&self, delay: Duration) {
        self.delay.store(
            delay.as_millis().min(i64::MAX as u128) as u64,
            Ordering::Relaxed,
        );
    }
    pub fn send(&self, draft: Draft) -> SendId {
        let id = SendId(rand::random());
        let at = now_ms().saturating_add(self.delay.load(Ordering::Relaxed) as i64);
        let _ = self
            .tx
            .send(Command::Draft(Edit::Save(Box::new(draft), Some((id, at)))));
        id
    }
    pub fn cancel_send(&self, id: SendId) {
        let _ = self.tx.send(Command::Draft(Edit::Cancel(id, now_ms())));
    }

    /// Releases an uncertain draft or send as an editable local draft after
    /// the user checks Gmail. This call alone schedules no upload.
    pub fn recover_uncertain_draft(&self, id: impl Into<String>) {
        let _ = self.tx.send(Command::Draft(Edit::Resolve {
            id: id.into(),
            keep_local: true,
        }));
    }

    /// Removes an uncertain local snapshot without modifying Gmail.
    pub fn dismiss_uncertain_draft(&self, id: impl Into<String>) {
        let _ = self.tx.send(Command::Draft(Edit::Resolve {
            id: id.into(),
            keep_local: false,
        }));
    }

    /// Applies `ops` optimistically: one undo group per call (a visual
    /// selection), applied locally in one transaction, recorded in
    /// `pending_ops`, announced by `ThreadsChanged`, then sent. Non-blocking;
    /// the returned id is what [`CoreHandle::undo`] takes.
    pub fn apply(&self, ops: Vec<Op>) -> GroupId {
        let group = GroupId(self.groups.fetch_add(1, Ordering::Relaxed));
        let _ = self.tx.send(Command::Apply {
            group: group.0,
            ops,
        });
        group
    }

    /// Undoes a group. Ops not sent yet are dropped and reverted locally;
    /// ops already sent are inverted by restore ops that put every touched
    /// message back to its recorded previous labels. Returns the group id
    /// of those restore ops (unused if nothing had been sent). Undo of an
    /// undo is not supported; undoing a group whose rows sync already
    /// confirmed is a no-op.
    pub fn undo(&self, group: GroupId) -> GroupId {
        let undo_group = GroupId(self.groups.fetch_add(1, Ordering::Relaxed));
        let _ = self.tx.send(Command::Undo {
            group: group.0,
            undo_group: undo_group.0,
        });
        undo_group
    }

    /// Start a metadata sync now. If a pass is running, request a follow-up
    /// after it succeeds. Bodies download in the background.
    pub fn sync_now(&self) {
        let _ = self.tx.send(Command::SyncNow);
    }
    /// Sync is periodic regardless of focus. Gaining focus requests a refresh.
    pub fn set_focused(&self, focused: bool) {
        let _ = self.tx.send(Command::SetFocused(focused));
    }
    /// Fetch one body right away, even while a sync is running. Answered by
    /// `BodyReady` or `BodyFailed`. At most 4 run at once; when more are
    /// queued the newest requests win and the oldest get `BodyFailed`.
    pub fn fetch_body_now(&self, message_id: impl Into<String>) {
        let _ = self.tx.send(Command::FetchBodyNow(message_id.into()));
    }
    /// Replaces the active Gmail search. The original query is sent as `q`.
    pub fn search_remote(&self, generation: u64, query: impl Into<String>) {
        self.remote_search.send_replace(Some(search::Request {
            generation,
            query: query.into(),
        }));
    }

    pub fn cancel_remote_search(&self) {
        self.remote_search.send_replace(None);
    }
    /// Stops the core; `Event::Stopped` follows once the lock is released.
    pub fn shutdown(&self) {
        let _ = self.tx.send(Command::Shutdown);
    }
    pub fn is_stopped(&self) -> bool {
        self.tx.is_closed()
    }
    /// [`CoreHandle::shutdown`], then blocks until the core has stopped and released the
    /// database lock, or `timeout` passes. Returns whether it stopped. For quitting only: it
    /// blocks the calling thread.
    pub fn shutdown_wait(&self, timeout: Duration) -> bool {
        self.shutdown();
        let (lock, cv) = &*self.stopped;
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _) = cv
            .wait_timeout_while(guard, timeout, |done| !*done)
            .unwrap_or_else(|e| e.into_inner());
        *guard
    }
}

pub struct Core;

impl Core {
    /// Starts the core thread and returns the commands handle plus a plain
    /// `std::sync::mpsc` receiver for events (drainable without async). The
    /// receiver disconnects after `Event::Stopped`. Create one `GmailClient`
    /// and pass it here: its rate limiter is shared by everything the core
    /// does.
    pub fn spawn(
        store: Store,
        gmail: GmailClient,
        opts: SyncOptions,
    ) -> (CoreHandle, mpsc::Receiver<Event>) {
        let (tx, rx) = mpsc::channel();
        let handle = Self::spawn_with(store, gmail, opts, move |e| {
            let _ = tx.send(e);
        });
        (handle, rx)
    }

    /// Like [`Core::spawn`] but pushes events into `on_event`, called on core
    /// threads. **It must never block and must never panic**: the Rune app
    /// calls `AppHandle::update` (unbounded queue) from it and returns at
    /// once. See [`Event`] for the delivery contract (hints, commit-before-
    /// event, `Stopped` last, no ordering across tasks).
    pub fn spawn_with(
        store: Store,
        gmail: GmailClient,
        opts: SyncOptions,
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> CoreHandle {
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (search_tx, search_rx) = tokio::sync::watch::channel(None);
        let cmd_weak = cmd_tx.downgrade();
        // seed the group counter before the store moves to its writer thread
        let groups = Arc::new(AtomicU64::new(store.op_group_next().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "op group counter unreadable, starting at 1");
            1
        })));
        let (store, writer) = StoreHandle::spawn(store);
        let emit: Arc<dyn Fn(Event) + Send + Sync> = Arc::new(on_event);
        let stopped: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)> = Arc::default();
        let flag = stopped.clone();
        std::thread::Builder::new()
            .name("rune-mail-core".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("tokio runtime");
                let keep = emit.clone();
                rt.block_on(async {
                    let search_task = AbortOnDrop(tokio::spawn(search::run(
                        search_rx,
                        gmail.clone(),
                        store.clone(),
                        emit.clone(),
                    )));
                    run(cmd_rx, cmd_weak, gmail, store, opts, emit).await;
                    drop(search_task);
                });
                // drop tasks (and their store handles) before joining the writer
                drop(rt);
                let _ = writer.join();
                {
                    let (lock, cv) = &*flag;
                    *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
                    cv.notify_all();
                }
                keep(Event::Stopped);
            })
            .expect("spawn core thread");
        CoreHandle {
            tx: cmd_tx,
            stopped,
            groups,
            delay: Arc::new(AtomicU64::new(10_000)),
            remote_search: search_tx,
        }
    }
}

struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Runs `fut` as its own task so a panic becomes an `Error::Internal`
/// instead of a task that never reports back.
async fn supervised<T: Send + 'static>(
    fut: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    let mut inner = AbortOnDrop(tokio::spawn(fut));
    match (&mut inner.0).await {
        Ok(r) => r,
        Err(e) => Err(Error::Internal(format!("task failed: {e}"))),
    }
}

enum Done {
    Meta(Result<SyncReport>),
    Bodies(Result<BodyPass>),
    BodyNow,
}

const MAX_BODY_NOW: usize = 4;
const MAX_BODY_QUEUE: usize = 16;

async fn run(
    mut cmds: UnboundedReceiver<Command>,
    cmd_tx: WeakUnboundedSender<Command>,
    gmail: GmailClient,
    store: StoreHandle,
    opts: SyncOptions,
    emit: Arc<dyn Fn(Event) + Send + Sync>,
) {
    let (done_tx, mut done_rx) = unbounded_channel::<Done>();
    // op queue: a previous session may have died with a request in flight;
    // those flights simply re-run, the sends are idempotent
    let ops_wake = Arc::new(Notify::new());
    let ops_last = Arc::new(Mutex::new(None::<usize>));
    // AuthRequired is a transition into the dead-token state, not a repeat
    // notification: a successful sync pass or send clears it.
    let auth_dead = Arc::new(std::sync::atomic::AtomicBool::new(false));
    match store
        .with(|s| s.clear_pending_inflight().and_then(|_| s.pending_count()))
        .await
    {
        Ok(n) if n > 0 => emit_ops_count(&*emit, &ops_last, n),
        Ok(_) => *ops_last.lock().unwrap_or_else(|e| e.into_inner()) = Some(0),
        Err(e) => tracing::warn!(error = %e, "op queue unreadable at startup"),
    }
    let draft_wake = Arc::new(Notify::new());
    let draft_task = tokio::spawn(drafts::run_sender(
        cmd_tx,
        gmail.clone(),
        store.clone(),
        emit.clone(),
        draft_wake.clone(),
        auth_dead.clone(),
    ));
    let ops_task = tokio::spawn(send_pending_ops(
        gmail.clone(),
        store.clone(),
        emit.clone(),
        ops_wake.clone(),
        ops_last.clone(),
        auth_dead.clone(),
    ));
    let arrivals_since = now_ms();
    let mut tick = tokio::time::interval(opts.poll_interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.reset();
    let mut focused = false;
    let mut meta: Option<JoinHandle<()>> = None;
    let mut bodies: Option<JoinHandle<()>> = None;
    let mut rerun = false;
    let mut failures = 0u32;
    let mut retry_at = tokio::time::Instant::now();
    // mail arrived while a body pass ran: run one more pass afterwards
    let mut bodies_again = false;
    // result of the last metadata pass, so a finishing body pass does not
    // overwrite a failure with Idle
    let mut meta_failure: Option<SyncState> = None;
    let mut now_active = 0usize;
    let mut now_queue: Vec<String> = Vec::new(); // newest last

    macro_rules! start_meta {
        () => {{
            tick.reset();
            let (gmail, store, opts, emit, done_tx) = (
                gmail.clone(),
                store.clone(),
                opts.clone(),
                emit.clone(),
                done_tx.clone(),
            );
            meta = Some(tokio::spawn(async move {
                let r = {
                    let (g, s, o, e) = (gmail, store, opts, emit);
                    supervised(async move { sync_metadata(&g, &s, &o, &*e, arrivals_since).await })
                        .await
                };
                let _ = done_tx.send(Done::Meta(r));
            }));
        }};
    }
    macro_rules! start_bodies {
        () => {{
            let (gmail, store, opts, emit, done_tx) = (
                gmail.clone(),
                store.clone(),
                opts.clone(),
                emit.clone(),
                done_tx.clone(),
            );
            bodies = Some(tokio::spawn(async move {
                let r = supervised(async move {
                    fetch_bodies_pass(
                        &gmail,
                        &store,
                        opts.concurrency,
                        now_secs(),
                        &*emit,
                        crate::mime::parse_raw,
                    )
                    .await
                })
                .await;
                let _ = done_tx.send(Done::Bodies(r));
            }));
        }};
    }
    macro_rules! drain_now {
        () => {
            while now_active < MAX_BODY_NOW {
                let Some(id) = now_queue.pop() else { break };
                now_active += 1;
                let (gmail, store, emit, done_tx) =
                    (gmail.clone(), store.clone(), emit.clone(), done_tx.clone());
                tokio::spawn(async move {
                    let r = {
                        let (g, s, i) = (gmail, store, id.clone());
                        supervised(async move { fetch_body_now(&g, &s, &i).await }).await
                    };
                    match r {
                        Ok(()) => emit(Event::BodyReady(id)),
                        Err(e) => {
                            tracing::warn!(message = %id, error = %e, "fetch_body_now failed");
                            if matches!(e, Error::Auth(_)) {
                                emit(Event::AuthRequired);
                            }
                            let offline = matches!(&e, Error::Http(h) if h.is_connect());
                            emit(Event::BodyFailed { id, offline });
                        }
                    }
                    let _ = done_tx.send(Done::BodyNow);
                });
            }
        };
    }

    loop {
        tokio::select! {
            cmd = cmds.recv() => match cmd {
                None | Some(Command::Shutdown) => break,
                Some(Command::ClaimDraft { requested_at, reply }) => {
                    // Cancellation and due claims share this FIFO even when
                    // a previous write keeps the core busy past the deadline.
                    let result = store.with(move |s| s.claim_draft_work(requested_at)).await;
                    let _ = reply.send(result);
                }
                Some(Command::Draft(edit)) => {
                    let sending = match &edit {
                        Edit::Save(_, Some((id, _))) => Some(*id),
                        _ => None,
                    };
                    match store.with(move |s| s.edit(edit, now_ms())).await {
                        Ok(event) => {
                            emit(Event::DraftsChanged);
                            if let Some(event) = event {
                                emit(event);
                            }
                            draft_wake.notify_one();
                        }
                        Err(e) => match sending {
                            Some(id) => emit(Event::SendFailed { id, reason: e.to_string() }),
                            None => emit(Event::SyncState(SyncState::Error(e.to_string()))),
                        }
                    }
                }
                Some(Command::SyncNow) => {
                    if meta.is_some() {
                        rerun = true;
                    } else {
                        start_meta!();
                    }
                }
                Some(Command::SetFocused(f)) => {
                    let gained = f && !focused;
                    focused = f;
                    if gained && meta.is_none()
                        && tokio::time::Instant::now() >= retry_at
                    {
                        start_meta!();
                    }
                }
                Some(Command::FetchBodyNow(id)) => {
                    now_queue.retain(|q| *q != id);
                    now_queue.push(id);
                    if now_queue.len() > MAX_BODY_QUEUE {
                        let old = now_queue.remove(0);
                        emit(Event::BodyFailed { id: old, offline: false });
                    }
                    drain_now!();
                }
                Some(Command::Apply { group, ops }) => {
                    match store.with(move |s| s.apply_ops(group, &ops)).await {
                        Ok(r) => {
                            for refused in &r.refusals {
                                emit(Event::OpFailed {
                                    group: GroupId(group),
                                    thread: refused.thread.clone(),
                                    reason: refused.reason.clone(),
                                });
                            }
                            if !r.touched.is_empty() {
                                emit(Event::ThreadsChanged {
                                    ids: r.touched,
                                    full_reload: false,
                                });
                            }
                            emit_ops_count(&*emit, &ops_last, r.pending);
                            ops_wake.notify_one();
                        }
                        Err(e) => tracing::warn!(error = %e, "apply_ops failed"),
                    }
                }
                Some(Command::Undo { group, undo_group }) => {
                    match store.with(move |s| s.undo_ops(group, undo_group)).await {
                        Ok(r) => {
                            // the answer first: the app's toast follows it
                            emit(Event::Undone {
                                group: GroupId(group),
                                ok: r.ok,
                            });
                            if !r.touched.is_empty() {
                                emit(Event::ThreadsChanged {
                                    ids: r.touched,
                                    full_reload: false,
                                });
                            }
                            emit_ops_count(&*emit, &ops_last, r.pending);
                            ops_wake.notify_one();
                        }
                        Err(e) => tracing::warn!(error = %e, "undo_ops failed"),
                    }
                }
            },
            Some(done) = done_rx.recv() => {
                match done {
                    Done::BodyNow => {
                        now_active -= 1;
                        drain_now!();
                    }
                    Done::Meta(res) => {
                        meta = None;
                        let ok = res.is_ok();
                        match res {
                            Ok(_) => {
                                meta_failure = None;
                                failures = 0;
                                retry_at = tokio::time::Instant::now();
                                // a successful pass means the token works again
                                auth_dead.store(false, Ordering::Relaxed);
                                if bodies.is_none() {
                                    start_bodies!()
                                } else {
                                    bodies_again = true;
                                    emit(Event::SyncState(SyncState::Syncing { phase: Phase::Bodies }));
                                }
                            }
                            Err(e) => {
                                let delay = opts.poll_interval.saturating_mul(1 << failures.min(3));
                                failures = failures.saturating_add(1);
                                retry_at = tokio::time::Instant::now() + delay;
                                tick.reset_at(retry_at);
                                meta_failure = Some(emit_failure(&*emit, e));
                            }
                        }
                        // rebases during the pass may have confirmed pending
                        // ops (their rows left the table)
                        if let Ok(n) = store.with(|s| s.pending_count()).await {
                            emit_ops_count(&*emit, &ops_last, n);
                        }
                        if std::mem::take(&mut rerun) && ok {
                            start_meta!();
                        } else if ok && bodies.is_none() {
                            emit(Event::SyncState(SyncState::Idle));
                        }
                    }
                    Done::Bodies(res) => {
                        bodies = None;
                        match res {
                            Ok(p) if p.offline => emit(Event::SyncState(SyncState::Offline)),
                            Ok(_) if std::mem::take(&mut bodies_again) => start_bodies!(),
                            Ok(_) => {
                                if meta.is_none() {
                                    // keep reporting a metadata failure
                                    let state = meta_failure.clone().unwrap_or(SyncState::Idle);
                                    emit(Event::SyncState(state));
                                }
                            }
                            Err(e) => {
                                bodies_again = false;
                                emit_failure(&*emit, e);
                            }
                        }
                    }
                }
            }
            _ = tick.tick() => {
                if meta.is_none() {
                    start_meta!();
                }
            }
        }
    }
    for t in [meta, bodies].into_iter().flatten() {
        t.abort();
    }
    draft_task.abort();
    ops_task.abort();
}

/// Emits `OpsPending` when the queue length changed. The first sighting of
/// an empty queue is silent: 0 is the app's baseline.
fn emit_ops_count(emit: Emit<'_>, last: &Mutex<Option<usize>>, n: usize) {
    let mut l = last.lock().unwrap_or_else(|e| e.into_inner());
    if *l != Some(n) {
        let first = l.is_none();
        *l = Some(n);
        if !(first && n == 0) {
            emit(Event::OpsPending(n));
        }
    }
}

/// The sender's own backoff between attempts, per row. The Gmail client
/// already spends its per-call retry budget (backoff and `Retry-After`)
/// inside one call, so this only paces the queue, capped at ~32 s.
fn op_backoff(attempt: u32) -> Duration {
    Duration::from_millis(500u64.saturating_mul(1 << attempt.min(6)))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Network errors, quota errors and internal hiccups are retryable, up to
/// [`MAX_SEND_ATTEMPTS`]; other 4xx are permanent (401 never reaches this:
/// the client refreshes the token and turns a persistent 401 into
/// `Error::Auth`). A 404 is moot, not a failure.
fn op_retryable(e: &Error) -> bool {
    match e {
        Error::Http(_) | Error::Internal(_) | Error::Closed => true,
        Error::Api { status, body } => {
            *status == 429
                || *status >= 500
                || (*status == 403 && body.to_ascii_lowercase().contains("ratelimitexceeded"))
        }
        _ => false,
    }
}

/// After this many requeued attempts the op fails permanently (revert +
/// `OpFailed`), so a thread that never succeeds cannot retry forever.
const MAX_SEND_ATTEMPTS: u32 = 10;

/// Pushes `pending_ops` to Gmail: in order per thread (the head row), but
/// scheduled across threads — the earliest due head row of any thread — so
/// one thread's backoff never blocks another's. Network errors and 429/5xx
/// requeue with backoff; a 404 is moot (drop, re-read hint, no notice); a
/// 2xx whose body fails to decode still happened and is confirmed blind;
/// other 4xx are permanent: revert from the recorded base + `OpFailed`.
/// Confirmed rows are never re-sent and leave the table when a sync pass
/// covers their confirmation's history id.
async fn send_pending_ops(
    gmail: GmailClient,
    store: StoreHandle,
    emit: Arc<dyn Fn(Event) + Send + Sync>,
    wake: Arc<Notify>,
    last: Arc<Mutex<Option<usize>>>,
    auth_dead: Arc<std::sync::atomic::AtomicBool>,
) {
    loop {
        let now = now_ms();
        let next = match store.with(move |s| s.next_pending_op(now)).await {
            Ok(o) => o,
            Err(e) => {
                tracing::warn!(error = %e, "op queue unreadable");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        let Some(op) = next else {
            // nothing due: sleep until the earliest retry, or until a new
            // apply/undo wakes us (a prompt send even mid-backoff)
            let due = store.with(|s| s.next_due_ms()).await.ok().flatten();
            let sleep = due.map_or(Duration::from_secs(30), |at| {
                Duration::from_millis((at - now_ms()).max(1) as u64)
            });
            tokio::select! {
                _ = wake.notified() => {}
                _ = tokio::time::sleep(sleep) => {}
            }
            continue;
        };
        // marking before the await is what makes undo see in-flight ops as
        // sent (they might have landed on the server already)
        let op_id = op.id;
        let thread = op.thread.clone();
        let thread_scope = op.kind.thread_scope();
        let attempts = op.attempts;
        let marked = store
            .with(move |s| s.mark_pending_sent(op_id))
            .await
            .unwrap_or(false);
        if !marked {
            continue; // undone or mooted between picking it up and marking
        }
        let g = gmail.clone();
        let send = supervised(async move { crate::ops::send_op(&g, &op).await }).await;
        // supervised flattens: a panicking step surfaces as Error::Internal,
        // which `op_retryable` treats like any transient failure
        match send {
            Ok(ok) => {
                // the change happened whether or not the response parsed
                let (labels, history) = (ok.labels, ok.history_id);
                let t_confirm = thread.clone();
                let r = store
                    .with(move |s| {
                        s.confirm_op(op_id, &t_confirm, thread_scope, &labels, history.as_deref())
                    })
                    .await;
                match r {
                    Ok(rep) => {
                        auth_dead.store(false, Ordering::Relaxed);
                        if rep.changed {
                            emit(Event::ThreadsChanged {
                                ids: vec![thread],
                                full_reload: false,
                            });
                        }
                        emit_ops_count(&*emit, &last, rep.pending);
                    }
                    Err(e) => tracing::warn!(error = %e, "op confirm job failed"),
                }
            }
            Err(Error::Auth(_)) => {
                tracing::warn!("op send auth failure");
                // one notification per transition into the dead-token state
                if !auth_dead.swap(true, Ordering::Relaxed) {
                    emit(Event::AuthRequired);
                }
                let id = op_id;
                let _ = store
                    .with(move |s| s.requeue_op(id, now_ms() + 30_000))
                    .await;
                // no sleep: the row's next_attempt_at paces it, other
                // threads stay free
            }
            Err(e) if matches!(&e, Error::Api { status: 404, .. }) => {
                // the thread is gone on Gmail: moot, no failure notice
                match store.with(move |s| s.moot_op(op_id)).await {
                    Ok(Some(m)) => {
                        emit(Event::ThreadsChanged {
                            ids: vec![m.thread],
                            full_reload: false,
                        });
                        emit_ops_count(&*emit, &last, m.pending);
                    }
                    Ok(None) => {} // undone while the request was in flight
                    Err(e2) => tracing::warn!(error = %e2, "op moot job failed"),
                }
            }
            Err(e) if matches!(&e, Error::Http(h) if h.is_decode()) => {
                // The request succeeded; only the response body failed to
                // parse (batchModify answers empty, and the odd response can
                // be junk). The change happened: confirm blind — no labels,
                // no history id, so the next pass adopts and drops the row.
                let t_confirm = thread.clone();
                let r = store
                    .with(move |s| s.confirm_op(op_id, &t_confirm, false, &[], None))
                    .await;
                if let Err(e2) = r {
                    tracing::warn!(error = %e2, "op blind confirm job failed");
                }
            }
            Err(e) if op_retryable(&e) => {
                let id = op_id;
                let backoff = op_backoff(attempts);
                let requeued = store
                    .with(move |s| s.requeue_op(id, now_ms() + backoff.as_millis() as i64))
                    .await;
                match requeued {
                    Ok(attempts) if attempts >= MAX_SEND_ATTEMPTS => {
                        let reason = format!("gave up after {attempts} attempts: {e}");
                        tracing::warn!(error = %e, thread = %thread, "{reason}");
                        fail_op_permanently(&store, &emit, &last, op_id, &thread, &reason).await;
                    }
                    Ok(_) => {
                        tracing::warn!(error = %e, thread = %thread, "op send failed, retrying");
                        // no sleep here: the row is due at next_attempt_at,
                        // and the queue's other threads are free right now
                    }
                    Err(e2) => tracing::warn!(error = %e2, "op requeue job failed"),
                }
            }
            Err(e) => {
                let reason = e.to_string();
                fail_op_permanently(&store, &emit, &last, op_id, &thread, &reason).await;
            }
        }
    }
}

/// The permanent-failure path: revert from the recorded base, then
/// `ThreadsChanged` + `OpFailed` + the new queue length.
async fn fail_op_permanently(
    store: &StoreHandle,
    emit: &Arc<dyn Fn(Event) + Send + Sync>,
    last: &Arc<Mutex<Option<usize>>>,
    op_id: i64,
    thread: &str,
    reason: &str,
) {
    let thread = thread.to_string();
    match store.with(move |s| s.fail_op(op_id, &thread)).await {
        Ok(Some(f)) => {
            emit(Event::ThreadsChanged {
                ids: vec![f.thread.clone()],
                full_reload: false,
            });
            emit(Event::OpFailed {
                group: GroupId(f.group),
                thread: f.thread,
                reason: reason.to_string(),
            });
            emit_ops_count(&*emit.clone(), last, f.pending);
        }
        Ok(None) => {} // undone while the request was in flight
        Err(e2) => tracing::warn!(error = %e2, "op fail job failed"),
    }
}

/// Emits the matching events and returns the resulting state.
fn emit_failure(emit: Emit<'_>, e: Error) -> SyncState {
    let state = match e {
        Error::Auth(m) => {
            emit(Event::AuthRequired);
            SyncState::Error(m)
        }
        Error::Http(h) if h.is_connect() || h.is_timeout() => SyncState::Offline,
        e => SyncState::Error(e.to_string()),
    };
    emit(Event::SyncState(state.clone()));
    state
}
