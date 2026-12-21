mod fake;

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use fake::{Fake, Msg};
use mail_core::actor::{Core, Event, SyncState};
use mail_core::auth::TokenProvider;
use mail_core::gmail::GmailClient;
use mail_core::store::{NewMessage, Store};
use mail_core::sync::SyncOptions;
use serde_json::json;

const INBOX: &[&str] = &["INBOX"];

fn wait_for(
    rx: &Receiver<Event>,
    secs: u64,
    mut pred: impl FnMut(&Event) -> bool,
) -> Vec<(Instant, Event)> {
    let end = Instant::now() + Duration::from_secs(secs);
    let mut seen = Vec::new();
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(e) => {
                let done = pred(&e);
                seen.push((Instant::now(), e));
                if done {
                    return seen;
                }
            }
            Err(_) => break,
        }
    }
    panic!("timed out; saw {seen:?}");
}

fn is_idle(e: &Event) -> bool {
    matches!(e, Event::SyncState(SyncState::Idle))
}

fn new_message(id: &str, thread: &str) -> NewMessage {
    NewMessage {
        id: id.into(),
        thread_id: thread.into(),
        internal_date: 1,
        snippet: String::new(),
        subject: "s".into(),
        from: "a@x.com".into(),
        to: String::new(),
        cc: String::new(),
        date_header: String::new(),
        labels: vec!["INBOX".into()],
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn core_syncs_emits_batched_events_and_releases_the_lock() {
    let f = Fake::new().await;
    f.profile("me@example.com", "100").await;
    f.labels().await;
    f.inbox_pages(&[&["t1", "t2"], &["t3"]]).await;
    for (t, m) in [("t1", "m1"), ("t2", "m2"), ("t3", "m3")] {
        f.thread(
            t,
            &[Msg {
                id: m,
                labels: INBOX,
                date: 1000,
                subject: "S",
            }],
        )
        .await;
        f.raw(m, "body").await;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.sync_now();
    let seen = wait_for(&rx, 10, is_idle);
    let events: Vec<_> = seen.into_iter().map(|(_, e)| e).collect();
    assert!(matches!(
        events[0],
        Event::SyncState(SyncState::Syncing { .. })
    ));
    let listing = events
        .iter()
        .filter(|e| {
            matches!(
                e,
                Event::SyncState(SyncState::Syncing {
                    phase: mail_core::actor::Phase::Listing
                })
            )
        })
        .count();
    assert_eq!(listing, 1, "Listing is announced once per pass");
    let mut ids: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            Event::ThreadsChanged { ids, .. } => Some(ids.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids, ["t1", "t2", "t3"]);
    let batches = events
        .iter()
        .filter(|e| matches!(e, Event::ThreadsChanged { .. }))
        .count();
    assert!(batches <= 3, "events are batched, got {batches}");

    // the UI reads through its own read-only connection
    let ro = Store::open_readonly(&path).unwrap();
    assert_eq!(ro.list_threads("INBOX", 10, None).unwrap().len(), 3);

    core.shutdown();
    while rx.recv().is_ok() {}
    Store::open(&path).expect("writer lock released after shutdown");
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_body_now_completes_while_a_slow_sync_is_running() {
    let f = Fake::new().await;
    f.profile("me@example.com", "100").await;
    f.labels().await;
    f.inbox_pages(&[&["t1"]]).await;
    f.thread_full(
        "t1",
        &[Msg {
            id: "m1",
            labels: INBOX,
            date: 1000,
            subject: "S",
        }],
        "1",
        Duration::from_millis(1500),
    )
    .await;
    f.raw("m1", "slow sync body").await;
    f.raw("mold", "opened body").await;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    {
        let mut s = Store::open(&path).unwrap();
        s.upsert_thread("told", None, &[new_message("mold", "told")])
            .unwrap();
    }
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    let t0 = Instant::now();
    core.sync_now();
    core.fetch_body_now("mold");
    let seen = wait_for(&rx, 10, is_idle);
    let body_at = seen
        .iter()
        .find(|(_, e)| *e == Event::BodyReady("mold".into()))
        .expect("BodyReady")
        .0;
    let idle_at = seen.last().unwrap().0;
    assert!(body_at < idle_at, "body must be ready before the sync ends");
    assert!(
        body_at - t0 < Duration::from_millis(1000),
        "{:?}",
        body_at - t0
    );
    let ro = Store::open_readonly(&path).unwrap();
    assert!(
        ro.get_thread("told").unwrap().unwrap().messages[0]
            .body
            .is_some()
    );
    core.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn core_polls_in_background_and_refreshes_when_focus_returns() {
    let f = Fake::new().await;
    f.labels().await;
    f.json("history", json!({"historyId": "100"})).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    let store = Store::open(&path).unwrap();
    store.set_history_id("100").unwrap();
    let opts = SyncOptions {
        poll_interval: Duration::from_secs(2),
        ..Default::default()
    };
    let (core, rx) = Core::spawn(store, f.client(), opts);

    // Poll without ever reporting focus.
    wait_for(&rx, 5, is_idle);
    assert_eq!(f.requests_to("/users/me/history").await, 1);

    // Focus sync arrives before the next periodic tick.
    core.set_focused(true);
    wait_for(&rx, 1, is_idle);
    assert_eq!(f.requests_to("/users/me/history").await, 2);

    core.set_focused(false);
    wait_for(&rx, 5, is_idle);
    assert_eq!(f.requests_to("/users/me/history").await, 3);
    assert!(core.shutdown_wait(Duration::from_secs(3)));
}

#[tokio::test(flavor = "multi_thread")]
async fn incremental_arrivals_are_committed_and_do_not_repeat() {
    let f = Fake::new().await;
    f.labels().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    let mut store = Store::open(&path).unwrap();
    store.set_history_id("100").unwrap();
    let mut known = new_message("known", "thread");
    known.labels.push("UNREAD".into());
    store.upsert_thread("thread", None, &[known]).unwrap();
    let (core, rx) = Core::spawn(store, f.client(), SyncOptions::default());
    f.json("history", json!({
        "historyId": "101",
        "history": [{
            "messagesAdded": (["new", "new", "known", "read", "spam", "old", "removed"].map(|id| {
                json!({"message": {"id": id, "threadId": "thread"}})
            })),
            "messagesDeleted": [{"message": {"id": "removed", "threadId": "thread"}}]
        }]
    })).await;
    // Give the fake arrival a timestamp after the actor starts, even if its
    // runtime thread is delayed during test startup.
    let date = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64)
        + 60_000;
    f.thread(
        "thread",
        &[
            Msg {
                id: "new",
                labels: &["INBOX", "UNREAD"],
                date,
                subject: "",
            },
            Msg {
                id: "known",
                labels: &["INBOX", "UNREAD"],
                date,
                subject: "",
            },
            Msg {
                id: "read",
                labels: INBOX,
                date,
                subject: "",
            },
            Msg {
                id: "spam",
                labels: &["INBOX", "UNREAD", "SPAM"],
                date,
                subject: "",
            },
            Msg {
                id: "old",
                labels: &["INBOX", "UNREAD"],
                date: 1,
                subject: "",
            },
        ],
    )
    .await;
    for id in ["new", "known", "read", "spam", "old"] {
        f.raw(id, "").await;
    }
    core.sync_now();
    let events = wait_for(&rx, 10, is_idle);
    assert_eq!(
        events
            .iter()
            .filter_map(|(_, event)| match event {
                Event::NewInboxMail(count) => Some(*count),
                _ => None,
            })
            .collect::<Vec<_>>(),
        [1]
    );
    let read = Store::open_readonly(&path).unwrap();
    assert_eq!(read.history_id().unwrap().as_deref(), Some("101"));
    assert_eq!(
        read.thread_of_message("new").unwrap().as_deref(),
        Some("thread")
    );

    core.sync_now();
    assert!(
        !wait_for(&rx, 10, is_idle)
            .iter()
            .any(|(_, event)| matches!(event, Event::NewInboxMail(_)))
    );
    assert!(core.shutdown_wait(Duration::from_secs(3)));
}

struct NoAuth;
#[async_trait]
impl TokenProvider for NoAuth {
    async fn access_token(&self) -> mail_core::Result<String> {
        Err(mail_core::Error::Auth("revoked".into()))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn auth_failure_and_offline_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let gmail = GmailClient::with_base_url(Arc::new(NoAuth), "http://127.0.0.1:1");
    let (core, rx) = Core::spawn(
        Store::open(&dir.path().join("a.db")).unwrap(),
        gmail,
        SyncOptions::default(),
    );
    core.sync_now();
    let seen = wait_for(&rx, 10, |e| {
        matches!(e, Event::SyncState(SyncState::Error(_)))
    });
    assert!(seen.iter().any(|(_, e)| *e == Event::AuthRequired));
    core.shutdown();

    let dead = GmailClient::with_base_url(
        Arc::new(mail_core::auth::StaticToken("t".into())),
        "http://127.0.0.1:1",
    )
    .with_retry(mail_core::gmail::RetryPolicy {
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(2),
        min_total_backoff: Duration::from_millis(5),
    });
    let (core, rx) = Core::spawn(
        Store::open(&dir.path().join("b.db")).unwrap(),
        dead,
        SyncOptions::default(),
    );
    core.sync_now();
    wait_for(&rx, 10, |e| *e == Event::SyncState(SyncState::Offline));
    core.shutdown();
}

fn seeded_store(path: &std::path::Path, history: bool, msgs: &[(&str, &str, i64)]) {
    let mut s = Store::open(path).unwrap();
    if history {
        s.set_history_id("100").unwrap();
    }
    for (m, t, d) in msgs {
        let mut nm = new_message(m, t);
        nm.internal_date = *d;
        s.upsert_thread(t, None, &[nm]).unwrap();
    }
}

async fn history_ok(f: &Fake) {
    f.labels().await;
    f.json("history", json!({"historyId": "100"})).await;
}

struct PanicOnce(std::sync::atomic::AtomicUsize);
#[async_trait]
impl TokenProvider for PanicOnce {
    async fn access_token(&self) -> mail_core::Result<String> {
        if self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            panic!("injected token provider panic");
        }
        Ok("tok".into())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn panicking_sync_task_reports_an_error_and_core_recovers() {
    let f = Fake::new().await;
    f.profile("me@example.com", "100").await;
    f.labels().await;
    f.inbox_pages(&[&[]]).await;
    let gmail = GmailClient::with_base_url(Arc::new(PanicOnce(Default::default())), f.server.uri());
    let dir = tempfile::tempdir().unwrap();
    let (core, rx) = Core::spawn(
        Store::open(&dir.path().join("m.db")).unwrap(),
        gmail,
        SyncOptions::default(),
    );
    core.sync_now();
    wait_for(&rx, 10, |e| {
        matches!(e, Event::SyncState(SyncState::Error(_)))
    });
    core.sync_now();
    wait_for(&rx, 10, is_idle);
    core.shutdown();
}

fn panicking_parser(raw: &[u8]) -> Option<mail_core::mime::ParsedMessage> {
    if raw.windows(4).any(|w| w == b"boom") {
        panic!("injected parser panic");
    }
    mail_core::mime::parse_raw(raw)
}

#[tokio::test(flavor = "multi_thread")]
async fn parser_panic_is_a_charged_body_failure_and_the_pass_continues() {
    let f = Fake::new().await;
    f.raw("bad", "boom").await;
    f.raw("good", "fine").await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.db");
    seeded_store(&path, false, &[("bad", "t1", 2), ("good", "t2", 1)]);
    let (h, _w) = mail_core::actor::StoreHandle::spawn(Store::open(&path).unwrap());
    let p =
        mail_core::sync::fetch_bodies_with_parser(&f.client(), &h, 1, 1_000_000, panicking_parser)
            .await
            .unwrap();
    assert_eq!((p.fetched, p.failed), (1, 1));
    let ro = Store::open_readonly(&path).unwrap();
    assert!(ro.messages_missing_body(1_000_000).unwrap().is_empty());
    assert_eq!(ro.messages_missing_body(1_000_400).unwrap(), ["bad"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_body_fetches_are_reported() {
    let f = Fake::new().await;
    f.raw_fail("m500").await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/users/me/messages/m404"))
        .respond_with(wiremock::ResponseTemplate::new(404))
        .mount(&f.server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.db");
    seeded_store(
        &path,
        false,
        &[("m500", "t1", 1), ("m404", "t2", 2), ("moff", "t3", 3)],
    );
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.fetch_body_now("m500");
    wait_for(&rx, 10, |e| {
        *e == Event::BodyFailed {
            id: "m500".into(),
            offline: false,
        }
    });
    core.fetch_body_now("m404");
    wait_for(&rx, 10, |e| *e == Event::BodyReady("m404".into()));
    let ro = Store::open_readonly(&path).unwrap();
    let t = ro.get_thread("t2").unwrap().unwrap();
    assert!(
        t.messages[0].body.is_some(),
        "empty body stored for a vanished message"
    );
    core.shutdown();
    while rx.recv().is_ok() {}

    let dead = GmailClient::with_base_url(
        Arc::new(mail_core::auth::StaticToken("t".into())),
        "http://127.0.0.1:1",
    );
    let (core, rx) = Core::spawn(Store::open(&path).unwrap(), dead, SyncOptions::default());
    core.fetch_body_now("moff");
    wait_for(&rx, 10, |e| {
        *e == Event::BodyFailed {
            id: "moff".into(),
            offline: true,
        }
    });
    core.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn polling_continues_while_bodies_download() {
    let f = Fake::new().await;
    f.labels().await;
    f.json(
        "history",
        json!({"history": [{"messagesAdded": [{"message": {"id": "mx", "threadId": "tx"}}]}], "historyId": "100"}),
    )
    .await;
    f.thread(
        "tx",
        &[Msg {
            id: "mx",
            labels: INBOX,
            date: 5,
            subject: "S",
        }],
    )
    .await;
    f.raw_delayed("mx", "x", Duration::from_secs(3)).await;
    f.raw_delayed("slow", "x", Duration::from_secs(3)).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.db");
    seeded_store(&path, true, &[("slow", "ts", 1)]);
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    let t0 = Instant::now();
    core.sync_now();
    wait_for(
        &rx,
        10,
        |e| matches!(e, Event::ThreadsChanged { ids, .. } if ids == &["tx"]),
    );
    core.sync_now(); // a second poll, while the slow body pass is running
    let seen = wait_for(
        &rx,
        10,
        |e| matches!(e, Event::ThreadsChanged { ids, .. } if ids == &["tx"]),
    );
    assert!(seen.last().unwrap().0 - t0 < Duration::from_millis(2500));
    assert!(
        !seen.iter().any(|(_, e)| is_idle(e)),
        "bodies still downloading"
    );
    core.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn auth_error_mid_pass_flushes_pending_events() {
    let f = Fake::new().await;
    history_ok(&f).await;
    f.raw("good", "x").await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/users/me/messages/bad"))
        .respond_with(wiremock::ResponseTemplate::new(401))
        .mount(&f.server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.db");
    seeded_store(&path, true, &[("good", "tg", 2), ("bad", "tb", 1)]);
    let opts = SyncOptions {
        concurrency: 1,
        ..Default::default()
    };
    let (core, rx) = Core::spawn(Store::open(&path).unwrap(), f.client(), opts);
    core.sync_now();
    let seen = wait_for(&rx, 10, |e| *e == Event::AuthRequired);
    assert!(
        seen.iter()
            .any(|(_, e)| matches!(e, Event::ThreadsChanged { ids, .. } if ids == &["tg"])),
        "{seen:?}"
    );
    core.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_requests_for_one_body_download_once() {
    let f = Fake::new().await;
    history_ok(&f).await;
    f.raw_delayed("m1", "x", Duration::from_millis(600)).await;
    f.raw_delayed("m2", "x", Duration::from_millis(600)).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.db");
    seeded_store(&path, true, &[("m1", "t1", 2), ("m2", "t2", 1)]);
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    // two direct requests for m2
    core.fetch_body_now("m2");
    core.fetch_body_now("m2");
    wait_for(&rx, 10, |e| *e == Event::BodyReady("m2".into()));
    wait_for(&rx, 10, |e| *e == Event::BodyReady("m2".into()));
    assert_eq!(f.requests_to("/users/me/messages/m2").await, 1);
    // a request for m1 while the body pass is downloading it
    core.sync_now();
    tokio::time::sleep(Duration::from_millis(250)).await;
    core.fetch_body_now("m1");
    wait_for(&rx, 10, |e| *e == Event::BodyReady("m1".into()));
    assert_eq!(f.requests_to("/users/me/messages/m1").await, 1);
    core.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_is_reported_promptly_with_default_retry_policy() {
    let dir = tempfile::tempdir().unwrap();
    let dead = GmailClient::with_base_url(
        Arc::new(mail_core::auth::StaticToken("t".into())),
        "http://127.0.0.1:1",
    );
    let (core, rx) = Core::spawn(
        Store::open(&dir.path().join("m.db")).unwrap(),
        dead,
        SyncOptions::default(),
    );
    let t0 = Instant::now();
    core.sync_now();
    wait_for(&rx, 20, |e| *e == Event::SyncState(SyncState::Offline));
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    core.shutdown();

    // a network drop in the body pass is Offline too
    let path = dir.path().join("b.db");
    seeded_store(&path, false, &[("m", "t", 1)]);
    let (h, _w) = mail_core::actor::StoreHandle::spawn(Store::open(&path).unwrap());
    let dead = GmailClient::with_base_url(
        Arc::new(mail_core::auth::StaticToken("t".into())),
        "http://127.0.0.1:1",
    );
    let p = mail_core::sync::fetch_bodies_with_parser(
        &dead,
        &h,
        4,
        1_000_000,
        mail_core::mime::parse_raw,
    )
    .await
    .unwrap();
    assert!(p.offline);
    assert_eq!(p.failed, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_with_delivers_events_and_stopped_means_lock_released() {
    let f = Fake::new().await;
    history_ok(&f).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.db");
    seeded_store(&path, true, &[]);
    let log = Arc::new(std::sync::Mutex::new(Vec::<Event>::new()));
    let sink = log.clone();
    let core = Core::spawn_with(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
        move |e| sink.lock().unwrap().push(e),
    );
    core.sync_now();
    tokio::time::sleep(Duration::from_millis(500)).await;
    core.shutdown();
    let end = Instant::now() + Duration::from_secs(5);
    while !log.lock().unwrap().contains(&Event::Stopped) {
        assert!(Instant::now() < end, "no Stopped event");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(log.lock().unwrap().last(), Some(&Event::Stopped));
    Store::open(&path).expect("lock is free at Stopped");
}

async fn once(f: &Fake, p: &str, body: serde_json::Value) {
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path(format!("/users/me/{p}")))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(body))
        .up_to_n_times(1)
        .mount(&f.server)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn metadata_error_is_not_wiped_by_idle_when_bodies_finish() {
    let f = Fake::new().await;
    f.labels().await;
    once(&f, "history", json!({"historyId": "100"})).await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/users/me/history"))
        .respond_with(wiremock::ResponseTemplate::new(500))
        .mount(&f.server)
        .await;
    f.raw_delayed("m1", "x", Duration::from_millis(1200)).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.db");
    seeded_store(&path, true, &[("m1", "t1", 1)]);
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.sync_now();
    wait_for(&rx, 10, |e| {
        *e == Event::SyncState(SyncState::Syncing {
            phase: mail_core::actor::Phase::Bodies,
        })
    });
    core.sync_now(); // fails while the body pass is still running
    wait_for(&rx, 10, |e| {
        matches!(e, Event::SyncState(SyncState::Error(_)))
    });
    tokio::time::sleep(Duration::from_millis(1800)).await;
    let mut states = Vec::new();
    while let Ok(e) = rx.try_recv() {
        if let Event::SyncState(s) = e {
            states.push(s);
        }
    }
    assert!(!states.contains(&SyncState::Idle), "{states:?}");
    assert!(
        matches!(states.last(), Some(SyncState::Error(_))),
        "{states:?}"
    );
    core.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn mail_synced_during_a_body_pass_gets_its_body_without_another_poll() {
    let f = Fake::new().await;
    f.labels().await;
    once(&f, "history", json!({"historyId": "100"})).await;
    f.json(
        "history",
        json!({"history": [{"messagesAdded": [{"message": {"id": "mx", "threadId": "tx"}}]}], "historyId": "101"}),
    )
    .await;
    f.thread(
        "tx",
        &[Msg {
            id: "mx",
            labels: INBOX,
            date: 9,
            subject: "S",
        }],
    )
    .await;
    f.raw("mx", "new mail").await;
    f.raw_delayed("m1", "x", Duration::from_millis(1000)).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.db");
    seeded_store(&path, true, &[("m1", "t1", 1)]);
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.sync_now();
    tokio::time::sleep(Duration::from_millis(250)).await;
    core.sync_now(); // mx arrives while m1's body downloads
    wait_for(&rx, 10, is_idle);
    let ro = Store::open_readonly(&path).unwrap();
    let t = ro.get_thread("tx").unwrap().unwrap();
    assert!(
        t.messages[0].body.is_some(),
        "body fetched by the follow-up pass"
    );
    assert!(
        ro.get_thread("t1").unwrap().unwrap().messages[0]
            .body
            .is_some()
    );
    core.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_body_now_for_an_unknown_message_fails() {
    let f = Fake::new().await;
    let dir = tempfile::tempdir().unwrap();
    let (core, rx) = Core::spawn(
        Store::open(&dir.path().join("m.db")).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.fetch_body_now("ghost");
    wait_for(&rx, 10, |e| {
        *e == Event::BodyFailed {
            id: "ghost".into(),
            offline: false,
        }
    });
    core.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_wait_returns_once_the_lock_is_released() {
    let f = Fake::new().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    let (core, _rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    let c = core.clone();
    let stopped = tokio::task::spawn_blocking(move || c.shutdown_wait(Duration::from_secs(10)))
        .await
        .unwrap();
    assert!(stopped);
    // The lock is free again, and a second wait returns at once.
    drop(Store::open(&path).expect("lock released"));
    assert!(core.shutdown_wait(Duration::from_millis(1)));
}
