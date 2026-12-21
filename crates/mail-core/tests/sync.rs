mod fake;

use fake::{Fake, Msg};
use mail_core::Error;
use mail_core::actor::StoreHandle;
use mail_core::store::Store;
use mail_core::sync::{SyncKind, SyncOptions, sync};
use serde_json::json;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, ResponseTemplate};

/// Writer handle for sync plus a read-only connection for assertions.
struct TestDb {
    h: StoreHandle,
    ro: Store,
    _writer: std::thread::JoinHandle<()>,
}

impl std::ops::Deref for TestDb {
    type Target = Store;
    fn deref(&self) -> &Store {
        &self.ro
    }
}

fn db() -> (tempfile::TempDir, TestDb) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    let (h, _writer) = StoreHandle::spawn(Store::open(&path).unwrap());
    let ro = Store::open_readonly(&path).unwrap();
    (dir, TestDb { h, ro, _writer })
}

const UNREAD_INBOX: &[&str] = &["INBOX", "UNREAD"];
const INBOX: &[&str] = &["INBOX"];

/// Three INBOX threads over two list pages, one message each (no bodies).
async fn mount_meta(f: &Fake, history: &str) {
    f.profile("me@example.com", history).await;
    f.labels().await;
    f.inbox_pages(&[&["t1", "t2"], &["t3"]]).await;
    f.thread(
        "t1",
        &[Msg {
            id: "m1",
            labels: UNREAD_INBOX,
            date: 3000,
            subject: "First",
        }],
    )
    .await;
    f.thread(
        "t2",
        &[Msg {
            id: "m2",
            labels: UNREAD_INBOX,
            date: 2000,
            subject: "Second",
        }],
    )
    .await;
    f.thread(
        "t3",
        &[Msg {
            id: "m3",
            labels: INBOX,
            date: 1000,
            subject: "Third",
        }],
    )
    .await;
}

async fn mount_initial(f: &Fake, history: &str) {
    mount_meta(f, history).await;
    f.raw("m1", "alpha body").await;
    f.raw("m2", "bravo body").await;
    f.raw("m3", "charlie body").await;
}

#[tokio::test]
async fn initial_sync_paginates_and_stores_everything() {
    let f = Fake::new().await;
    mount_initial(&f, "100").await;
    let (_d, store) = db();

    let r = sync(&f.client(), &store.h, &SyncOptions::default())
        .await
        .unwrap();

    assert_eq!(r.kind, SyncKind::Initial);
    assert_eq!(r.changed_threads, ["t1", "t2", "t3"]);
    assert_eq!(r.bodies_fetched, 3);
    assert_eq!(store.history_id().unwrap().as_deref(), Some("100"));
    assert_eq!(store.account().unwrap().as_deref(), Some("me@example.com"));
    assert_eq!(store.labels().unwrap().len(), 3);

    let inbox = store.list_threads("INBOX", 10, None).unwrap();
    let ids: Vec<_> = inbox.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["t1", "t2", "t3"]);
    assert!(inbox[0].unread() && inbox[1].unread() && !inbox[2].unread());
    assert_eq!(inbox[0].senders, "Ann");

    let t = store.get_thread("t2").unwrap().unwrap();
    assert!(
        t.messages[0]
            .body
            .as_ref()
            .unwrap()
            .text
            .as_deref()
            .unwrap()
            .contains("bravo body")
    );
    assert!(store.get_raw("m2").unwrap().is_some());
    assert_eq!(store.search("charlie", 10).unwrap()[0].thread.id, "t3");

    // a second pass with no history changes is a no-op
    let f2 = Fake::new().await;
    f2.json("history", json!({"historyId": "100"})).await;
    f2.labels().await;
    let r = sync(&f2.client(), &store.h, &SyncOptions::default())
        .await
        .unwrap();
    assert_eq!(r.kind, SyncKind::Incremental);
    assert!(r.changed_threads.is_empty());
}

#[tokio::test]
async fn incremental_applies_added_deleted_and_label_changes() {
    let f = Fake::new().await;
    mount_initial(&f, "100").await;
    let (_d, store) = db();
    sync(&f.client(), &store.h, &SyncOptions::default())
        .await
        .unwrap();

    let g = Fake::new().await;
    g.labels().await;
    // two history pages
    Mock::given(method("GET"))
        .and(path("/users/me/history"))
        .and(query_param("startHistoryId", "100"))
        .and(query_param("pageToken", "h2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "history": [
                {"labelsAdded": [{"message": {"id": "m1", "threadId": "t1"}, "labelIds": ["Label_1"]}]},
                {"messagesDeleted": [{"message": {"id": "m3", "threadId": "t3"}}]}
            ],
            "historyId": "200"
        })))
        .with_priority(1)
        .mount(&g.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/users/me/history"))
        .and(query_param("startHistoryId", "100"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "history": [
                {"messagesAdded": [{"message": {"id": "m1b", "threadId": "t1"}}]},
                {"messagesAdded": [{"message": {"id": "m4", "threadId": "t4"}}]},
                {"labelsRemoved": [{"message": {"id": "m2", "threadId": "t2"}, "labelIds": ["UNREAD"]}]},
                {"labelsAdded": [{"message": {"id": "unknown", "threadId": "tx"}, "labelIds": ["STARRED"]}]}
            ],
            "nextPageToken": "h2",
            "historyId": "150"
        })))
        .mount(&g.server)
        .await;
    g.thread(
        "t1",
        &[
            Msg {
                id: "m1",
                labels: &["INBOX", "UNREAD", "Label_1"],
                date: 3000,
                subject: "First",
            },
            Msg {
                id: "m1b",
                labels: UNREAD_INBOX,
                date: 5000,
                subject: "Re: First",
            },
        ],
    )
    .await;
    g.thread(
        "t4",
        &[Msg {
            id: "m4",
            labels: UNREAD_INBOX,
            date: 4000,
            subject: "Fourth",
        }],
    )
    .await;
    g.raw("m1b", "reply body").await;
    g.raw("m4", "delta body").await;

    let r = sync(&g.client(), &store.h, &SyncOptions::default())
        .await
        .unwrap();

    assert_eq!(r.kind, SyncKind::Incremental);
    assert_eq!(r.changed_threads, ["t1", "t2", "t3", "t4"]);
    assert_eq!(r.bodies_fetched, 2);
    assert_eq!(
        store.history_id().unwrap().as_deref(),
        Some("150"),
        "first page's id"
    );

    let inbox = store.list_threads("INBOX", 10, None).unwrap();
    let ids: Vec<_> = inbox.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(
        ids,
        ["t1", "t4", "t2"],
        "t3 deleted, t1 bumped by the new reply"
    );
    assert_eq!(inbox[0].message_count, 2);
    assert!(!inbox[2].unread(), "UNREAD removed from m2");
    assert!(store.get_thread("t3").unwrap().is_none());
    let t1 = store.get_thread("t1").unwrap().unwrap();
    assert!(t1.messages[0].labels.contains(&"Label_1".to_string()));
    assert_eq!(store.list_threads("Label_1", 10, None).unwrap()[0].id, "t1");
    assert_eq!(store.search("delta", 10).unwrap()[0].thread.id, "t4");
    assert!(store.search("charlie", 10).unwrap().is_empty());
}

#[tokio::test]
async fn incremental_removes_thread_that_404s() {
    let f = Fake::new().await;
    mount_initial(&f, "100").await;
    let (_d, store) = db();
    sync(&f.client(), &store.h, &SyncOptions::default())
        .await
        .unwrap();

    let g = Fake::new().await;
    g.labels().await;
    g.json(
        "history",
        json!({
            "history": [{"messagesAdded": [{"message": {"id": "gone", "threadId": "t2"}}]}],
            "historyId": "101"
        }),
    )
    .await;
    g.thread_404("t2").await;
    let r = sync(&g.client(), &store.h, &SyncOptions::default())
        .await
        .unwrap();
    assert_eq!(r.changed_threads, ["t2"]);
    assert!(store.get_thread("t2").unwrap().is_none());
}

#[tokio::test]
async fn expired_history_falls_back_to_full_resync() {
    let f = Fake::new().await;
    mount_initial(&f, "100").await;
    let (_d, store) = db();
    sync(&f.client(), &store.h, &SyncOptions::default())
        .await
        .unwrap();
    assert!(store.get_thread("t2").unwrap().is_some());

    // The mailbox now only has t1 (new content) and t9; history 100 is gone.
    let g = Fake::new().await;
    Mock::given(method("GET"))
        .and(path("/users/me/history"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"error": {"code": 404}})))
        .expect(1)
        .mount(&g.server)
        .await;
    g.profile("me@example.com", "900").await;
    g.labels().await;
    g.inbox_pages_hid(&[&["t1", "t9"]], "2").await;
    g.thread_hid(
        "t1",
        &[Msg {
            id: "m1",
            labels: INBOX,
            date: 3000,
            subject: "First",
        }],
        "2",
    )
    .await;
    g.thread_hid(
        "t9",
        &[Msg {
            id: "m9",
            labels: INBOX,
            date: 9000,
            subject: "Ninth",
        }],
        "2",
    )
    .await;
    g.raw("m1", "alpha again").await;
    g.raw("m9", "nine body").await;

    let r = sync(&g.client(), &store.h, &SyncOptions::default())
        .await
        .unwrap();

    assert_eq!(r.kind, SyncKind::FullResync);
    assert!(r.full_reload);
    // old ids (including the vanished t2, t3) plus new ones
    assert_eq!(r.changed_threads, ["t1", "t2", "t3", "t9"]);
    assert_eq!(store.history_id().unwrap().as_deref(), Some("900"));
    let ids: Vec<_> = store
        .list_threads("INBOX", 10, None)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(ids, ["t9", "t1"]);
    assert!(store.get_thread("t2").unwrap().is_none());
    assert!(store.search("bravo", 10).unwrap().is_empty());
    assert!(!store.search("alpha", 10).unwrap().is_empty());
}

#[tokio::test]
async fn history_404_is_a_typed_error() {
    let g = Fake::new().await;
    Mock::given(method("GET"))
        .and(path("/users/me/history"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&g.server)
        .await;
    assert!(matches!(
        g.client().list_history("1", None).await,
        Err(Error::HistoryExpired)
    ));
}

#[tokio::test]
async fn retries_429_then_succeeds() {
    let g = Fake::new().await;
    Mock::given(method("GET"))
        .and(path("/users/me/profile"))
        .respond_with(ResponseTemplate::new(429).set_body_string("slow down"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&g.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/users/me/profile"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .expect(1)
        .mount(&g.server)
        .await;
    g.profile("me@example.com", "7").await;
    let p = g.client().get_profile().await.unwrap();
    assert_eq!(p.history_id, "7");
}

#[tokio::test]
async fn gives_up_after_backoff_budget_and_does_not_retry_4xx() {
    let g = Fake::new().await;
    Mock::given(method("GET"))
        .and(path("/users/me/profile"))
        .respond_with(ResponseTemplate::new(500))
        .expect(2..)
        .mount(&g.server)
        .await;
    assert!(matches!(
        g.client().get_profile().await,
        Err(Error::Api { status: 500, .. })
    ));

    let h = Fake::new().await;
    Mock::given(method("GET"))
        .and(path("/users/me/labels"))
        .respond_with(ResponseTemplate::new(400))
        .expect(1)
        .mount(&h.server)
        .await;
    assert!(matches!(
        h.client().list_labels().await,
        Err(Error::Api { status: 400, .. })
    ));
}

#[tokio::test]
async fn retries_403_rate_limit_exceeded() {
    let g = Fake::new().await;
    Mock::given(method("GET"))
        .and(path("/users/me/profile"))
        .respond_with(
            ResponseTemplate::new(403)
                .set_body_json(json!({"error": {"errors": [{"reason": "rateLimitExceeded"}]}})),
        )
        .up_to_n_times(1)
        .expect(1)
        .mount(&g.server)
        .await;
    g.profile("me@example.com", "7").await;
    assert_eq!(g.client().get_profile().await.unwrap().history_id, "7");

    // a plain 403 is final
    let h = Fake::new().await;
    Mock::given(method("GET"))
        .and(path("/users/me/profile"))
        .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
        .expect(1)
        .mount(&h.server)
        .await;
    assert!(h.client().get_profile().await.is_err());
}

#[tokio::test]
async fn retry_after_is_honoured() {
    let g = Fake::new().await;
    Mock::given(method("GET"))
        .and(path("/users/me/profile"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "1"))
        .up_to_n_times(1)
        .mount(&g.server)
        .await;
    g.profile("me@example.com", "7").await;
    let t = std::time::Instant::now();
    g.client().get_profile().await.unwrap();
    assert!(
        t.elapsed() >= std::time::Duration::from_millis(990),
        "{:?}",
        t.elapsed()
    );
}

#[tokio::test]
async fn unauthorized_invalidates_token_and_retries_once() {
    use async_trait::async_trait;
    use mail_core::auth::TokenProvider;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wiremock::matchers::header;

    struct Rotating(AtomicUsize);
    #[async_trait]
    impl TokenProvider for Rotating {
        async fn access_token(&self) -> mail_core::Result<String> {
            Ok(format!("tok{}", self.0.load(Ordering::SeqCst)))
        }
        async fn invalidate(&self, _rejected: &str) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let g = Fake::new().await;
    Mock::given(method("GET"))
        .and(path("/users/me/profile"))
        .and(header("authorization", "Bearer tok0"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&g.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/users/me/profile"))
        .and(header("authorization", "Bearer tok1"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"emailAddress": "me@example.com", "historyId": "9"})),
        )
        .expect(1)
        .mount(&g.server)
        .await;
    let c = mail_core::gmail::GmailClient::with_base_url(
        Arc::new(Rotating(AtomicUsize::new(0))),
        g.server.uri(),
    );
    assert_eq!(c.get_profile().await.unwrap().history_id, "9");
}

#[tokio::test]
async fn repeated_page_token_is_an_error() {
    let g = Fake::new().await;
    g.json(
        "threads",
        json!({"threads": [{"id": "a"}], "nextPageToken": "same"}),
    )
    .await;
    let e = g
        .client()
        .list_all_threads(&["INBOX"], None)
        .await
        .unwrap_err();
    assert!(e.to_string().contains("repeated page token"), "{e}");
}

#[tokio::test]
async fn unknown_message_gaining_a_tracked_label_pulls_its_thread() {
    let f = Fake::new().await;
    mount_initial(&f, "100").await;
    let (_d, store) = db();
    sync(&f.client(), &store.h, &SyncOptions::default())
        .await
        .unwrap();

    let g = Fake::new().await;
    g.labels().await;
    g.json("history", json!({
        "history": [
            {"labelsAdded": [{"message": {"id": "m5", "threadId": "t5"}, "labelIds": ["INBOX"]}]},
            {"labelsAdded": [{"message": {"id": "m6", "threadId": "t6"}, "labelIds": ["STARRED"]}]}
        ],
        "historyId": "101"
    })).await;
    g.thread(
        "t5",
        &[Msg {
            id: "m5",
            labels: INBOX,
            date: 7000,
            subject: "Back from archive",
        }],
    )
    .await;
    g.raw("m5", "archived body").await;
    let r = sync(&g.client(), &store.h, &SyncOptions::default())
        .await
        .unwrap();
    assert_eq!(r.changed_threads, ["t5"]);
    assert_eq!(store.list_threads("INBOX", 10, None).unwrap()[0].id, "t5");
    assert_eq!(g.requests_to("/users/me/threads/t6").await, 0);
}

#[tokio::test]
async fn failing_body_backs_off_and_can_be_fetched_on_demand() {
    let f = Fake::new().await;
    mount_meta(&f, "100").await;
    f.raw("m1", "alpha body").await;
    f.raw_fail("m2").await;
    f.raw("m3", "charlie body").await;
    let (_d, store) = db();
    let r = sync(&f.client(), &store.h, &SyncOptions::default())
        .await
        .unwrap();
    assert_eq!((r.bodies_fetched, r.bodies_failed), (2, 1));
    assert_eq!(store.history_id().unwrap().as_deref(), Some("100"));
    assert!(
        store.get_thread("t2").unwrap().unwrap().messages[0]
            .body
            .is_none()
    );

    // the next pass resumes: nothing is refetched and the failed body is in backoff
    let g = Fake::new().await;
    g.labels().await;
    g.json("history", json!({"historyId": "100"})).await;
    g.raw("m2", "bravo body").await;
    let r = sync(&g.client(), &store.h, &SyncOptions::default())
        .await
        .unwrap();
    assert_eq!((r.bodies_fetched, r.bodies_failed), (0, 0));
    assert_eq!(g.requests_to("/users/me/messages/").await, 0);

    // opening the message fetches it regardless of the schedule
    mail_core::sync::fetch_body_now(&g.client(), &store.h, "m2")
        .await
        .unwrap();
    let t = store.get_thread("t2").unwrap().unwrap();
    assert!(
        t.messages[0]
            .body
            .as_ref()
            .unwrap()
            .text
            .as_deref()
            .unwrap()
            .contains("bravo")
    );
}

#[tokio::test]
async fn offline_body_pass_stops_without_charging_attempts() {
    use mail_core::store::NewMessage;
    let (_d, store) = db();
    let m = |id: &str, date| NewMessage {
        id: id.into(),
        thread_id: "t".into(),
        internal_date: date,
        snippet: String::new(),
        subject: "s".into(),
        from: "a@x.com".into(),
        to: String::new(),
        cc: String::new(),
        date_header: String::new(),
        labels: vec!["INBOX".into()],
    };
    store
        .h
        .with({
            let msgs = [m("m1", 1), m("m2", 2)];
            move |s| s.upsert_thread("t", None, &msgs)
        })
        .await
        .unwrap();
    let dead = mail_core::gmail::GmailClient::with_base_url(
        std::sync::Arc::new(mail_core::auth::StaticToken("t".into())),
        "http://127.0.0.1:1",
    )
    .with_retry(mail_core::gmail::RetryPolicy {
        base_delay: std::time::Duration::from_millis(1),
        max_delay: std::time::Duration::from_millis(2),
        min_total_backoff: std::time::Duration::from_millis(5),
    });
    let r = mail_core::sync::fetch_bodies(&dead, &store.h, 8, 1_000_000)
        .await
        .unwrap();
    assert_eq!(r, (0, 0));
    assert_eq!(store.messages_missing_body(1_000_000).unwrap().len(), 2);
}

#[tokio::test]
async fn timed_out_body_is_charged_and_the_pass_continues() {
    use mail_core::store::NewMessage;
    let f = Fake::new().await;
    f.raw_delayed("slow", "x", std::time::Duration::from_millis(1500))
        .await;
    f.raw("fast", "y").await;
    let (_d, store) = db();
    let m = |id: &str, date| NewMessage {
        id: id.into(),
        thread_id: "t".into(),
        internal_date: date,
        snippet: String::new(),
        subject: "s".into(),
        from: "a@x.com".into(),
        to: String::new(),
        cc: String::new(),
        date_header: String::new(),
        labels: vec!["INBOX".into()],
    };
    let msgs = [m("slow", 2), m("fast", 1)];
    store
        .h
        .with(move |s| s.upsert_thread("t", None, &msgs))
        .await
        .unwrap();
    let client = f
        .client()
        .with_read_timeout(std::time::Duration::from_millis(100));
    // concurrency 1: the slow (newest) message is first, the pass must go on
    let r = mail_core::sync::fetch_bodies(&client, &store.h, 1, 1_000_000)
        .await
        .unwrap();
    assert_eq!(r, (1, 1));
    assert!(
        store.messages_missing_body(1_000_000).unwrap().is_empty(),
        "charged: in backoff"
    );
    assert_eq!(
        store.messages_missing_body(1_000_000 + 400).unwrap(),
        ["slow"]
    );
}

#[tokio::test]
async fn resync_sweep_confirms_unlisted_threads_with_gmail() {
    use mail_core::store::NewMessage;
    let f = Fake::new().await;
    mount_initial(&f, "100").await;
    let (_d, store) = db();
    sync(&f.client(), &store.h, &SyncOptions::default())
        .await
        .unwrap();
    // a local SENT-only thread and an old thread unarchived into INBOX are
    // not in the newer_than listing
    for (tid, mid, labels) in [("tsent", "ms", vec!["SENT"]), ("told", "mo", vec!["INBOX"])] {
        let msgs = [NewMessage {
            id: mid.into(),
            thread_id: tid.into(),
            internal_date: 1,
            snippet: String::new(),
            subject: "s".into(),
            from: "a@x.com".into(),
            to: String::new(),
            cc: String::new(),
            date_header: String::new(),
            labels: labels.iter().map(|l| l.to_string()).collect(),
        }];
        store
            .h
            .with(move |s| s.upsert_thread(tid, None, &msgs))
            .await
            .unwrap();
    }
    let g = Fake::new().await;
    Mock::given(method("GET"))
        .and(path("/users/me/history"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&g.server)
        .await;
    g.profile("me@example.com", "900").await;
    g.labels().await;
    g.inbox_pages(&[&["t1"]]).await; // t1 unchanged (history id 1)
    g.thread(
        "tsent",
        &[Msg {
            id: "ms",
            labels: &["SENT"],
            date: 1,
            subject: "s",
        }],
    )
    .await;
    g.thread(
        "told",
        &[Msg {
            id: "mo",
            labels: INBOX,
            date: 1,
            subject: "s",
        }],
    )
    .await;
    g.thread_404("t2").await;
    g.thread_404("t3").await;
    g.raw("ms", "x").await;
    g.raw("mo", "x").await;
    let r = sync(&g.client(), &store.h, &SyncOptions::default())
        .await
        .unwrap();
    assert_eq!(r.kind, SyncKind::FullResync);
    assert!(store.get_thread("tsent").unwrap().is_some());
    assert!(store.get_thread("told").unwrap().is_some());
    assert!(store.get_thread("t2").unwrap().is_none());
    assert!(store.get_thread("t3").unwrap().is_none());
    assert!(store.get_thread("t1").unwrap().is_some());
    assert_eq!(r.changed_threads, ["t2", "t3", "told", "tsent"]);
}

#[tokio::test]
async fn retry_after_http_date_is_honoured() {
    let g = Fake::new().await;
    let at = (chrono::Utc::now() + chrono::Duration::seconds(2))
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    Mock::given(method("GET"))
        .and(path("/users/me/profile"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", at.as_str()))
        .up_to_n_times(1)
        .mount(&g.server)
        .await;
    g.profile("me@example.com", "7").await;
    let t = std::time::Instant::now();
    g.client().get_profile().await.unwrap();
    assert!(
        t.elapsed() >= std::time::Duration::from_millis(900),
        "{:?}",
        t.elapsed()
    );
}

#[tokio::test]
async fn invalidate_only_drops_the_rejected_token() {
    use mail_core::auth::{ClientSecret, OAuthTokenProvider, TokenProvider};
    let s = Fake::new().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"access_token": "at-1", "expires_in": 3600})),
        )
        .expect(2)
        .mount(&s.server)
        .await;
    let client = ClientSecret::parse(
        format!(
            r#"{{"installed":{{"client_id":"id","client_secret":"sec","token_uri":"{}/token"}}}}"#,
            s.server.uri()
        )
        .as_bytes(),
    )
    .unwrap();
    let p = OAuthTokenProvider::new(client, "refresh".into());
    p.access_token().await.unwrap();
    p.invalidate("some-older-token").await;
    p.access_token().await.unwrap(); // still cached: one request so far
    p.invalidate("at-1").await;
    p.access_token().await.unwrap(); // second request
}

#[tokio::test]
async fn failed_full_resync_keeps_old_mail() {
    let f = Fake::new().await;
    mount_initial(&f, "100").await;
    let (_d, store) = db();
    sync(&f.client(), &store.h, &SyncOptions::default())
        .await
        .unwrap();

    let g = Fake::new().await;
    Mock::given(method("GET"))
        .and(path("/users/me/history"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&g.server)
        .await;
    g.profile("me@example.com", "900").await;
    g.labels().await;
    g.inbox_pages_hid(&[&["t1", "t2", "t3"]], "2").await;
    g.thread_hid(
        "t1",
        &[Msg {
            id: "m1",
            labels: INBOX,
            date: 3000,
            subject: "First",
        }],
        "2",
    )
    .await;
    g.thread_hid(
        "t3",
        &[Msg {
            id: "m3",
            labels: INBOX,
            date: 1000,
            subject: "Third",
        }],
        "2",
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/users/me/threads/t2"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&g.server)
        .await;
    assert!(
        sync(&g.client(), &store.h, &SyncOptions::default())
            .await
            .is_err()
    );
    assert_eq!(store.list_threads("INBOX", 10, None).unwrap().len(), 3);
    assert_eq!(store.history_id().unwrap().as_deref(), Some("100"));
    assert!(!store.search("charlie", 10).unwrap().is_empty());
}

#[tokio::test]
async fn unchanged_threads_are_not_refetched() {
    let f = Fake::new().await;
    mount_initial(&f, "100").await;
    let (_d, store) = db();
    sync(&f.client(), &store.h, &SyncOptions::default())
        .await
        .unwrap();

    // resync with identical thread history ids: only the listing is needed
    let g = Fake::new().await;
    Mock::given(method("GET"))
        .and(path("/users/me/history"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&g.server)
        .await;
    g.profile("me@example.com", "900").await;
    g.labels().await;
    g.inbox_pages(&[&["t1", "t2", "t3"]]).await;
    let r = sync(&g.client(), &store.h, &SyncOptions::default())
        .await
        .unwrap();
    assert_eq!(r.kind, SyncKind::FullResync);
    assert!(r.changed_threads.is_empty() && r.full_reload);
    assert_eq!(g.requests_to("/users/me/threads/").await, 0);
    assert_eq!(store.list_threads("INBOX", 10, None).unwrap().len(), 3);
}

#[tokio::test]
async fn refresh_token_flow_caches_access_token() {
    use mail_core::auth::{ClientSecret, OAuthTokenProvider, TokenProvider};
    let s = Fake::new().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"access_token": "at-1", "expires_in": 3600})),
        )
        .expect(1)
        .mount(&s.server)
        .await;
    let client = ClientSecret::parse(
        format!(
            r#"{{"installed":{{"client_id":"id","client_secret":"sec","token_uri":"{}/token"}}}}"#,
            s.server.uri()
        )
        .as_bytes(),
    )
    .unwrap();
    let p = OAuthTokenProvider::new(client, "refresh".into());
    assert_eq!(p.access_token().await.unwrap(), "at-1");
    assert_eq!(p.access_token().await.unwrap(), "at-1");
}

#[tokio::test]
async fn revoked_refresh_token_is_reported() {
    use mail_core::auth::{ClientSecret, OAuthTokenProvider, TokenProvider};
    let s = Fake::new().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_grant"})))
        .mount(&s.server)
        .await;
    let client = ClientSecret::parse(
        format!(
            r#"{{"installed":{{"client_id":"id","client_secret":"sec","token_uri":"{}/token"}}}}"#,
            s.server.uri()
        )
        .as_bytes(),
    )
    .unwrap();
    let p = OAuthTokenProvider::new(client, "refresh".into());
    let e = p.access_token().await.unwrap_err();
    assert!(e.to_string().contains("rmail login"));
}

#[tokio::test]
async fn panicking_store_job_is_contained() {
    let (_d, store) = db();
    let r = store
        .h
        .with(|_s| -> mail_core::Result<()> { panic!("boom") })
        .await;
    assert!(matches!(r, Err(Error::Internal(_))));
    // the writer is still alive
    store.h.with(|s| s.set_history_id("7")).await.unwrap();
    assert_eq!(store.history_id().unwrap().as_deref(), Some("7"));
}
