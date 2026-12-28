mod fake;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use fake::Fake;
use mail_core::{
    Draft,
    actor::{Core, CoreHandle, Event, SyncState},
    gmail::{GmailClient, RetryPolicy},
    store::{OutboxStatus, Store},
};
use serde_json::json;
use std::{
    path::Path,
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};
use wiremock::{
    Mock, ResponseTemplate,
    matchers::{method, path, query_param},
};

const TIMEOUT: Duration = Duration::from_secs(8);
fn start(f: &Fake, p: &Path) -> (CoreHandle, Receiver<Event>, Store) {
    start_with(
        f.client().with_retry(RetryPolicy {
            min_total_backoff: Duration::ZERO,
            ..Default::default()
        }),
        p,
    )
}

fn start_with(client: GmailClient, p: &Path) -> (CoreHandle, Receiver<Event>, Store) {
    let s = Store::open(p).unwrap();
    s.set_account("me@example.com").unwrap();
    if s.history_id().unwrap().is_none() {
        s.set_history_id("1").unwrap()
    }
    let (h, rx) = Core::spawn(s, client.with_limiter_rate(100000.), Default::default());
    (h, rx, Store::open_readonly(p).unwrap())
}
fn wait(rx: &Receiver<Event>, pred: impl Fn(&Event) -> bool) -> Event {
    let end = Instant::now() + TIMEOUT;
    loop {
        let e = rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap();
        assert!(!matches!(e, Event::SyncState(SyncState::Error(_))), "{e:?}");
        if pred(&e) {
            return e;
        }
    }
}
fn changed(rx: &Receiver<Event>) {
    wait(rx, |e| matches!(e, Event::DraftsChanged));
}
fn sync(h: &CoreHandle, rx: &Receiver<Event>) {
    h.sync_now();
    wait(rx, |e| matches!(e, Event::SyncState(SyncState::Idle)));
}
fn draft() -> Draft {
    Draft {
        to: vec!["you@example.com".into()],
        body: "local".into(),
        thread_id: Some("t".into()),
        ..Draft::new()
    }
}
fn body(v: &serde_json::Value) -> String {
    let raw = URL_SAFE_NO_PAD.decode(v["raw"].as_str().unwrap()).unwrap();
    mail_core::mime::parse_raw(&raw)
        .unwrap()
        .text
        .unwrap()
        .trim()
        .into()
}

#[tokio::test]
async fn save_debounce_retry_update_delete() {
    let f = Fake::new().await;
    f.draft_call("POST", "drafts", 429, "", true).await;
    f.draft_call("POST", "drafts", 200, "m1", false).await;
    f.draft_call("PUT", "drafts/d", 200, "m2", false).await;
    f.draft_call("DELETE", "drafts/d", 204, "", false).await;
    let dir = tempfile::tempdir().unwrap();
    let (h, rx, s) = start(&f, &dir.path().join("db"));
    let mut d = draft();
    h.save_draft(d.clone());
    changed(&rx);
    assert_eq!(s.list_drafts().unwrap()[0].body, "local");
    d.body = "two".into();
    let t = Instant::now();
    h.save_draft(d.clone());
    changed(&rx);
    changed(&rx);
    assert!(t.elapsed() >= Duration::from_millis(2400));
    let calls = f.calls("POST", "drafts").await;
    assert_eq!(calls.len(), 2);
    assert_eq!(body(&calls[1]["message"]), "two");
    d.body = "three".into();
    h.save_draft(d.clone());
    changed(&rx);
    changed(&rx);
    assert_eq!(
        body(&f.calls("PUT", "drafts/d").await[0]["message"]),
        "three"
    );
    h.delete_draft(d.id);
    changed(&rx);
    assert!(s.list_drafts().unwrap().is_empty());
    changed(&rx);
    assert_eq!(f.calls("DELETE", "drafts/d").await.len(), 1);
    assert!(h.shutdown_wait(TIMEOUT));
}

#[tokio::test]
async fn history_preserves_identity_local_wins_and_synced_send_uses_snapshot() {
    let f = Fake::new().await;
    f.labels().await;
    f.thread_404("t").await;
    f.draft_call("POST", "drafts/send", 200, "sent", false)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let (h, rx, s) = start(&f, &dir.path().join("db"));
    f.draft_history("1", "2", Some("initial")).await;
    sync(&h, &rx);
    let id = s.list_drafts().unwrap()[0].id.clone();
    f.draft_history("2", "3", Some("updated")).await;
    sync(&h, &rx);
    let mut d = s.list_drafts().unwrap().pop().unwrap();
    assert_eq!(d.id, id);
    assert_eq!(d.body.trim(), "updated");
    d.body = "local".into();
    h.save_draft(d.clone());
    changed(&rx);
    f.draft_history("3", "4", Some("conflicting")).await;
    sync(&h, &rx);
    assert_eq!(s.list_drafts().unwrap()[0].body, "local");
    assert!(s.draft_conflict(&id).unwrap());
    h.set_send_delay(Duration::ZERO);
    let send = h.send(d);
    wait(
        &rx,
        |e| matches!(e,Event::Sent{id,thread} if *id==send&&thread=="t"),
    );
    let calls = f.calls("POST", "drafts/send").await;
    assert_eq!(calls[0]["id"], "d");
    assert_eq!(body(&calls[0]["message"]), "local");
    assert!(s.list_drafts().unwrap().is_empty() && s.list_outbox().unwrap().is_empty());
    assert!(h.shutdown_wait(TIMEOUT));
}

#[tokio::test]
async fn remote_deletion() {
    let f = Fake::new().await;
    f.labels().await;
    f.thread_404("t").await;
    let dir = tempfile::tempdir().unwrap();
    let (h, rx, s) = start(&f, &dir.path().join("db"));
    f.draft_history("1", "2", Some("initial")).await;
    sync(&h, &rx);
    assert_eq!(s.list_drafts().unwrap().len(), 1);
    f.draft_history("2", "3", None).await;
    sync(&h, &rx);
    assert!(s.list_drafts().unwrap().is_empty());
    assert!(h.shutdown_wait(TIMEOUT));
}

#[tokio::test]
async fn undo_after_restart() {
    let f = Fake::new().await;
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("db");
    let (h, rx, s) = start(&f, &p);
    let id = h.send(draft());
    wait(&rx, |e| matches!(e,Event::SendQueued{id:i,..} if *i==id));
    let queued = s.list_outbox().unwrap();
    assert_eq!(queued[0].0, id);
    assert!(queued[0].1 - chrono::Utc::now().timestamp_millis() > 8000);
    assert!(h.shutdown_wait(TIMEOUT));
    let (h, rx, s) = start(&f, &p);
    assert_eq!(s.list_outbox().unwrap(), queued);
    h.cancel_send(id);
    changed(&rx);
    assert!(s.list_outbox().unwrap().is_empty());
    assert_eq!(s.list_drafts().unwrap()[0].body, "local");
    assert!(h.shutdown_wait(TIMEOUT));
    assert!(f.posts("/users/me").await.is_empty());
}

#[tokio::test]
async fn overdue_restart_and_retry_keep_same_message() {
    let f = Fake::new().await;
    f.draft_call("POST", "messages/send", 503, "", true).await;
    f.draft_call("POST", "messages/send", 200, "sent", false)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("db");
    let (h, rx, _) = start(&f, &p);
    h.set_send_delay(Duration::from_millis(400));
    let id = h.send(draft());
    wait(&rx, |e| matches!(e, Event::SendQueued { .. }));
    assert!(h.shutdown_wait(TIMEOUT));
    tokio::time::sleep(Duration::from_millis(420)).await;
    assert!(f.posts("/users/me").await.is_empty());
    let (h, rx, s) = start(&f, &p);
    wait(
        &rx,
        |e| matches!(e,Event::Sent{id:i,thread} if *i==id&&thread=="t"),
    );
    assert!(s.list_outbox().unwrap().is_empty());
    let calls = f.calls("POST", "messages/send").await;
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], calls[1]);
    assert_eq!(calls[0]["threadId"], "t");
    assert_eq!(body(&calls[0]), "local");
    assert!(h.shutdown_wait(TIMEOUT));
}

#[tokio::test]
async fn permanent_failure_restores_draft_before_notice() {
    let f = Fake::new().await;
    f.op_fail("messages/send", 400).await;
    let dir = tempfile::tempdir().unwrap();
    let (h, rx, s) = start(&f, &dir.path().join("db"));
    h.set_send_delay(Duration::ZERO);
    let id = h.send(draft());
    wait(
        &rx,
        |e| matches!(e,Event::SendFailed{id:i,reason} if *i==id&&reason.contains("400")),
    );
    assert_eq!(s.list_drafts().unwrap()[0].body, "local");
    assert!(s.list_outbox().unwrap().is_empty());
    assert!(h.shutdown_wait(TIMEOUT));
}

#[tokio::test]
async fn timely_cancel_survives_a_writer_delayed_past_the_deadline() {
    let f = Fake::new().await;
    f.draft_call("POST", "messages/send", 200, "sent", false)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("db");
    let (h, rx, s) = start(&f, &p);
    h.set_send_delay(Duration::from_millis(650));
    let draft = draft();
    let id = h.send(draft.clone());
    wait(&rx, |e| matches!(e, Event::SendQueued { .. }));

    let db = rusqlite::Connection::open(&p).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let at = s.list_outbox().unwrap()[0].1;
    h.save_draft(Draft::new());
    assert!(at - chrono::Utc::now().timestamp_millis() > 200);
    h.cancel_send(id);
    tokio::time::sleep(Duration::from_millis(800)).await;
    db.execute_batch("COMMIT").unwrap();

    changed(&rx);
    changed(&rx);
    assert_eq!(s.outbox_status(id).unwrap(), None);
    assert!(
        s.list_drafts()
            .unwrap()
            .iter()
            .any(|d| d.id == draft.id && d.body == draft.body)
    );
    assert!(h.shutdown_wait(TIMEOUT));
    let (h, _, s) = start(&f, &p);
    assert!(s.list_outbox().unwrap().is_empty());
    assert!(
        s.list_drafts()
            .unwrap()
            .iter()
            .any(|d| d.id == draft.id && d.body == draft.body)
    );
    assert!(h.shutdown_wait(TIMEOUT));
    assert!(f.calls("POST", "messages/send").await.is_empty());
}

async fn restart_after_interrupted_send(sent_match: bool) {
    let f = Fake::new().await;
    Mock::given(method("POST"))
        .and(path("/users/me/messages/send"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"id":"sent","threadId":"t"}))
                .set_delay(Duration::from_secs(3)),
        )
        .mount(&f.server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("db");
    let (h, rx, s) = start(&f, &p);
    h.set_send_delay(Duration::ZERO);
    let id = h.send(draft());
    wait(&rx, |e| matches!(e, Event::SendQueued { .. }));
    let deadline = Instant::now() + TIMEOUT;
    while f.calls("POST", "messages/send").await.is_empty() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(s.outbox_status(id).unwrap(), Some(OutboxStatus::Sending));
    assert!(h.shutdown_wait(TIMEOUT));

    let search = if sent_match {
        json!({"messages":[{"id":"sent","threadId":"t"}]})
    } else {
        json!({})
    };
    Mock::given(method("GET"))
        .and(path("/users/me/messages"))
        .and(query_param(
            "q",
            format!("rfc822msgid:<{}>", id.message_id()),
        ))
        .and(query_param("labelIds", "SENT"))
        .respond_with(ResponseTemplate::new(200).set_body_json(search))
        .expect(1)
        .mount(&f.server)
        .await;

    let (h, rx, s) = start(&f, &p);
    if sent_match {
        wait(
            &rx,
            |e| matches!(e, Event::Sent { id: sent, thread } if *sent == id && thread == "t"),
        );
        assert!(s.list_outbox().unwrap().is_empty());
    } else {
        wait(
            &rx,
            |e| matches!(e, Event::SendFailed { id: failed, reason } if *failed == id && reason.contains("uncertain")),
        );
        assert!(matches!(
            s.outbox_status(id).unwrap(),
            Some(OutboxStatus::Uncertain { .. })
        ));
        assert!(s.list_drafts().unwrap().is_empty());
        assert_eq!(s.list_outbox().unwrap()[0].2.body, "local");
    }
    assert!(h.shutdown_wait(TIMEOUT));
    assert_eq!(f.calls("POST", "messages/send").await.len(), 1);
    assert!(f.calls("POST", "drafts").await.is_empty());
}

#[tokio::test]
async fn interrupted_send_without_a_sent_match_is_held_without_replay() {
    restart_after_interrupted_send(false).await;
}

#[tokio::test]
async fn interrupted_send_with_a_sent_match_completes_without_replay() {
    restart_after_interrupted_send(true).await;
}

#[tokio::test]
async fn send_read_timeout_is_uncertain_even_with_client_retry_enabled() {
    let f = Fake::new().await;
    Mock::given(method("POST"))
        .and(path("/users/me/messages/send"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(2)))
        .mount(&f.server)
        .await;
    f.json("messages", json!({})).await;
    let dir = tempfile::tempdir().unwrap();
    let (h, rx, s) = start_with(
        f.client().with_read_timeout(Duration::from_millis(200)),
        &dir.path().join("db"),
    );
    h.set_send_delay(Duration::ZERO);
    let d = draft();
    let id = h.send(d.clone());
    wait(
        &rx,
        |e| matches!(e, Event::SendFailed { id: failed, reason } if *failed == id && reason.contains("uncertain")),
    );
    assert!(matches!(
        s.outbox_status(id).unwrap(),
        Some(OutboxStatus::Uncertain { .. })
    ));

    h.recover_uncertain_draft(&d.id);
    changed(&rx);
    assert_eq!(s.outbox_status(id).unwrap(), None);
    assert_eq!(s.list_drafts().unwrap()[0].body, "local");
    assert!(h.shutdown_wait(TIMEOUT));
    assert_eq!(f.calls("POST", "messages/send").await.len(), 1);
    assert!(f.calls("POST", "drafts").await.is_empty());
}

#[tokio::test]
async fn accepted_draft_create_with_a_lost_body_is_held_and_can_be_dismissed() {
    let f = Fake::new().await;
    Mock::given(method("POST"))
        .and(path("/users/me/drafts"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{"))
        .mount(&f.server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("db");
    let (h, rx, s) = start(&f, &p);
    let d = draft();
    h.save_draft(d.clone());
    changed(&rx);
    changed(&rx);
    assert!(
        s.draft_failure(&d.id)
            .unwrap()
            .unwrap()
            .contains("uncertain")
    );
    assert_eq!(s.list_drafts().unwrap()[0].body, "local");
    assert!(h.shutdown_wait(TIMEOUT));

    let (h, rx, s) = start(&f, &p);
    assert!(s.draft_failure(&d.id).unwrap().is_some());
    h.dismiss_uncertain_draft(&d.id);
    changed(&rx);
    assert!(s.list_drafts().unwrap().is_empty());
    assert!(h.shutdown_wait(TIMEOUT));
    assert_eq!(f.calls("POST", "drafts").await.len(), 1);
}

#[tokio::test]
async fn malformed_remote_drafts_preserve_good_copies_and_advance_history() {
    let f = Fake::new().await;
    f.labels().await;
    f.thread_404("t").await;
    f.draft_history("1", "2", Some("good")).await;
    let dir = tempfile::tempdir().unwrap();
    let (h, rx, s) = start(&f, &dir.path().join("db"));
    sync(&h, &rx);
    let old = s.list_drafts().unwrap().pop().unwrap();

    f.draft_history("2", "3", Some("new-valid")).await;
    Mock::given(method("GET"))
        .and(path("/users/me/drafts"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"drafts":[
            {"id":"d","message":{"id":"empty","threadId":"t"}},
            {"id":"bad","message":{"id":"bad64","threadId":"t"}},
            {"id":"new","message":{"id":"new-valid","threadId":"t"}}
        ]})))
        .with_priority(1)
        .mount(&f.server)
        .await;
    for (id, raw) in [("empty", ""), ("bad64", "invalid*base64")] {
        Mock::given(method("GET"))
            .and(path(format!("/users/me/messages/{id}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"raw":raw})))
            .mount(&f.server)
            .await;
    }
    sync(&h, &rx);
    assert_eq!(s.history_id().unwrap().as_deref(), Some("3"));
    let drafts = s.list_drafts().unwrap();
    assert_eq!(drafts.len(), 2);
    assert!(drafts.iter().any(|d| d.id == old.id && d.body == old.body));
    assert!(drafts.iter().any(|d| d.body.trim() == "new-valid"));
    assert!(h.shutdown_wait(TIMEOUT));
}

#[tokio::test]
async fn missing_draft_delete_and_truncated_accepted_send_complete() {
    use wiremock::{
        Mock, ResponseTemplate,
        matchers::{method, path},
    };
    let f = Fake::new().await;
    f.labels().await;
    f.thread_404("t").await;
    f.draft_history("1", "2", Some("good")).await;
    f.draft_call("DELETE", "drafts/d", 404, "", false).await;
    let dir = tempfile::tempdir().unwrap();
    let (h, rx, s) = start(&f, &dir.path().join("db"));
    sync(&h, &rx);
    h.delete_draft(s.list_drafts().unwrap().pop().unwrap().id);
    changed(&rx);
    changed(&rx);
    assert!(s.list_drafts().unwrap().is_empty());
    Mock::given(method("POST"))
        .and(path("/users/me/messages/send"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{"))
        .mount(&f.server)
        .await;
    h.set_send_delay(Duration::ZERO);
    let id = h.send(draft());
    wait(&rx, |e| matches!(e,Event::Sent{id:i,..} if *i==id));
    assert!(h.shutdown_wait(TIMEOUT));
    assert_eq!(f.calls("POST", "messages/send").await.len(), 1);
}

#[path = "drafts/attachments.rs"]
mod attachments;

fn styled_draft() -> Draft {
    use mail_core::{Attachment, FormatRange, TextStyle};
    let mut d = draft();
    d.body = "Café & tea\n<img src=x>\n-- \nSam".into();
    d.formatting = vec![
        FormatRange {
            start: 0,
            end: "Café".len(),
            style: TextStyle::Bold,
        },
        FormatRange {
            start: 8,
            end: 11,
            style: TextStyle::Italic,
        },
        FormatRange {
            start: d.body.len() - 3,
            end: d.body.len(),
            style: TextStyle::Underline,
        },
    ];
    d.attachments
        .push(Attachment::new("sample.bin", vec![0, 255, 42]).unwrap());
    d
}

fn assert_styled_message(message: &serde_json::Value, draft: &Draft) {
    let raw = URL_SAFE_NO_PAD
        .decode(message["raw"].as_str().unwrap())
        .unwrap();
    let mime = std::str::from_utf8(&raw).unwrap();
    let mixed = mime.find("multipart/mixed").unwrap();
    let alternative = mime.find("multipart/alternative").unwrap();
    let plain = mime.find("text/plain").unwrap();
    let html = mime.find("text/html").unwrap();
    assert!(mixed < alternative && alternative < plain && plain < html);
    let parsed = mail_core::mime::parse_raw(&raw).unwrap();
    assert_eq!(
        parsed.text.unwrap().replace("\r\n", "\n").trim_end(),
        draft.body
    );
    let rich = parsed.html.unwrap();
    for fragment in [
        "<strong>Café</strong>",
        "<em>tea</em>",
        "<u>Sam</u>",
        "&amp;",
        "&lt;img src=x&gt;",
    ] {
        assert!(
            rich.contains(fragment),
            "Missing {fragment} in fixture HTML: {rich}"
        );
    }
    assert!(!rich.contains("<img"));
    assert_eq!(parsed.attachment_names, ["sample.bin"]);
    assert_eq!(
        mail_core::mime::attachment_bytes(&raw, 0, "sample.bin").unwrap(),
        [0, 255, 42]
    );
}

#[tokio::test]
async fn rich_draft_upload_and_synced_send_have_both_bodies_and_one_file() {
    let f = Fake::new().await;
    f.draft_call("POST", "drafts", 200, "m1", false).await;
    f.draft_call("POST", "drafts/send", 200, "sent", false)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let (h, rx, s) = start(&f, &dir.path().join("db"));
    let d = styled_draft();
    h.save_draft(d.clone());
    changed(&rx);
    changed(&rx);
    let calls = f.calls("POST", "drafts").await;
    assert_eq!(calls.len(), 1);
    assert_styled_message(&calls[0]["message"], &d);
    let saved = s.draft_by_id(&d.id).unwrap().unwrap();
    assert_eq!(saved.formatting, d.formatting);
    h.set_send_delay(Duration::ZERO);
    let id = h.send(saved);
    wait(&rx, |e| matches!(e, Event::Sent{id:i,..} if *i==id));
    let calls = f.calls("POST", "drafts/send").await;
    assert_eq!(calls.len(), 1);
    assert_styled_message(&calls[0]["message"], &d);
    assert!(h.shutdown_wait(TIMEOUT));
}

#[tokio::test]
async fn rich_queued_snapshot_survives_restart_and_undo() {
    let f = Fake::new().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let (h, rx, _) = start(&f, &path);
    h.set_send_delay(Duration::from_secs(60));
    let d = styled_draft();
    let id = h.send(d.clone());
    wait(&rx, |e| matches!(e, Event::SendQueued{id:i,..} if *i==id));
    assert!(h.shutdown_wait(TIMEOUT));
    let (h, rx, s) = start(&f, &path);
    assert_eq!(s.list_outbox().unwrap()[0].2.formatting, d.formatting);
    h.cancel_send(id);
    changed(&rx);
    let restored = s.draft_by_id(&d.id).unwrap().unwrap();
    assert_eq!(restored.formatting, d.formatting);
    assert_eq!(restored.body, d.body);
    assert_eq!(restored.attachments, d.attachments);
    assert!(s.list_outbox().unwrap().is_empty());
    assert!(h.shutdown_wait(TIMEOUT));
    assert!(f.posts("/users/me").await.is_empty());
}

#[tokio::test]
async fn rich_gmail_draft_import_recovers_only_matching_generated_markup() {
    let f = Fake::new().await;
    f.labels().await;
    f.thread_404("t").await;
    let dir = tempfile::tempdir().unwrap();
    let (h, rx, s) = start(&f, &dir.path().join("db"));
    let mut d = styled_draft();
    d.body.push('\n');
    let mime = d.mime(&"me@example.com".into()).unwrap();
    for (start_id, next, message, raw) in [
        ("1", "2", "styled", mime.clone()),
        (
            "2",
            "3",
            "changed",
            mime.replace("<strong>", "<strong>different"),
        ),
    ] {
        f.draft_history(start_id, next, Some(message)).await;
        Mock::given(method("GET"))
            .and(path(format!("/users/me/messages/{message}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"raw": URL_SAFE_NO_PAD.encode(raw)})),
            )
            .with_priority(1)
            .mount(&f.server)
            .await;
        sync(&h, &rx);
        let saved = s.list_drafts().unwrap().pop().unwrap();
        assert_eq!(saved.body, d.body);
        assert_eq!(saved.attachments, d.attachments);
        if message == "styled" {
            assert_eq!(saved.formatting, d.formatting);
        } else {
            assert!(saved.formatting.is_empty());
        }
    }
    assert!(h.shutdown_wait(TIMEOUT));
}

#[tokio::test]
async fn rich_direct_send_retries_the_same_snapshot_and_restores_it_on_failure() {
    let f = Fake::new().await;
    f.draft_call("POST", "messages/send", 503, "", true).await;
    f.op_fail("messages/send", 400).await;
    let dir = tempfile::tempdir().unwrap();
    let (h, rx, s) = start(&f, &dir.path().join("db"));
    let d = styled_draft();
    h.set_send_delay(Duration::ZERO);
    let id = h.send(d.clone());
    wait(&rx, |e| matches!(e, Event::SendFailed{id:i,..} if *i==id));
    let calls = f.calls("POST", "messages/send").await;
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], calls[1]);
    assert_styled_message(&calls[0], &d);
    let restored = s.draft_by_id(&d.id).unwrap().unwrap();
    assert_eq!(restored.formatting, d.formatting);
    assert_eq!(restored.body, d.body);
    assert_eq!(restored.attachments, d.attachments);
    assert!(s.list_outbox().unwrap().is_empty());
    assert!(h.shutdown_wait(TIMEOUT));
}

#[path = "drafts/recovery.rs"]
mod recovery;
