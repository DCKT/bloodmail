mod fake;

use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use fake::{Fake, Msg};
use mail_core::Op;
use mail_core::actor::{Core, Event};
use mail_core::store::{NewMessage, Store};
use mail_core::sync::SyncOptions;
use serde_json::json;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, ResponseTemplate};

fn result(rx: &Receiver<Event>) -> (u64, Vec<String>, bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Event::RemoteSearchFinished {
            generation,
            ids,
            failed,
        } = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("remote completion")
        {
            return (generation, ids, failed);
        }
    }
}

async fn page(fake: &Fake, q: &str, ids: &[&str], next: Option<&str>, token: Option<&str>) {
    let mut body = json!({"threads": ids.iter().map(|id| json!({"id": id})).collect::<Vec<_>>()});
    if let Some(next) = next {
        body["nextPageToken"] = json!(next);
    }
    let mut matcher = Mock::given(method("GET"))
        .and(path("/users/me/threads"))
        .and(query_param("q", q));
    if let Some(token) = token {
        matcher = matcher.and(query_param("pageToken", token));
    }
    matcher
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .with_priority(if token.is_some() { 1 } else { 5 })
        .expect(1)
        .mount(&fake.server)
        .await;
}

fn message() -> NewMessage {
    NewMessage {
        id: "known-message".into(),
        thread_id: "known".into(),
        internal_date: 1,
        snippet: "cached".into(),
        subject: "Cached".into(),
        from: "fixture@example.org".into(),
        to: String::new(),
        cc: String::new(),
        date_header: String::new(),
        labels: vec!["INBOX".into()],
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pages_deduplicate_reuse_cached_threads_and_report_a_repeated_token() {
    let fake = Fake::new().await;
    let q = "  subject:\"Fixture report\" -is:starred  ";
    page(&fake, q, &["known", "remote"], Some("next"), None).await;
    page(&fake, q, &["remote", "known"], Some("next"), Some("next")).await;
    fake.thread(
        "remote",
        &[Msg {
            id: "remote-message",
            labels: &["SENT"],
            date: 2,
            subject: "Remote",
        }],
    )
    .await;
    Mock::given(path("/users/me/threads/known"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&fake.server)
        .await;
    Mock::given(method("POST"))
        .and(path("/users/me/messages/batchModify"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&fake.server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("mail.db");
    let mut writer = Store::open(&db).unwrap();
    writer.upsert_thread("known", None, &[message()]).unwrap();
    let (core, events) = Core::spawn(writer, fake.client(), SyncOptions::default());
    core.apply(vec![Op::Archive {
        thread: "known".into(),
    }]);
    assert!(matches!(
        events.recv_timeout(Duration::from_secs(5)).unwrap(),
        Event::ThreadsChanged { .. }
    ));
    core.search_remote(1, q);
    assert_eq!(
        result(&events),
        (1, vec!["known".into(), "remote".into()], true)
    );
    let reader = Store::open_readonly(&db).unwrap();
    assert!(reader.get_thread("remote").unwrap().is_some());
    assert!(
        reader
            .list_threads_by_ids("INBOX", &["known".into()])
            .unwrap()
            .is_empty()
    );
    assert_eq!(reader.pending_count().unwrap(), 1);
    assert!(core.shutdown_wait(Duration::from_secs(5)));
}

#[tokio::test(flavor = "multi_thread")]
async fn inconsistent_metadata_cannot_move_a_cached_message_or_erase_other_hits() {
    let fake = Fake::new().await;
    page(&fake, "collision", &["bad", "known"], None, None).await;
    fake.thread(
        "bad",
        &[Msg {
            id: "known-message",
            labels: &["TRASH"],
            date: 3,
            subject: "Collision",
        }],
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("mail.db");
    let mut writer = Store::open(&db).unwrap();
    writer.upsert_thread("known", None, &[message()]).unwrap();
    let (core, events) = Core::spawn(writer, fake.client(), SyncOptions::default());
    core.search_remote(2, "collision");
    assert_eq!(result(&events), (2, vec!["known".into()], true));
    let reader = Store::open_readonly(&db).unwrap();
    assert_eq!(
        reader
            .thread_of_message("known-message")
            .unwrap()
            .as_deref(),
        Some("known")
    );
    assert!(reader.get_thread("bad").unwrap().is_none());
    assert!(core.shutdown_wait(Duration::from_secs(5)));
}

#[tokio::test(flavor = "multi_thread")]
async fn replacement_cancels_an_active_listing_without_fetching_its_hits() {
    let fake = Fake::new().await;
    let old = Mock::given(path("/users/me/threads"))
        .and(query_param("q", "previous"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"threads": [{"id": "stale"}]}))
                .set_delay(Duration::from_secs(1)),
        )
        .expect(1)
        .mount_as_scoped(&fake.server)
        .await;
    page(&fake, "next", &[], None, None).await;
    Mock::given(path("/users/me/threads/stale"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&fake.server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let writer = Store::open(&dir.path().join("mail.db")).unwrap();
    let (core, events) = Core::spawn(writer, fake.client(), SyncOptions::default());
    core.search_remote(3, "previous");
    tokio::time::timeout(Duration::from_secs(5), old.wait_until_satisfied())
        .await
        .unwrap();
    core.search_remote(4, "next");
    assert_eq!(result(&events), (4, vec![], false));
    assert!(core.shutdown_wait(Duration::from_secs(5)));
    assert!(
        !events
            .try_iter()
            .any(|e| matches!(e, Event::RemoteSearchFinished { generation: 3, .. }))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn later_page_failure_keeps_available_ids_without_echoing_gmail_errors() {
    let fake = Fake::new().await;
    let query = "sensitive fixture query";
    page(&fake, query, &["known"], Some("second"), None).await;
    Mock::given(method("GET"))
        .and(path("/users/me/threads"))
        .and(query_param("q", query))
        .and(query_param("pageToken", "second"))
        .respond_with(ResponseTemplate::new(400).set_body_string(query))
        .with_priority(1)
        .expect(1)
        .mount(&fake.server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("mail.db")).unwrap();
    store.upsert_thread("known", None, &[message()]).unwrap();
    let (core, events) = Core::spawn(store, fake.client(), SyncOptions::default());
    core.search_remote(5, query);
    assert_eq!(result(&events), (5, vec!["known".into()], true));
    assert!(core.shutdown_wait(Duration::from_secs(5)));
}
