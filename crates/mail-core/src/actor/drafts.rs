use super::*;
use crate::{
    Mailbox,
    store::drafts::{Outcome, Work},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use std::sync::atomic::AtomicBool;

async fn execute(gmail: GmailClient, w: Arc<Work>) -> Result<Outcome> {
    let remote = w.remote.as_deref();
    if w.delete {
        if let Some(id) = remote {
            gmail.discard(id).await?
        }
        return Ok(Outcome::Deleted);
    }
    let from = match &w.account {
        Some(a) => a.clone(),
        None => gmail.get_profile().await?.email_address,
    };
    let d = &w.draft;
    let (id, at) = w
        .send
        .unwrap_or_else(|| (SendId(rand::random()), d.updated_at));
    let raw = d.render(&Mailbox::from(from.as_str()), id.0, at)?;
    let mut message = json!({"raw":URL_SAFE_NO_PAD.encode(raw)});
    if let Some(thread) = &d.thread_id {
        message["threadId"] = json!(thread)
    }
    if w.send.is_some() {
        if d.to.is_empty() && d.cc.is_empty() && d.bcc.is_empty() {
            return Err(Error::Decode("missing recipient".into()));
        }
        return Ok(gmail
            .deliver(remote, message)
            .await?
            .map_or(Outcome::Uncertain, Outcome::Delivered));
    }
    match gmail.upload(remote, message).await {
        Err(Error::Api { status: 404, .. }) if remote.is_some() => Ok(Outcome::Missing),
        result => Ok(result?.map_or(Outcome::Uncertain, |d| {
            Outcome::Uploaded(d.id, d.message.id)
        })),
    }
}

async fn settle_attempt(
    gmail: &GmailClient,
    store: &StoreHandle,
    emit: Emit<'_>,
    draft_id: String,
    send_id: Option<SendId>,
) -> Result<()> {
    let delivered = match send_id {
        Some(id) => gmail.find_sent(id).await.ok().flatten(),
        None => None,
    };
    if let Some(event) = store
        .with(move |s| s.settle_attempt(&draft_id, delivered))
        .await?
    {
        if matches!(event, Event::SendFailed { .. }) {
            emit(Event::DraftsChanged);
        }
        emit(event);
    }
    Ok(())
}

async fn recover_attempts(gmail: &GmailClient, store: &StoreHandle, emit: Emit<'_>) -> Result<()> {
    for (draft, send) in store.with(|s| s.interrupted_drafts()).await? {
        settle_attempt(gmail, store, emit, draft, send).await?;
    }
    Ok(())
}

pub(super) async fn run_sender(
    cmd_tx: WeakUnboundedSender<Command>,
    gmail: GmailClient,
    store: StoreHandle,
    emit: Arc<dyn Fn(Event) + Send + Sync>,
    wake: Arc<Notify>,
    dead: Arc<AtomicBool>,
) {
    if let Err(e) = recover_attempts(&gmail, &store, &*emit).await {
        emit(Event::SyncState(SyncState::Error(e.to_string())));
        return;
    }
    loop {
        let wait = match store.with(|s| s.draft_due()).await {
            Ok(Some(at)) => at.saturating_sub(now_ms()).clamp(0, 30_000),
            Ok(None) => 30_000,
            Err(e) => {
                tracing::warn!(error=%e,"draft queue unavailable");
                1000
            }
        };
        if wait > 0 {
            tokio::select! {_=wake.notified()=>{},_=tokio::time::sleep(Duration::from_millis(wait as u64))=>{}}
            continue;
        }
        // Serialize draft network operations with listing, never with local edits.
        let _guard = store.draft_lock.lock().await;
        let (reply, result) = tokio::sync::oneshot::channel();
        let Some(tx) = cmd_tx.upgrade() else { return };
        if tx
            .send(Command::ClaimDraft {
                requested_at: now_ms(),
                reply,
            })
            .is_err()
        {
            return;
        }
        drop(tx);
        let Ok(result) = result.await else { return };
        let w = match result {
            Ok(Some(w)) => Arc::new(w),
            Ok(None) => continue,
            Err(e) => {
                tracing::warn!(error=%e,"draft unreadable");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        let outcome = match supervised(execute(gmail.clone(), w.clone())).await {
            Ok(o) => {
                dead.store(false, Ordering::Relaxed);
                o
            }
            Err(Error::Auth(_)) => {
                if !dead.swap(true, Ordering::Relaxed) {
                    emit(Event::AuthRequired)
                }
                Outcome::Retry(now_ms() + 30_000)
            }
            Err(Error::Internal(_)) if w.attempt().is_some() => Outcome::Uncertain,
            Err(e) if op_retryable(&e) && w.attempts + 1 < MAX_SEND_ATTEMPTS => {
                Outcome::Retry(now_ms() + op_backoff(w.attempts).as_millis() as i64)
            }
            Err(e) => Outcome::Failed(e.to_string()),
        };
        if matches!(outcome, Outcome::Uncertain) {
            if let Err(e) = settle_attempt(
                &gmail,
                &store,
                &*emit,
                w.draft.id.clone(),
                w.send.map(|(id, _)| id),
            )
            .await
            {
                emit(Event::SyncState(SyncState::Error(e.to_string())));
                return;
            }
            continue;
        }
        match store
            .with(move |s| s.finish_draft(Arc::into_inner(w).unwrap(), outcome, now_ms()))
            .await
        {
            Ok(Some(e)) => {
                if matches!(e, Event::SendFailed { .. }) {
                    emit(Event::DraftsChanged)
                }
                emit(e)
            }
            Ok(None) => {}
            Err(e) => {
                emit(Event::SyncState(SyncState::Error(e.to_string())));
                return;
            }
        }
    }
}
