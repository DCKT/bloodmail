//! Adversarial review repros against the fake Gmail server. Ported from the
//! reviewer's failing tests; label effects go out as `messages.batchModify`
//! now, so A1/P1 mount that endpoint, and A3 distinguishes the two threads
//! by the request body.

mod fake;

use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use fake::Fake;
use mail_core::Op;
use mail_core::actor::{Core, Event, SyncState};
use mail_core::mime::ParsedMessage;
use mail_core::store::{NewMessage, Store};
use mail_core::sync::SyncOptions;
use serde_json::json;
use wiremock::matchers::{body_partial_json, method, path as wpath};
use wiremock::{Mock, ResponseTemplate};

fn wait_for(rx: &Receiver<Event>, secs: u64, mut pred: impl FnMut(&Event) -> bool) -> Vec<Event> {
    let end = Instant::now() + Duration::from_secs(secs);
    let mut seen = Vec::new();
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(e) => {
                let done = pred(&e);
                seen.push(e);
                if done {
                    return seen;
                }
            }
            Err(_) => break,
        }
    }
    panic!("timed out; saw {seen:?}");
}

type SeedThread<'a> = (&'a str, &'a [(&'static str, i64, &'static [&'static str])]);

async fn setup(threads: &[SeedThread<'_>]) -> (Fake, tempfile::TempDir, PathBuf, Store) {
    let f = Fake::new().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    {
        let mut s = Store::open(&path).unwrap();
        s.set_history_id("100").unwrap();
        for (t, msgs) in threads {
            let nms: Vec<NewMessage> = msgs
                .iter()
                .map(|(id, date, labels)| NewMessage {
                    id: (*id).into(),
                    thread_id: (*t).into(),
                    internal_date: *date,
                    snippet: String::new(),
                    subject: "s".into(),
                    from: "Ann <ann@x.com>".into(),
                    to: "me@x.com".into(),
                    cc: String::new(),
                    date_header: String::new(),
                    labels: labels.iter().map(|l| l.to_string()).collect(),
                })
                .collect();
            s.upsert_thread(t, None, &nms).unwrap();
            for (id, ..) in msgs.iter() {
                s.set_body(
                    id,
                    &ParsedMessage {
                        text: Some("b".into()),
                        ..Default::default()
                    },
                    b"",
                )
                .unwrap();
            }
        }
    }
    let ro = Store::open_readonly(&path).unwrap();
    (f, dir, path, ro)
}

fn labels(ro: &Store, t: &str, m: &str) -> Vec<String> {
    ro.get_thread(t)
        .unwrap()
        .unwrap()
        .messages
        .iter()
        .find(|x| x.id == m)
        .unwrap()
        .labels
        .clone()
}

fn stop(core: &mail_core::actor::CoreHandle, rx: &Receiver<Event>) {
    core.shutdown();
    while rx.recv().is_ok() {}
}

async fn wait_posts(f: &Fake, prefix: &str, n: usize, secs: u64) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while f.posts(prefix).await.len() < n {
        if Instant::now() > end {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    true
}

/// A1: archive from a label view (thread not in INBOX). Gmail changes
/// nothing, so no history record names the thread: the row must still leave
/// at the next pass (which adopts its NULL confirm id), a later remote
/// "move to inbox" must show up locally, and a restart must not re-archive
/// the thread on Gmail.
#[tokio::test(flavor = "multi_thread")]
async fn a1_noop_op_drains_shows_remote_change_and_is_never_resent() {
    let (f, _dir, path, ro) = setup(&[("t1", &[("m1", 10, &["Label_1"])])]).await;
    f.labels().await;
    f.batch_modify().await;
    // pass 1: nothing happened on the server
    Mock::given(method("GET"))
        .and(wpath("/users/me/history"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"historyId": "200"})))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&f.server)
        .await;
    // pass 2+: the thread is moved to the inbox from the phone
    Mock::given(method("GET"))
        .and(wpath("/users/me/history"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "history": [{"labelsAdded": [{"message": {"id": "m1", "threadId": "t1"}, "labelIds": ["INBOX"]}]}],
            "historyId": "300"
        })))
        .with_priority(2)
        .mount(&f.server)
        .await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.apply(vec![Op::Archive {
        thread: "t1".into(),
    }]);
    assert!(wait_posts(&f, "/users/me/messages/batchModify", 1, 10).await);
    tokio::time::sleep(Duration::from_millis(200)).await; // confirm lands
    core.sync_now();
    wait_for(&rx, 10, |e| matches!(e, Event::SyncState(SyncState::Idle)));
    let after_pass1 = ro.pending_count().unwrap();
    core.sync_now();
    wait_for(&rx, 10, |e| matches!(e, Event::SyncState(SyncState::Idle)));
    let local = labels(&ro, "t1", "m1");
    let after_pass2 = ro.pending_count().unwrap();
    stop(&core, &rx);
    // restart: the confirmed row is never re-sent
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    let posts = f.posts("/users/me/messages/batchModify").await;
    stop(&core, &rx);
    assert_eq!(after_pass1, 0, "OpsPending never drains");
    assert!(
        local.contains(&"INBOX".to_string()),
        "remote move to inbox hidden locally"
    );
    assert_eq!(after_pass2, 0);
    assert_eq!(posts.len(), 1, "restart re-archived the thread on Gmail");
}

/// A3: one thread whose send keeps failing with a retryable 503 must not
/// block every other thread's ops; the backing-off row is skipped until due.
#[tokio::test(flavor = "multi_thread")]
async fn a3_head_of_line_blocking() {
    let (f, _dir, path, _ro) = setup(&[
        ("t1", &[("m1", 10, &["INBOX"])]),
        ("t2", &[("m2", 20, &["INBOX"])]),
    ])
    .await;
    // both archives go to batchModify; tell the threads apart by body
    Mock::given(method("POST"))
        .and(wpath("/users/me/messages/batchModify"))
        .and(body_partial_json(json!({"ids": ["m1"]})))
        .respond_with(ResponseTemplate::new(503))
        .mount(&f.server)
        .await;
    Mock::given(method("POST"))
        .and(wpath("/users/me/messages/batchModify"))
        .and(body_partial_json(json!({"ids": ["m2"]})))
        .respond_with(ResponseTemplate::new(200))
        .mount(&f.server)
        .await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        // a roomy limiter: each batchModify attempt costs 50 quota units,
        // and this repro is about scheduling, not quota pacing
        f.client().with_limiter_rate(10_000.0),
        SyncOptions::default(),
    );
    core.apply(vec![Op::Archive {
        thread: "t1".into(),
    }]);
    core.apply(vec![Op::Archive {
        thread: "t2".into(),
    }]);
    // t1 grinds through its retry budget (each attempt costs batchModify
    // quota, so its send takes a while); t2 must not wait for t1's backoff
    let end = Instant::now() + Duration::from_secs(5);
    let mut t2_sent = false;
    while Instant::now() < end {
        if f.posts("/users/me/messages/batchModify")
            .await
            .iter()
            .any(|b| b["ids"] == json!(["m2"]))
        {
            t2_sent = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let bodies = f.posts("/users/me/messages/batchModify").await;
    stop(&core, &rx);
    assert!(
        t2_sent,
        "t2's archive is stuck behind t1's retries: {bodies:?}"
    );
}

/// P1: undo while the op is in flight, then its late success. The undo's
/// inverse is queued behind the in-flight original, so the net effect of
/// the late confirm plus the inverse is exactly "undone".
#[tokio::test(flavor = "multi_thread")]
async fn p1_undo_in_flight_then_late_success() {
    let (f, _dir, path, ro) = setup(&[("t1", &[("m1", 10, &["INBOX", "UNREAD"])])]).await;
    // the original archive is slow; the undo's inverse is fast
    Mock::given(method("POST"))
        .and(wpath("/users/me/messages/batchModify"))
        .and(body_partial_json(
            json!({"ids": ["m1"], "removeLabelIds": ["INBOX"]}),
        ))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(500)))
        .mount(&f.server)
        .await;
    Mock::given(method("POST"))
        .and(wpath("/users/me/messages/batchModify"))
        .and(body_partial_json(
            json!({"ids": ["m1"], "addLabelIds": ["INBOX"]}),
        ))
        .respond_with(ResponseTemplate::new(200))
        .mount(&f.server)
        .await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    let g = core.apply(vec![Op::Archive {
        thread: "t1".into(),
    }]);
    tokio::time::sleep(Duration::from_millis(150)).await;
    core.undo(g);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let during = labels(&ro, "t1", "m1");
    assert_eq!(during, ["INBOX", "UNREAD"], "undo is visible at once");
    assert!(wait_posts(&f, "/users/me/messages/batchModify", 2, 5).await);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let after = labels(&ro, "t1", "m1");
    let pending = ro.pending_count().unwrap();
    stop(&core, &rx);
    assert_eq!(after, ["INBOX", "UNREAD"], "the late success was undone");
    assert_eq!(pending, 2, "the original and the inverse wait for a pass");
}
