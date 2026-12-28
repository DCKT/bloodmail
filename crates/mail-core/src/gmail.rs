//! Typed Gmail REST client.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::auth::TokenProvider;
use crate::error::{Error, Result};

pub const DEFAULT_BASE_URL: &str = "https://gmail.googleapis.com/gmail/v1";
const METADATA_HEADERS: [&str; 5] = ["From", "To", "Cc", "Subject", "Date"];

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub email_address: String,
    pub history_id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Label {
    pub id: String,
    pub name: String,
    #[serde(default, rename = "type")]
    pub kind: String,
}

#[derive(Debug, Deserialize)]
struct LabelList {
    #[serde(default)]
    labels: Vec<Label>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadRef {
    pub id: String,
    #[serde(default)]
    pub history_id: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadPage {
    #[serde(default)]
    pub threads: Vec<ThreadRef>,
    pub next_page_token: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Header {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Payload {
    #[serde(default)]
    pub headers: Vec<Header>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageMeta {
    pub id: String,
    pub thread_id: String,
    #[serde(default)]
    pub label_ids: Vec<String>,
    #[serde(default)]
    pub snippet: String,
    /// Epoch milliseconds, as a string.
    #[serde(default)]
    pub internal_date: Option<String>,
    #[serde(default)]
    pub payload: Payload,
}

impl MessageMeta {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.payload
            .headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    #[serde(default)]
    pub history_id: Option<String>,
    #[serde(default)]
    pub messages: Vec<MessageMeta>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawMessage {
    raw: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryMessageRef {
    pub id: String,
    pub thread_id: String,
    #[serde(default)]
    pub label_ids: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MessageEvent {
    pub message: HistoryMessageRef,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelEvent {
    pub message: HistoryMessageRef,
    #[serde(default)]
    pub label_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryRecord {
    #[serde(default)]
    pub messages_added: Vec<MessageEvent>,
    #[serde(default)]
    pub messages_deleted: Vec<MessageEvent>,
    #[serde(default)]
    pub labels_added: Vec<LabelEvent>,
    #[serde(default)]
    pub labels_removed: Vec<LabelEvent>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryPage {
    #[serde(default)]
    pub history: Vec<HistoryRecord>,
    pub next_page_token: Option<String>,
    pub history_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HistoryBatch {
    pub records: Vec<HistoryRecord>,
    /// `historyId` of the first page. Later pages may report a newer id, but
    /// saving the earliest only replays a few events, which is idempotent.
    pub history_id: Option<String>,
}

/// Quota units per second the per-user limit allows: 6,000 per minute
/// (developers.google.com/gmail/api/reference/quota), taken at face value
/// with no headroom subtraction.
const QUOTA_UNITS_PER_SEC: f64 = 100.0;
const MAX_RETRY_AFTER: Duration = Duration::from_secs(120);

#[derive(Debug, Clone)]
pub struct RetryPolicy {
    pub base_delay: Duration,
    pub max_delay: Duration,
    /// Keep retrying until at least this much time was spent backing off.
    pub min_total_backoff: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(30),
            min_total_backoff: Duration::from_secs(60),
        }
    }
}

impl RetryPolicy {
    /// Bodies are many and individually unimportant: give up sooner.
    pub fn body_default() -> Self {
        Self {
            base_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(5),
            min_total_backoff: Duration::from_secs(8),
        }
    }

    fn delay(&self, attempt: u32) -> Duration {
        let exp = self
            .base_delay
            .saturating_mul(1u32 << attempt.min(16))
            .min(self.max_delay);
        // jitter in [0.5, 1.0) so concurrent callers do not retry in lockstep
        exp.mul_f64(0.5 + rand::random::<f64>() * 0.5)
    }
}

/// Token bucket over Gmail quota units, shared by every request of a client.
/// `pause` is the global backoff: all workers wait, not just the one that
/// was throttled.
struct Limiter {
    rate: f64,
    state: std::sync::Mutex<LimiterState>,
}

struct LimiterState {
    tokens: f64,
    last: Instant,
    paused_until: Option<Instant>,
}

impl Limiter {
    fn new(rate: f64) -> Self {
        Self {
            rate,
            state: std::sync::Mutex::new(LimiterState {
                tokens: rate,
                last: Instant::now(),
                paused_until: None,
            }),
        }
    }

    async fn acquire(&self, cost: f64) {
        loop {
            let wait = {
                let mut st = self.state.lock().unwrap();
                let now = Instant::now();
                match st.paused_until {
                    Some(until) if until > now => Some(until - now),
                    _ => {
                        st.paused_until = None;
                        let elapsed = now.duration_since(st.last).as_secs_f64();
                        // Even a test bucket slower than one send per second must
                        // eventually be able to pay the whole request cost.
                        st.tokens = (st.tokens + elapsed * self.rate).min(self.rate.max(cost));
                        st.last = now;
                        if st.tokens >= cost {
                            st.tokens -= cost;
                            None
                        } else {
                            Some(Duration::from_secs_f64((cost - st.tokens) / self.rate))
                        }
                    }
                }
            };
            match wait {
                Some(d) => tokio::time::sleep(d).await,
                None => return,
            }
        }
    }

    fn pause(&self, d: Duration) {
        let until = Instant::now() + d;
        let mut st = self.state.lock().unwrap();
        st.paused_until = Some(st.paused_until.map_or(until, |p| p.max(until)));
    }
}

// Quota units per method, from the official Gmail quota table
// (developers.google.com/gmail/api/reference/quota, read 2026-12).
const COST_PROFILE: f64 = 1.0;
const COST_LABELS: f64 = 1.0;
const COST_THREADS_LIST: f64 = 10.0;
/// format=metadata.
const COST_THREADS_GET: f64 = 40.0;
/// format=raw (three times the metadata cost).
const COST_MESSAGES_GET: f64 = 60.0;
const COST_HISTORY: f64 = 2.0;
/// threads.modify.
const COST_MODIFY: f64 = 10.0;
/// threads.trash.
const COST_TRASH: f64 = 20.0;
/// threads.untrash.
const COST_UNTRASH: f64 = 10.0;
/// messages.modify.
const COST_MESSAGE_MODIFY: f64 = 5.0;
/// messages.batchModify.
const COST_BATCH_MODIFY: f64 = 50.0;

/// The rate limiter lives in the client and is shared by its clones: the app
/// must create one `GmailClient` and reuse it everywhere.
#[derive(Clone)]
pub struct GmailClient {
    http: reqwest::Client,
    base: String,
    tokens: Arc<dyn TokenProvider>,
    retry: RetryPolicy,
    body_retry: RetryPolicy,
    limiter: Arc<Limiter>,
}

fn build_http(read_timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(read_timeout)
        // a pooled HTTP/2 connection can die silently after sleep or a Wi-Fi
        // switch; probe it instead of waiting for a read timeout
        .http2_keep_alive_interval(Duration::from_secs(15))
        .http2_keep_alive_timeout(Duration::from_secs(10))
        .http2_keep_alive_while_idle(true)
        .tcp_keepalive(Duration::from_secs(60))
        .build()
        .expect("reqwest client")
}

/// `Retry-After` is either delta-seconds or an HTTP date.
fn retry_after(resp: &reqwest::Response) -> Option<Duration> {
    let v = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    let d = match v.parse::<u64>() {
        Ok(secs) => Duration::from_secs(secs),
        Err(_) => {
            let at = chrono::DateTime::parse_from_rfc2822(v).ok()?;
            (at.with_timezone(&chrono::Utc) - chrono::Utc::now())
                .to_std()
                .unwrap_or_default()
        }
    };
    Some(d.min(MAX_RETRY_AFTER))
}

impl GmailClient {
    pub fn new(tokens: Arc<dyn TokenProvider>) -> Self {
        Self::with_base_url(tokens, DEFAULT_BASE_URL)
    }

    pub fn with_base_url(tokens: Arc<dyn TokenProvider>, base: impl Into<String>) -> Self {
        Self {
            http: build_http(Duration::from_secs(60)),
            base: base.into().trim_end_matches('/').to_string(),
            tokens,
            retry: RetryPolicy::default(),
            body_retry: RetryPolicy::body_default(),
            limiter: Arc::new(Limiter::new(QUOTA_UNITS_PER_SEC)),
        }
    }

    /// Sets the retry policy for metadata calls and, to keep tests simple,
    /// for body fetches too (see [`GmailClient::with_body_retry`]).
    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.body_retry = retry.clone();
        self.retry = retry;
        self
    }

    /// Idle timeout per read (not per request), so a large message on a slow
    /// link can finish as long as bytes keep arriving.
    pub fn with_read_timeout(mut self, d: Duration) -> Self {
        self.http = build_http(d);
        self
    }

    pub fn with_body_retry(mut self, retry: RetryPolicy) -> Self {
        self.body_retry = retry;
        self
    }

    /// Replaces the shared token-bucket rate (quota units per second).
    /// Tests use it to make pacing observable; production keeps the Gmail
    /// default set in [`GmailClient::new`].
    pub fn with_limiter_rate(mut self, rate: f64) -> Self {
        self.limiter = Arc::new(Limiter::new(rate));
        self
    }

    async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        cost: f64,
        retry: &RetryPolicy,
    ) -> Result<T> {
        let resp = self
            .request(
                reqwest::Method::GET,
                path,
                query,
                None,
                cost,
                RequestRetry::Idempotent(retry),
            )
            .await?;
        Ok(resp.json().await?)
    }

    async fn post<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &serde_json::Value,
        cost: f64,
        retry: &RetryPolicy,
    ) -> Result<T> {
        let resp = self
            .request(
                reqwest::Method::POST,
                path,
                &[],
                Some(body),
                cost,
                RequestRetry::Idempotent(retry),
            )
            .await?;
        Ok(resp.json().await?)
    }

    /// The retry loop: returns the successful response unread, so callers
    /// decide whether a body is expected at all.
    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&serde_json::Value>,
        cost: f64,
        retry: RequestRetry<'_>,
    ) -> std::result::Result<reqwest::Response, RequestError> {
        let (retry, non_idempotent) = match retry {
            RequestRetry::Idempotent(policy) => (policy, false),
            RequestRetry::NonIdempotent(policy) => (policy, true),
        };
        let url = format!("{}/users/me/{path}", self.base);
        let mut attempt = 0;
        let mut slept = Duration::ZERO;
        let mut refreshed = false;
        let (mut connect_failures, mut timeouts) = (0, 0);
        loop {
            self.limiter.acquire(cost).await;
            let token = self.tokens.access_token().await?;
            let mut req = self
                .http
                .request(method.clone(), &url)
                .bearer_auth(&token)
                .query(query);
            if let Some(b) = body {
                req = req.json(b);
            }
            let sent = req.send().await;
            let (err, hint) = match sent {
                Ok(resp) => {
                    let status = resp.status();
                    if status.is_success() {
                        return Ok(resp);
                    }
                    let hint = retry_after(&resp);
                    let body = resp.text().await.unwrap_or_default();
                    let code = status.as_u16();
                    let throttled = code == 429
                        || (code == 403 && body.to_ascii_lowercase().contains("ratelimitexceeded"));
                    if code == 401 && !refreshed {
                        refreshed = true;
                        self.tokens.invalidate(&token).await;
                        continue;
                    }
                    if code == 401 {
                        return Err(Error::Auth(format!(
                            "gmail rejected the access token: {body}"
                        ))
                        .into());
                    }
                    if non_idempotent && (code == 408 || (status.is_server_error() && code != 503))
                    {
                        return Err(RequestError::Uncertain(Error::Api { status: code, body }));
                    }
                    if !(throttled || status.is_server_error()) {
                        return Err(Error::Api { status: code, body }.into());
                    }
                    if throttled || hint.is_some() {
                        // every worker backs off, not just this request
                        let d = retry.delay(attempt).max(hint.unwrap_or_default());
                        self.limiter.pause(d);
                    }
                    (Error::Api { status: code, body }, hint)
                }
                // Offline is reported promptly: two failed connects, or a
                // second timeout, end the call instead of burning the whole
                // backoff budget.
                Err(e) if non_idempotent && !e.is_connect() && !e.is_builder() => {
                    return Err(RequestError::Uncertain(e.into()));
                }
                Err(e) if e.is_timeout() || e.is_connect() => {
                    if e.is_connect() {
                        connect_failures += 1;
                    } else {
                        timeouts += 1;
                    }
                    if connect_failures >= 2 || timeouts > 1 {
                        return Err(Error::Http(e).into());
                    }
                    (Error::Http(e), None)
                }
                Err(e) => return Err(Error::Http(e).into()),
            };
            // Return a definitive rejection to the outbox so it can clear
            // its attempt marker before waiting on a retry.
            if non_idempotent || slept >= retry.min_total_backoff {
                return Err(err.into());
            }
            let d = retry.delay(attempt).max(hint.unwrap_or_default());
            attempt += 1;
            slept += d;
            tracing::debug!(attempt, ?d, "retrying gmail request");
            tokio::time::sleep(d).await;
        }
    }

    pub async fn get_profile(&self) -> Result<Profile> {
        self.get("profile", &[], COST_PROFILE, &self.retry).await
    }

    pub async fn list_labels(&self) -> Result<Vec<Label>> {
        Ok(self
            .get::<LabelList>("labels", &[], COST_LABELS, &self.retry)
            .await?
            .labels)
    }

    pub async fn list_threads(
        &self,
        label_ids: &[&str],
        q: Option<&str>,
        max_results: u32,
        page_token: Option<&str>,
    ) -> Result<ThreadPage> {
        let mut query: Vec<(&str, String)> = label_ids
            .iter()
            .map(|l| ("labelIds", (*l).to_string()))
            .collect();
        if let Some(q) = q {
            query.push(("q", q.to_string()));
        }
        query.push(("maxResults", max_results.to_string()));
        if let Some(t) = page_token {
            query.push(("pageToken", t.to_string()));
        }
        self.get("threads", &query, COST_THREADS_LIST, &self.retry)
            .await
    }

    /// Follows `nextPageToken` until exhausted.
    pub async fn list_all_threads(
        &self,
        label_ids: &[&str],
        q: Option<&str>,
    ) -> Result<Vec<ThreadRef>> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut token: Option<String> = None;
        loop {
            let page = self
                .list_threads(label_ids, q, 500, token.as_deref())
                .await?;
            out.extend(page.threads);
            match page.next_page_token {
                Some(t) if seen.insert(t.clone()) => token = Some(t),
                Some(t) => return Err(Error::Decode(format!("repeated page token {t}"))),
                None => return Ok(out),
            }
        }
    }

    pub async fn get_thread_metadata(&self, id: &str) -> Result<Thread> {
        let mut query = vec![("format", "metadata".to_string())];
        query.extend(
            METADATA_HEADERS
                .iter()
                .map(|h| ("metadataHeaders", (*h).to_string())),
        );
        self.get(
            &format!("threads/{id}"),
            &query,
            COST_THREADS_GET,
            &self.retry,
        )
        .await
    }

    pub async fn get_message_raw(&self, id: &str) -> Result<Vec<u8>> {
        let m: RawMessage = self
            .get(
                &format!("messages/{id}"),
                &[("format", "raw".to_string())],
                COST_MESSAGES_GET,
                &self.body_retry,
            )
            .await?;
        // Gmail uses unpadded base64url; tolerate padding anyway.
        URL_SAFE_NO_PAD
            .decode(m.raw.trim_end_matches('='))
            .map_err(|e| Error::Decode(format!("message {id}: {e}")))
    }

    pub async fn list_history(
        &self,
        start_history_id: &str,
        page_token: Option<&str>,
    ) -> Result<HistoryPage> {
        let mut query = vec![
            ("startHistoryId", start_history_id.to_string()),
            ("maxResults", "500".to_string()),
        ];
        if let Some(t) = page_token {
            query.push(("pageToken", t.to_string()));
        }
        match self.get("history", &query, COST_HISTORY, &self.retry).await {
            Err(Error::Api { status: 404, .. }) => Err(Error::HistoryExpired),
            other => other,
        }
    }

    pub async fn history_since(&self, start_history_id: &str) -> Result<HistoryBatch> {
        let mut records = Vec::new();
        let mut history_id = None;
        let mut seen = HashSet::new();
        let mut token: Option<String> = None;
        loop {
            let page = self
                .list_history(start_history_id, token.as_deref())
                .await?;
            records.extend(page.history);
            if history_id.is_none() {
                history_id = page.history_id;
            }
            match page.next_page_token {
                Some(t) if seen.insert(t.clone()) => token = Some(t),
                Some(t) => return Err(Error::Decode(format!("repeated page token {t}"))),
                None => {
                    return Ok(HistoryBatch {
                        records,
                        history_id,
                    });
                }
            }
        }
    }

    /// `threads.modify`: adds/removes labels on every message of a thread.
    /// The response is the updated thread, which the caller uses as the
    /// authoritative post-op state. Idempotent.
    pub async fn modify_thread(&self, id: &str, add: &[&str], remove: &[&str]) -> Result<Thread> {
        self.post(
            &format!("threads/{id}/modify"),
            &labels_body(add, remove),
            COST_MODIFY,
            &self.retry,
        )
        .await
    }

    /// `threads.trash`: moves the thread to TRASH (Gmail also drops INBOX).
    /// Idempotent.
    pub async fn trash_thread(&self, id: &str) -> Result<Thread> {
        self.post(
            &format!("threads/{id}/trash"),
            &serde_json::json!({}),
            COST_TRASH,
            &self.retry,
        )
        .await
    }

    /// `threads.untrash`: removes TRASH (INBOX is not restored, as in Gmail).
    /// Idempotent.
    pub async fn untrash_thread(&self, id: &str) -> Result<Thread> {
        self.post(
            &format!("threads/{id}/untrash"),
            &serde_json::json!({}),
            COST_UNTRASH,
            &self.retry,
        )
        .await
    }

    /// `messages.modify`: adds/removes labels on one message. The response is
    /// the updated message. Idempotent.
    pub async fn modify_message(
        &self,
        id: &str,
        add: &[&str],
        remove: &[&str],
    ) -> Result<MessageMeta> {
        self.post(
            &format!("messages/{id}/modify"),
            &labels_body(add, remove),
            COST_MESSAGE_MODIFY,
            &self.retry,
        )
        .await
    }

    /// `messages.batchModify`: adds/removes the same labels on a fixed set
    /// of messages. The response body is empty (nothing is read back, an
    /// empty body is not an error); the change counts as confirmed once the
    /// call succeeds. Idempotent.
    pub async fn batch_modify_messages(
        &self,
        ids: &[&str],
        add: &[&str],
        remove: &[&str],
    ) -> Result<()> {
        let body = serde_json::json!({
            "ids": ids,
            "addLabelIds": add,
            "removeLabelIds": remove,
        });
        let cost = COST_BATCH_MODIFY;
        let retry = &self.retry;
        self.request(
            reqwest::Method::POST,
            "messages/batchModify",
            &[],
            Some(&body),
            cost,
            RequestRetry::Idempotent(retry),
        )
        .await?;
        Ok(())
    }
}

/// Modify/trash calls carry no empty arrays: Gmail dislikes them and the
/// fake server matches on the keys that are present.
fn labels_body(add: &[&str], remove: &[&str]) -> serde_json::Value {
    let mut v = serde_json::Map::new();
    if !add.is_empty() {
        v.insert("addLabelIds".into(), serde_json::json!(add));
    }
    if !remove.is_empty() {
        v.insert("removeLabelIds".into(), serde_json::json!(remove));
    }
    serde_json::Value::Object(v)
}

#[derive(Deserialize)]
pub(crate) struct GmailDraft {
    pub id: String,
    pub message: MessageMeta,
}

impl GmailDraft {
    fn has_ids(&self) -> bool {
        !self.id.trim().is_empty() && !self.message.id.trim().is_empty()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DraftPage {
    #[serde(default)]
    drafts: Vec<GmailDraft>,
    next_page_token: Option<String>,
}

enum RequestRetry<'a> {
    Idempotent(&'a RetryPolicy),
    NonIdempotent(&'a RetryPolicy),
}

enum RequestError {
    Failed(Error),
    Uncertain(Error),
}

impl From<Error> for RequestError {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

impl From<RequestError> for Error {
    fn from(error: RequestError) -> Self {
        match error {
            RequestError::Failed(error) | RequestError::Uncertain(error) => error,
        }
    }
}

#[derive(Deserialize)]
struct SentMatches {
    #[serde(default)]
    messages: Vec<MessageMeta>,
}

impl GmailClient {
    pub(crate) async fn find_sent(&self, id: crate::SendId) -> Result<Option<String>> {
        let matches: SentMatches = self
            .get(
                "messages",
                &[
                    ("q", format!("rfc822msgid:<{}>", id.message_id())),
                    ("labelIds", "SENT".into()),
                    ("maxResults", "1".into()),
                ],
                5.,
                &self.retry,
            )
            .await?;
        Ok(matches
            .messages
            .into_iter()
            .find(|message| !message.id.trim().is_empty())
            .map(|message| message.thread_id))
    }

    pub(crate) async fn drafts(&self) -> Result<Vec<GmailDraft>> {
        let mut out = vec![];
        let mut seen = HashSet::new();
        let mut query = vec![];
        loop {
            let page: DraftPage = self.get("drafts", &query, 5., &self.retry).await?;
            // Missing IDs cannot establish that a cached draft was deleted.
            if page.drafts.iter().any(|d| !d.has_ids()) {
                return Err(Error::Decode("missing Gmail draft or message ID".into()));
            }
            out.extend(page.drafts);
            let Some(token) = page.next_page_token else {
                return Ok(out);
            };
            if !seen.insert(token.clone()) {
                return Err(Error::Decode("repeated drafts token".into()));
            }
            query = vec![("pageToken", token)];
        }
    }

    pub(crate) async fn upload(
        &self,
        id: Option<&str>,
        message: serde_json::Value,
    ) -> Result<Option<GmailDraft>> {
        let body = serde_json::json!({"message":message});
        match id {
            None => match self
                .request(
                    reqwest::Method::POST,
                    "drafts",
                    &[],
                    Some(&body),
                    10.,
                    RequestRetry::NonIdempotent(&self.retry),
                )
                .await
            {
                Ok(response) => Ok(response
                    .json::<GmailDraft>()
                    .await
                    .ok()
                    .filter(GmailDraft::has_ids)),
                Err(RequestError::Uncertain(_)) => Ok(None),
                Err(error) => Err(error.into()),
            },
            Some(id) => {
                let draft: GmailDraft = self
                    .request(
                        reqwest::Method::PUT,
                        &format!("drafts/{id}"),
                        &[],
                        Some(&body),
                        15.,
                        RequestRetry::Idempotent(&self.retry),
                    )
                    .await?
                    .json()
                    .await?;
                if !draft.has_ids() || draft.id != id {
                    return Err(Error::Decode("unexpected Gmail draft identity".into()));
                }
                Ok(Some(draft))
            }
        }
    }

    pub(crate) async fn discard(&self, id: &str) -> Result<()> {
        match self
            .request(
                reqwest::Method::DELETE,
                &format!("drafts/{id}"),
                &[],
                None,
                10.,
                RequestRetry::Idempotent(&self.retry),
            )
            .await
        {
            Ok(_) | Err(RequestError::Failed(Error::Api { status: 404, .. })) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    pub(crate) async fn deliver(
        &self,
        id: Option<&str>,
        message: serde_json::Value,
    ) -> Result<Option<String>> {
        // Always supply the queued content, even if a different device edited the draft.
        let (path, body) = match id {
            Some(id) => (
                "drafts/send",
                serde_json::json!({"id":id,"message":message}),
            ),
            None => ("messages/send", message),
        };
        let response = match self
            .request(
                reqwest::Method::POST,
                path,
                &[],
                Some(&body),
                100.,
                RequestRetry::NonIdempotent(&self.retry),
            )
            .await
        {
            Ok(response) => response,
            Err(RequestError::Uncertain(_)) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        // A 2xx is decisive even if the body is truncated.
        Ok(Some(
            response
                .json::<MessageMeta>()
                .await
                .map(|m| m.thread_id)
                .unwrap_or_default(),
        ))
    }
}
