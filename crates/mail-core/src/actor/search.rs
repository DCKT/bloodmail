use std::collections::HashSet;
use std::sync::Arc;

use futures::{StreamExt, stream};
use tokio::sync::watch;
use tracing::instrument::WithSubscriber;

use super::{Event, StoreHandle};
use crate::error::{Error, Result};
use crate::gmail::GmailClient;
use crate::sync::thread_parts;

const MAX_HITS: usize = 50;
const MAX_PAGES: usize = 4;
const FETCH_CONCURRENCY: usize = 3;

#[derive(Clone)]
pub(super) struct Request {
    pub generation: u64,
    pub query: String,
}

pub(super) async fn run(
    mut requests: watch::Receiver<Option<Request>>,
    gmail: GmailClient,
    store: StoreHandle,
    emit: Arc<dyn Fn(Event) + Send + Sync>,
) {
    while requests.changed().await.is_ok() {
        loop {
            let Some(request) = requests.borrow_and_update().clone() else {
                break;
            };
            let current = requests.clone();
            let mut ids = Vec::new();
            let result = tokio::select! {
                biased;
                changed = requests.changed() => {
                    if changed.is_err() { return; }
                    continue;
                }
                result = search(&gmail, &store, emit.clone(), &current, &request.query, &mut ids) => result,
            };
            if matches!(current.has_changed(), Ok(false)) {
                emit(Event::RemoteSearchFinished {
                    generation: request.generation,
                    ids,
                    failed: result.is_err(),
                });
            }
            break;
        }
    }
}

async fn search(
    gmail: &GmailClient,
    store: &StoreHandle,
    emit: Arc<dyn Fn(Event) + Send + Sync>,
    current: &watch::Receiver<Option<Request>>,
    query: &str,
    ids: &mut Vec<String>,
) -> Result<()> {
    if query.trim().is_empty() {
        return Ok(());
    }
    let epoch = store.with(|s| Ok(s.import_epoch)).await?;
    let mut seen_ids = HashSet::new();
    let mut seen_tokens = HashSet::new();
    let mut page_token = None;
    let mut failed = None;
    for _ in 0..MAX_PAGES {
        // HTTP tracing can include the request URI. Errors from this call
        // stay in this task since both URLs and error bodies can echo `q`.
        let page = gmail
            .list_threads(&[], Some(query), MAX_HITS as u32, page_token.as_deref())
            .with_subscriber(tracing::subscriber::NoSubscriber::default())
            .await?;
        let remaining = MAX_HITS - seen_ids.len();
        let mut hits = stream::iter(page.threads.into_iter().map(|thread| thread.id))
            .filter(|id| std::future::ready(seen_ids.insert(id.clone())))
            .take(remaining)
            .map(|id| {
                let emit = emit.clone();
                async move {
                    let found = cache_thread(gmail, store, emit, current, epoch, &id).await?;
                    Ok(found.then_some(id))
                }
            })
            .buffered(FETCH_CONCURRENCY);
        while let Some(hit) = hits.next().await {
            match hit {
                Ok(Some(id)) => ids.push(id),
                Ok(None) => {}
                Err(error) => failed = Some(error),
            }
        }
        drop(hits);
        if seen_ids.len() == MAX_HITS {
            break;
        }
        match page.next_page_token {
            Some(token) if seen_tokens.insert(token.clone()) => page_token = Some(token),
            Some(_) => return Err(Error::Internal("repeated search page token".into())),
            None => break,
        }
    }
    failed.map_or(Ok(()), Err)
}

async fn cache_thread(
    gmail: &GmailClient,
    store: &StoreHandle,
    emit: Arc<dyn Fn(Event) + Send + Sync>,
    current: &watch::Receiver<Option<Request>>,
    epoch: u64,
    id: &str,
) -> Result<bool> {
    let key = id.to_owned();
    let (cached, unchanged) = store
        .with(move |s| Ok((s.thread_summary(&key)?.is_some(), s.import_epoch == epoch)))
        .await?;
    if cached {
        return Ok(true);
    }
    if !unchanged {
        return Err(Error::Internal("mail changed during search import".into()));
    }
    let thread = match gmail.get_thread_metadata(id).await {
        Ok(thread) => thread,
        Err(Error::Api { status: 404, .. }) => return Ok(false),
        Err(error) => return Err(error),
    };
    let (key, history, messages) = thread_parts(&thread);
    let mut ids = HashSet::new();
    if key.is_empty()
        || key != id
        || messages.is_empty()
        || messages.iter().any(|message| {
            message.id.is_empty() || message.thread_id != key || !ids.insert(&message.id)
        })
    {
        return Err(Error::Internal("invalid search thread metadata".into()));
    }
    let current = current.clone();
    store
        .with(move |s| {
            if s.thread_summary(&key)?.is_some() {
                return Ok(true);
            }
            if !matches!(current.has_changed(), Ok(false)) {
                return Ok(false);
            }
            if s.import_epoch != epoch {
                return Err(Error::Internal("mail changed during search import".into()));
            }
            for message in &messages {
                if s.thread_of_message(&message.id)?.is_some() {
                    return Err(Error::Internal(
                        "search message already belongs to cached mail".into(),
                    ));
                }
            }
            s.upsert_thread(&key, history.as_deref(), &messages)?;
            emit(Event::ThreadsChanged {
                ids: vec![key],
                full_reload: false,
            });
            Ok(true)
        })
        .await
}
