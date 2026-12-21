//! Fake Gmail server helpers shared by the integration tests.
#![allow(dead_code)]

use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use mail_builder::MessageBuilder;
use mail_builder::headers::address::Address;
use mail_core::auth::StaticToken;
use mail_core::gmail::{GmailClient, RetryPolicy};
use serde_json::{Value, json};
use std::time::Duration;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

pub struct Fake {
    pub server: MockServer,
}

pub struct Msg {
    pub id: &'static str,
    pub labels: &'static [&'static str],
    pub date: i64,
    pub subject: &'static str,
}

impl Fake {
    pub async fn new() -> Self {
        Self {
            server: MockServer::start().await,
        }
    }

    pub fn client(&self) -> GmailClient {
        GmailClient::with_base_url(
            Arc::new(StaticToken("test-token".into())),
            self.server.uri(),
        )
        .with_retry(RetryPolicy {
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(5),
            min_total_backoff: Duration::from_millis(30),
        })
    }

    pub async fn json(&self, p: &str, body: Value) {
        Mock::given(method("GET"))
            .and(path(format!("/users/me/{p}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&self.server)
            .await;
    }

    pub async fn profile(&self, email: &str, history: &str) {
        self.json(
            "profile",
            json!({"emailAddress": email, "historyId": history}),
        )
        .await;
    }

    pub async fn labels(&self) {
        Mock::given(method("GET"))
            .and(path("/users/me/drafts"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .with_priority(100)
            .mount(&self.server)
            .await;
        self.json(
            "labels",
            json!({"labels": [
                {"id": "INBOX", "name": "INBOX", "type": "system"},
                {"id": "UNREAD", "name": "UNREAD", "type": "system"},
                {"id": "Label_1", "name": "Work", "type": "user"}
            ]}),
        )
        .await;
    }

    /// Mounts the INBOX thread listing, one page per entry, linked by tokens
    /// `p2`, `p3`, ...
    pub async fn inbox_pages(&self, pages: &[&[&str]]) {
        self.inbox_pages_hid(pages, "1").await;
    }

    pub async fn inbox_pages_hid(&self, pages: &[&[&str]], hid: &str) {
        for (i, ids) in pages.iter().enumerate() {
            let mut body = json!({
                "threads": ids.iter().map(|id| json!({"id": id, "historyId": hid})).collect::<Vec<_>>()
            });
            if i + 1 < pages.len() {
                body["nextPageToken"] = json!(format!("p{}", i + 2));
            }
            let mut m = Mock::given(method("GET"))
                .and(path("/users/me/threads"))
                .and(query_param("labelIds", "INBOX"))
                .and(query_param("q", "newer_than:30d"));
            m = if i == 0 {
                m
            } else {
                m.and(query_param("pageToken", format!("p{}", i + 1)))
            };
            // the first page has no pageToken, so it must lose to the others
            m.respond_with(ResponseTemplate::new(200).set_body_json(body))
                .with_priority(if i == 0 { 5 } else { 1 })
                .mount(&self.server)
                .await;
        }
    }

    pub async fn thread(&self, id: &str, msgs: &[Msg]) {
        self.thread_hid(id, msgs, "1").await;
    }

    pub async fn thread_hid(&self, id: &str, msgs: &[Msg], hid: &str) {
        self.thread_full(id, msgs, hid, Duration::ZERO).await;
    }

    pub async fn thread_full(&self, id: &str, msgs: &[Msg], hid: &str, delay: Duration) {
        let messages: Vec<Value> = msgs
            .iter()
            .map(|m| {
                json!({
                    "id": m.id, "threadId": id, "labelIds": m.labels,
                    "snippet": format!("snippet of {}", m.id),
                    "internalDate": m.date.to_string(),
                    "payload": {"headers": [
                        {"name": "From", "value": "Ann <ann@example.com>"},
                        {"name": "To", "value": "me@example.com"},
                        {"name": "Subject", "value": m.subject},
                        {"name": "Date", "value": "Mon, 1 Jan 2024 10:00:00 +0000"}
                    ]}
                })
            })
            .collect();
        Mock::given(method("GET"))
            .and(path(format!("/users/me/threads/{id}")))
            .and(query_param("format", "metadata"))
            .and(query_param("metadataHeaders", "Subject"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"id": id, "historyId": hid, "messages": messages}))
                    .set_delay(delay),
            )
            .mount(&self.server)
            .await;
    }

    pub async fn thread_404(&self, id: &str) {
        Mock::given(method("GET"))
            .and(path(format!("/users/me/threads/{id}")))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"error": {"code": 404}})))
            .mount(&self.server)
            .await;
    }

    pub async fn raw_fail(&self, id: &str) {
        Mock::given(method("GET"))
            .and(path(format!("/users/me/messages/{id}")))
            .respond_with(ResponseTemplate::new(500))
            .mount(&self.server)
            .await;
    }

    pub fn requests_to(&self, prefix: &str) -> impl std::future::Future<Output = usize> + '_ {
        let prefix = prefix.to_string();
        async move {
            self.server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|r| r.url.path().starts_with(&prefix))
                .count()
        }
    }

    pub async fn raw(&self, id: &str, body_text: &str) {
        self.raw_delayed(id, body_text, Duration::ZERO).await;
    }

    pub async fn raw_delayed(&self, id: &str, body_text: &str, delay: Duration) {
        let raw = MessageBuilder::new()
            .from(Address::new_address(Some("Ann"), "ann@example.com"))
            .to(Address::new_address(None::<&str>, "me@example.com"))
            .subject("raw subject")
            .text_body(body_text.to_string())
            .write_to_vec()
            .unwrap();
        Mock::given(method("GET"))
            .and(path(format!("/users/me/messages/{id}")))
            .and(query_param("format", "raw"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"id": id, "raw": URL_SAFE_NO_PAD.encode(raw)}))
                    .set_delay(delay),
            )
            .mount(&self.server)
            .await;
    }

    // ---- write operations (M2) ---------------------------------------

    /// Mounts a write call answering 200 with a thread whose messages carry
    /// `msgs`' labels as the RESULT of the change. What was actually sent is
    /// asserted through [`Fake::posts`].
    pub async fn thread_modify(&self, id: &str, msgs: &[Msg], delay: Duration) {
        self.op_ok(
            &format!("threads/{id}/modify"),
            thread_json(id, msgs, "3"),
            delay,
        )
        .await;
    }

    pub async fn thread_trash(&self, id: &str, msgs: &[Msg], delay: Duration) {
        self.op_ok(
            &format!("threads/{id}/trash"),
            thread_json(id, msgs, "3"),
            delay,
        )
        .await;
    }

    pub async fn thread_untrash(&self, id: &str, msgs: &[Msg], delay: Duration) {
        self.op_ok(
            &format!("threads/{id}/untrash"),
            thread_json(id, msgs, "3"),
            delay,
        )
        .await;
    }

    /// Mounts `messages.modify` answering 200 with the message back, wearing
    /// `result_labels`.
    pub async fn message_modify(
        &self,
        id: &str,
        thread: &str,
        result_labels: &[&str],
        delay: Duration,
    ) {
        self.op_ok(
            &format!("messages/{id}/modify"),
            json!({"id": id, "threadId": thread, "labelIds": result_labels}),
            delay,
        )
        .await;
    }

    /// Mounts `messages.batchModify` answering 200 with an empty body, as
    /// Gmail does. What was sent is asserted through [`Fake::posts`].
    pub async fn batch_modify(&self) {
        Mock::given(method("POST"))
            .and(path("/users/me/messages/batchModify"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&self.server)
            .await;
    }

    async fn op_ok(&self, suffix: &str, body: Value, delay: Duration) {
        Mock::given(method("POST"))
            .and(path(format!("/users/me/{suffix}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(body)
                    .set_delay(delay),
            )
            .mount(&self.server)
            .await;
    }

    /// Injects a permanent-looking failure for a write call, e.g.
    /// `op_fail("threads/t1/modify", 400)`.
    pub async fn op_fail(&self, suffix: &str, status: u16) {
        Mock::given(method("POST"))
            .and(path(format!("/users/me/{suffix}")))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_body_json(json!({"error": {"code": status, "message": "injected"}})),
            )
            .mount(&self.server)
            .await;
    }

    /// Bodies of the recorded POSTs whose path starts with `prefix`, in
    /// chronological order (call recording for write ops).
    pub async fn posts(&self, prefix: &str) -> Vec<Value> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.method.as_str() == "POST" && r.url.path().starts_with(prefix))
            .filter_map(|r| serde_json::from_slice(&r.body).ok())
            .collect()
    }
}

fn thread_json(id: &str, msgs: &[Msg], hid: &str) -> Value {
    json!({
        "id": id, "historyId": hid,
        "messages": msgs.iter().map(|m| json!({
            "id": m.id, "threadId": id, "labelIds": m.labels,
            "snippet": format!("snippet of {}", m.id),
            "internalDate": m.date.to_string(),
            "payload": {"headers": []}
        })).collect::<Vec<_>>()
    })
}

impl Fake {
    pub async fn draft_call(&self, verb: &str, suffix: &str, status: u16, msg: &str, once: bool) {
        let response = match verb {
            "DELETE" => ResponseTemplate::new(status),
            _ => {
                let message = json!({"id":msg,"threadId":"t"});
                ResponseTemplate::new(status).set_body_json(if suffix.ends_with("/send") {
                    message
                } else {
                    json!({"id":"d","message":message})
                })
            }
        };
        let mock = Mock::given(method(verb))
            .and(path(format!("/users/me/{suffix}")))
            .respond_with(response);
        let mock = if once {
            mock.up_to_n_times(1).with_priority(1)
        } else {
            mock
        };
        mock.mount(&self.server).await;
    }

    pub async fn draft_history(&self, start: &str, next: &str, msg: Option<&str>) {
        let message = json!({"id":msg.unwrap_or("old"),"threadId":"t","labelIds":["DRAFT"]});
        let record = if msg.is_some() {
            json!({"messagesAdded":[{"message":message}]})
        } else {
            json!({"messagesDeleted":[{"message":message}]})
        };
        Mock::given(method("GET"))
            .and(path("/users/me/history"))
            .and(query_param("startHistoryId", start))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"historyId":next,"history":[record]})),
            )
            .mount(&self.server)
            .await;
        let drafts = if let Some(id) = msg {
            self.raw(id, id).await;
            vec![json!({"id":"d","message":message})]
        } else {
            vec![]
        };
        Mock::given(method("GET"))
            .and(path("/users/me/drafts"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"drafts":drafts})))
            .up_to_n_times(1)
            .mount(&self.server)
            .await;
    }

    pub async fn calls(&self, verb: &str, suffix: &str) -> Vec<Value> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.method.as_str() == verb && r.url.path() == format!("/users/me/{suffix}"))
            .map(|r| serde_json::from_slice(&r.body).unwrap_or_default())
            .collect()
    }
}
