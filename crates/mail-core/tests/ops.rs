//! M2 slice A: optimistic write operations against the fake Gmail server,
//! under the review rules: explicit op states, batchModify label sends,
//! delta-based undo with a window, per-thread scheduling, 404-moot,
//! and confirmed rows that never re-send.

mod fake;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use fake::{Fake, Msg};
use mail_core::actor::{Core, Event, SyncState};
use mail_core::auth::TokenProvider;
use mail_core::gmail::{GmailClient, RetryPolicy};
use mail_core::mime::ParsedMessage;
use mail_core::store::{NewMessage, Store};
use mail_core::sync::SyncOptions;
use mail_core::{GroupId, Op};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use wiremock::matchers::{body_partial_json, method, path as wpath};
use wiremock::{Mock, ResponseTemplate};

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

async fn wait_posts(f: &Fake, prefix: &str, n: usize) {
    let end = Instant::now() + Duration::from_secs(10);
    while f.posts(prefix).await.len() < n {
        assert!(
            Instant::now() < end,
            "no {n} posts to {prefix}: {:?}",
            f.posts(prefix).await
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Seeds a database with threads of (message id, date, labels) and leaves a
/// read-only connection open for assertions.
type SeedThread<'a> = (&'a str, &'a [(&'a str, i64, &'a [&'a str])]);

async fn setup(
    history: bool,
    threads: &[SeedThread<'_>],
) -> (Fake, tempfile::TempDir, PathBuf, Store) {
    let f = Fake::new().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    {
        let mut s = Store::open(&path).unwrap();
        if history {
            s.set_history_id("100").unwrap();
        }
        for (t, msgs) in threads {
            let nms: Vec<NewMessage> = msgs
                .iter()
                .map(|(id, date, labels)| NewMessage {
                    id: (*id).into(),
                    thread_id: (*t).into(),
                    internal_date: *date,
                    snippet: format!("snippet {id}"),
                    subject: format!("Subject {t}"),
                    from: "Ann <ann@example.com>".into(),
                    to: "me@example.com".into(),
                    cc: String::new(),
                    date_header: String::new(),
                    labels: labels.iter().map(|l| l.to_string()).collect(),
                })
                .collect();
            s.upsert_thread(t, None, &nms).unwrap();
            // pre-stored bodies keep the sync's body pass out of the test
            for (id, ..) in msgs.iter() {
                s.set_body(
                    id,
                    &ParsedMessage {
                        text: Some(format!("body {id}")),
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

fn labels(ro: &Store, thread: &str, msg: &str) -> Vec<String> {
    ro.get_thread(thread)
        .unwrap()
        .unwrap_or_else(|| panic!("thread {thread} missing"))
        .messages
        .iter()
        .find(|m| m.id == msg)
        .unwrap_or_else(|| panic!("message {msg} missing"))
        .labels
        .clone()
}

fn stop(core: &mail_core::actor::CoreHandle, rx: &Receiver<Event>) {
    core.shutdown();
    while rx.recv().is_ok() {}
}

fn msgs_1(labels: &'static [&'static str]) -> Vec<Msg> {
    vec![Msg {
        id: "m1",
        labels,
        date: 10,
        subject: "S",
    }]
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_is_optimistic_sends_batch_modify_and_drains_after_a_pass() {
    let (f, _dir, path, ro) = setup(
        true,
        &[(
            "t1",
            &[("m1", 10, &["INBOX", "UNREAD"]), ("m2", 20, &["INBOX"])],
        )],
    )
    .await;
    f.labels().await;
    f.batch_modify().await;
    f.json("history", json!({"historyId": "200"})).await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    let g = core.apply(vec![Op::Archive {
        thread: "t1".into(),
    }]);
    assert_eq!(g, GroupId(1));
    // optimistic: INBOX is gone from every message the moment apply returns
    wait_for(
        &rx,
        10,
        |e| matches!(&e, Event::ThreadsChanged { ids, .. } if ids == &["t1".to_string()]),
    );
    wait_for(&rx, 10, |e| *e == Event::OpsPending(1));
    assert_eq!(labels(&ro, "t1", "m1"), ["UNREAD"]);
    assert_eq!(labels(&ro, "t1", "m2"), Vec::<String>::new());
    // label effects go out as one batchModify over the ids recorded at apply
    wait_posts(&f, "/users/me/messages/batchModify", 1).await;
    let posts = f.posts("/users/me/messages/batchModify").await;
    assert_eq!(posts[0]["ids"], json!(["m1", "m2"]));
    assert_eq!(posts[0]["removeLabelIds"], json!(["INBOX"]));
    // the confirm carries no history id: the next pass adopts its id and
    // the row leaves; OpsPending reaches 0
    core.sync_now();
    wait_for(&rx, 10, |e| *e == Event::OpsPending(0));
    assert_eq!(ro.pending_count().unwrap(), 0);
    assert_eq!(labels(&ro, "t1", "m1"), ["UNREAD"]);
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn undo_from_the_app_reverts_by_delta_and_answers_undone() {
    let (f, _dir, path, ro) = setup(
        false,
        &[(
            "t1",
            &[("m1", 10, &["INBOX", "UNREAD"]), ("m2", 20, &["INBOX"])],
        )],
    )
    .await;
    f.batch_modify().await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    let g = core.apply(vec![Op::Archive {
        thread: "t1".into(),
    }]);
    wait_for(&rx, 10, |e| *e == Event::OpsPending(1));
    wait_posts(&f, "/users/me/messages/batchModify", 1).await; // sent
    // `undoable` is a read-only answer the app can show a toast from
    assert!(ro.undoable(g.0));
    core.undo(g);
    wait_for(
        &rx,
        10,
        |e| matches!(&e, Event::Undone { group, ok: true } if *group == g),
    );
    assert_eq!(
        labels(&ro, "t1", "m1"),
        ["INBOX", "UNREAD"],
        "reverted by delta"
    );
    assert_eq!(labels(&ro, "t1", "m2"), ["INBOX"]);
    // the queued inverse is one batchModify adding the removed labels back
    wait_posts(&f, "/users/me/messages/batchModify", 2).await;
    let posts = f.posts("/users/me/messages/batchModify").await;
    assert_eq!(posts[1]["ids"], json!(["m1", "m2"]));
    assert_eq!(posts[1]["addLabelIds"], json!(["INBOX"]));
    // a second undo of the same group says so
    core.undo(g);
    wait_for(
        &rx,
        10,
        |e| matches!(&e, Event::Undone { group, ok: false } if *group == g),
    );
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn op_move_to_inbox_sends_add_inbox() {
    let (f, _dir, path, ro) = setup(false, &[("t1", &[("m1", 10, &["UNREAD"])])]).await;
    f.batch_modify().await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.apply(vec![Op::MoveToInbox {
        thread: "t1".into(),
    }]);
    wait_for(
        &rx,
        10,
        |e| matches!(&e, Event::ThreadsChanged { ids, .. } if ids == &["t1".to_string()]),
    );
    assert_eq!(labels(&ro, "t1", "m1"), ["INBOX", "UNREAD"]);
    wait_posts(&f, "/users/me/messages/batchModify", 1).await;
    let posts = f.posts("/users/me/messages/batchModify").await;
    assert_eq!(posts[0]["addLabelIds"], json!(["INBOX"]));
    assert_eq!(posts[0]["removeLabelIds"], json!([]));
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn op_trash_sends_threads_trash_and_drops_inbox() {
    let (f, _dir, path, ro) = setup(false, &[("t1", &[("m1", 10, &["INBOX", "UNREAD"])])]).await;
    f.thread_trash("t1", &msgs_1(&["TRASH", "UNREAD"]), Duration::ZERO)
        .await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.apply(vec![Op::Trash {
        thread: "t1".into(),
    }]);
    wait_for(
        &rx,
        10,
        |e| matches!(&e, Event::ThreadsChanged { ids, .. } if ids == &["t1".to_string()]),
    );
    // Gmail drops INBOX on trash; so does the local effect
    assert_eq!(labels(&ro, "t1", "m1"), ["TRASH", "UNREAD"]);
    wait_posts(&f, "/users/me/threads/t1/trash", 1).await;
    assert!(
        f.posts("/users/me/threads/t1/trash").await[0]
            .as_object()
            .unwrap()
            .is_empty()
    );
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn op_untrash_sends_threads_untrash() {
    let (f, _dir, path, ro) = setup(false, &[("t1", &[("m1", 10, &["TRASH", "UNREAD"])])]).await;
    f.thread_untrash("t1", &msgs_1(&["UNREAD"]), Duration::ZERO)
        .await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.apply(vec![Op::Untrash {
        thread: "t1".into(),
    }]);
    wait_for(
        &rx,
        10,
        |e| matches!(&e, Event::ThreadsChanged { ids, .. } if ids == &["t1".to_string()]),
    );
    assert_eq!(labels(&ro, "t1", "m1"), ["UNREAD"]);
    wait_posts(&f, "/users/me/threads/t1/untrash", 1).await;
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn op_spam_sends_add_spam_remove_inbox() {
    let (f, _dir, path, ro) = setup(false, &[("t1", &[("m1", 10, &["INBOX", "UNREAD"])])]).await;
    f.thread_modify("t1", &msgs_1(&["SPAM", "UNREAD"]), Duration::ZERO)
        .await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.apply(vec![Op::Spam {
        thread: "t1".into(),
    }]);
    wait_for(
        &rx,
        10,
        |e| matches!(&e, Event::ThreadsChanged { ids, .. } if ids == &["t1".to_string()]),
    );
    assert_eq!(labels(&ro, "t1", "m1"), ["SPAM", "UNREAD"]);
    wait_posts(&f, "/users/me/threads/t1/modify", 1).await;
    let posts = f.posts("/users/me/threads/t1/modify").await;
    assert_eq!(posts[0]["addLabelIds"], json!(["SPAM"]));
    assert_eq!(posts[0]["removeLabelIds"], json!(["INBOX"]));
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn op_not_spam_removes_spam_and_restores_inbox() {
    let (f, _dir, path, ro) = setup(false, &[("t1", &[("m1", 10, &["SPAM", "UNREAD"])])]).await;
    f.thread_modify("t1", &msgs_1(&["INBOX", "UNREAD"]), Duration::ZERO)
        .await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.apply(vec![Op::NotSpam {
        thread: "t1".into(),
    }]);
    wait_for(
        &rx,
        10,
        |e| matches!(&e, Event::ThreadsChanged { ids, .. } if ids == &["t1".to_string()]),
    );
    assert_eq!(labels(&ro, "t1", "m1"), ["INBOX", "UNREAD"]);
    wait_posts(&f, "/users/me/threads/t1/modify", 1).await;
    let posts = f.posts("/users/me/threads/t1/modify").await;
    assert_eq!(posts[0]["addLabelIds"], json!(["INBOX"]));
    assert_eq!(posts[0]["removeLabelIds"], json!(["SPAM"]));
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn op_star_goes_to_the_last_visible_message_only() {
    let (f, _dir, path, ro) = setup(
        false,
        &[(
            "t1",
            &[("m1", 10, &["INBOX", "UNREAD"]), ("m2", 20, &["INBOX"])],
        )],
    )
    .await;
    f.message_modify("m2", "t1", &["INBOX", "STARRED"], Duration::ZERO)
        .await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.apply(vec![Op::Star {
        thread: "t1".into(),
    }]);
    wait_for(
        &rx,
        10,
        |e| matches!(&e, Event::ThreadsChanged { ids, .. } if ids == &["t1".to_string()]),
    );
    assert_eq!(labels(&ro, "t1", "m1"), ["INBOX", "UNREAD"]);
    assert_eq!(labels(&ro, "t1", "m2"), ["INBOX", "STARRED"]);
    wait_posts(&f, "/users/me/messages/m2/modify", 1).await;
    let posts = f.posts("/users/me/messages/m2/modify").await;
    assert_eq!(posts[0]["addLabelIds"], json!(["STARRED"]));
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn op_unstar_removes_starred_from_the_whole_thread() {
    let (f, _dir, path, ro) = setup(
        false,
        &[(
            "t1",
            &[
                ("m1", 10, &["INBOX", "STARRED"]),
                ("m2", 20, &["INBOX", "STARRED"]),
            ],
        )],
    )
    .await;
    f.batch_modify().await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.apply(vec![Op::Unstar {
        thread: "t1".into(),
    }]);
    wait_for(
        &rx,
        10,
        |e| matches!(&e, Event::ThreadsChanged { ids, .. } if ids == &["t1".to_string()]),
    );
    assert_eq!(labels(&ro, "t1", "m1"), ["INBOX"]);
    assert_eq!(labels(&ro, "t1", "m2"), ["INBOX"]);
    wait_posts(&f, "/users/me/messages/batchModify", 1).await;
    let posts = f.posts("/users/me/messages/batchModify").await;
    assert_eq!(posts[0]["removeLabelIds"], json!(["STARRED"]));
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn op_read_removes_unread_from_the_whole_thread() {
    let (f, _dir, path, ro) = setup(
        false,
        &[(
            "t1",
            &[
                ("m1", 10, &["INBOX", "UNREAD"]),
                ("m2", 20, &["INBOX", "UNREAD"]),
            ],
        )],
    )
    .await;
    f.batch_modify().await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.apply(vec![Op::Read {
        thread: "t1".into(),
    }]);
    wait_for(
        &rx,
        10,
        |e| matches!(&e, Event::ThreadsChanged { ids, .. } if ids == &["t1".to_string()]),
    );
    assert_eq!(labels(&ro, "t1", "m1"), ["INBOX"]);
    assert_eq!(labels(&ro, "t1", "m2"), ["INBOX"]);
    wait_posts(&f, "/users/me/messages/batchModify", 1).await;
    let posts = f.posts("/users/me/messages/batchModify").await;
    assert_eq!(posts[0]["removeLabelIds"], json!(["UNREAD"]));
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn op_unread_marks_only_the_last_visible_message() {
    let (f, _dir, path, ro) = setup(
        false,
        &[("t1", &[("m1", 10, &["INBOX"]), ("m2", 20, &["INBOX"])])],
    )
    .await;
    f.message_modify("m2", "t1", &["INBOX", "UNREAD"], Duration::ZERO)
        .await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.apply(vec![Op::Unread {
        thread: "t1".into(),
    }]);
    wait_for(
        &rx,
        10,
        |e| matches!(&e, Event::ThreadsChanged { ids, .. } if ids == &["t1".to_string()]),
    );
    assert_eq!(labels(&ro, "t1", "m1"), ["INBOX"]);
    assert_eq!(labels(&ro, "t1", "m2"), ["INBOX", "UNREAD"]);
    assert_eq!(
        ro.get_thread("t1").unwrap().unwrap().summary.unread_count,
        1
    );
    wait_posts(&f, "/users/me/messages/m2/modify", 1).await;
    let posts = f.posts("/users/me/messages/m2/modify").await;
    assert_eq!(posts[0]["addLabelIds"], json!(["UNREAD"]));
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn op_add_label_and_remove_label_use_batch_modify() {
    let (f, _dir, path, ro) = setup(false, &[("t1", &[("m1", 10, &["INBOX"])])]).await;
    f.batch_modify().await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.apply(vec![Op::AddLabel {
        thread: "t1".into(),
        label: "Label_1".into(),
    }]);
    wait_for(
        &rx,
        10,
        |e| matches!(&e, Event::ThreadsChanged { ids, .. } if ids == &["t1".to_string()]),
    );
    assert_eq!(labels(&ro, "t1", "m1"), ["INBOX", "Label_1"]);
    wait_posts(&f, "/users/me/messages/batchModify", 1).await;
    assert_eq!(
        f.posts("/users/me/messages/batchModify").await[0]["addLabelIds"],
        json!(["Label_1"])
    );
    // Wiremock records the request before the writer commits the confirmation.
    // Leave the confirmed row in SQLite to verify that restart skips it.
    let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let state: String = db
            .query_row("SELECT state FROM pending_ops", [], |row| row.get(0))
            .unwrap();
        if state == "confirmed" {
            break;
        }
        assert!(Instant::now() < deadline, "add label stuck in {state}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    stop(&core, &rx);

    let f2 = Fake::new().await;
    f2.batch_modify().await;
    let (core2, rx2) = Core::spawn(
        Store::open(&path).unwrap(),
        f2.client(),
        SyncOptions::default(),
    );
    core2.apply(vec![Op::RemoveLabel {
        thread: "t1".into(),
        label: "Label_1".into(),
    }]);
    wait_for(
        &rx2,
        10,
        |e| matches!(&e, Event::ThreadsChanged { ids, .. } if ids == &["t1".to_string()]),
    );
    assert_eq!(labels(&ro, "t1", "m1"), ["INBOX"]);
    wait_posts(&f2, "/users/me/messages/batchModify", 1).await;
    assert_eq!(
        f2.posts("/users/me/messages/batchModify").await[0]["removeLabelIds"],
        json!(["Label_1"])
    );
    stop(&core2, &rx2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_label_is_refused_at_apply_with_opfailed() {
    let (f, _dir, path, ro) = setup(false, &[("t1", &[("m1", 10, &["INBOX"])])]).await;
    f.labels().await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    let g = core.apply(vec![Op::AddLabel {
        thread: "t1".into(),
        label: "SENT".into(),
    }]);
    let seen = wait_for(
        &rx,
        10,
        |e| matches!(&e, Event::OpFailed { group, thread, .. } if *group == g && thread == "t1"),
    );
    let reason = seen
        .iter()
        .find_map(|(_, e)| match e {
            Event::OpFailed { reason, .. } => Some(reason.clone()),
            _ => None,
        })
        .unwrap();
    assert!(reason.contains("cannot be applied"), "{reason}");
    assert_eq!(labels(&ro, "t1", "m1"), ["INBOX"], "nothing was applied");
    assert_eq!(ro.pending_count().unwrap(), 0, "nothing was sent");
    assert_eq!(f.posts("/users/me/").await.len(), 0);
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_over_several_threads_sends_every_op() {
    let (f, _dir, path, ro) = setup(
        false,
        &[
            ("t1", &[("m1", 10, &["INBOX", "UNREAD"])]),
            ("t2", &[("m2", 20, &["INBOX", "UNREAD"])]),
            ("t3", &[("m3", 30, &["INBOX", "UNREAD"])]),
        ],
    )
    .await;
    f.batch_modify().await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    let g = core.apply(vec![
        Op::Archive {
            thread: "t1".into(),
        },
        Op::Archive {
            thread: "t2".into(),
        },
        Op::Archive {
            thread: "t3".into(),
        },
    ]);
    wait_for(&rx, 10, |e| {
        matches!(&e, Event::ThreadsChanged { ids, .. }
            if ids == &["t1".to_string(), "t2".to_string(), "t3".to_string()])
    });
    wait_for(&rx, 10, |e| *e == Event::OpsPending(3));
    wait_posts(&f, "/users/me/messages/batchModify", 3).await;
    assert!(g.0 > 0);
    assert_eq!(ro.pending_count().unwrap(), 3);
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn ops_on_one_thread_are_sent_in_order() {
    let (f, _dir, path, ro) = setup(false, &[("t1", &[("m1", 10, &["INBOX", "UNREAD"])])]).await;
    f.batch_modify().await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.apply(vec![Op::Archive {
        thread: "t1".into(),
    }]);
    core.apply(vec![Op::AddLabel {
        thread: "t1".into(),
        label: "Label_1".into(),
    }]);
    wait_for(&rx, 10, |e| *e == Event::OpsPending(2));
    wait_posts(&f, "/users/me/messages/batchModify", 2).await;
    let posts = f.posts("/users/me/messages/batchModify").await;
    assert_eq!(posts[0]["removeLabelIds"], json!(["INBOX"]));
    assert_eq!(posts[1]["addLabelIds"], json!(["Label_1"]));
    assert_eq!(labels(&ro, "t1", "m1"), ["Label_1", "UNREAD"]);
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_ops_survive_a_restart_and_sync_drains_the_queue() {
    // phase 1: offline, ops queue up and are applied optimistically
    let (f, _dir, path, ro) = setup(
        true,
        &[
            ("t1", &[("m1", 10, &["INBOX", "UNREAD"])]),
            ("t2", &[("m2", 20, &["INBOX", "UNREAD"])]),
        ],
    )
    .await;
    let dead = GmailClient::with_base_url(
        Arc::new(mail_core::auth::StaticToken("t".into())),
        "http://127.0.0.1:1",
    )
    .with_retry(RetryPolicy {
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(2),
        min_total_backoff: Duration::from_millis(5),
    });
    let (core, rx) = Core::spawn(Store::open(&path).unwrap(), dead, SyncOptions::default());
    let g1 = core.apply(vec![
        Op::Archive {
            thread: "t1".into(),
        },
        Op::Archive {
            thread: "t2".into(),
        },
    ]);
    wait_for(&rx, 10, |e| *e == Event::OpsPending(2));
    assert_eq!(labels(&ro, "t1", "m1"), ["UNREAD"]);
    assert_eq!(labels(&ro, "t2", "m2"), ["UNREAD"]);
    assert_eq!(ro.pending_count().unwrap(), 2);
    stop(&core, &rx);
    // the queue survives the restart
    assert_eq!(ro.pending_count().unwrap(), 2);

    // phase 2: back online with a fresh core over the same database
    f.labels().await;
    f.batch_modify().await;
    f.json("history", json!({"historyId": "300"})).await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    // the queue is announced at startup and drains without a new apply
    wait_for(&rx, 10, |e| *e == Event::OpsPending(2));
    wait_posts(&f, "/users/me/messages/batchModify", 2).await;
    core.sync_now();
    wait_for(&rx, 10, |e| *e == Event::OpsPending(0));
    assert_eq!(ro.pending_count().unwrap(), 0);
    assert_eq!(labels(&ro, "t1", "m1"), ["UNREAD"]);
    assert_eq!(labels(&ro, "t2", "m2"), ["UNREAD"]);
    // group ids never rewind across restarts
    let g2 = core.apply(vec![Op::Archive {
        thread: "t1".into(),
    }]);
    assert!(g2.0 > g1.0);
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_permanent_failure_reverts_and_emits_opfailed() {
    let (f, _dir, path, ro) = setup(false, &[("t1", &[("m1", 10, &["INBOX", "UNREAD"])])]).await;
    f.op_fail("messages/batchModify", 400).await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    let g = core.apply(vec![Op::Archive {
        thread: "t1".into(),
    }]);
    let seen = wait_for(&rx, 10, |e| {
        matches!(e, Event::OpFailed { group, thread, .. }
            if *group == g && thread == "t1")
    });
    let reason = seen
        .iter()
        .find_map(|(_, e)| match e {
            Event::OpFailed { reason, .. } => Some(reason.clone()),
            _ => None,
        })
        .unwrap();
    assert!(reason.contains("400"), "{reason}");
    // reverted locally from the recorded previous labels
    assert_eq!(labels(&ro, "t1", "m1"), ["INBOX", "UNREAD"]);
    assert_eq!(ro.pending_count().unwrap(), 0);
    assert!(
        seen.iter().any(
            |(_, e)| matches!(e, Event::ThreadsChanged { ids, .. } if ids == &["t1".to_string()])
        ),
        "the revert is a re-read hint too: {seen:?}"
    );
    wait_for(&rx, 10, |e| *e == Event::OpsPending(0));
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_404_write_is_moot_no_failure_notice() {
    let (f, _dir, path, ro) = setup(false, &[("t1", &[("m1", 10, &["INBOX", "UNREAD"])])]).await;
    f.op_fail("messages/batchModify", 404).await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    let g = core.apply(vec![Op::Archive {
        thread: "t1".into(),
    }]);
    // the row drops with a re-read hint and no OpFailed
    wait_for(
        &rx,
        10,
        |e| matches!(&e, Event::ThreadsChanged { ids, .. } if ids == &["t1".to_string()]),
    );
    wait_for(&rx, 10, |e| *e == Event::OpsPending(0));
    assert_eq!(ro.pending_count().unwrap(), 0);
    let mut any_failed = false;
    while let Ok(e) = rx.try_recv() {
        any_failed |= matches!(e, Event::OpFailed { group, .. } if group == g);
    }
    assert!(!any_failed, "a 404 is moot, not a failure");
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn undo_before_send_reverts_without_calling_gmail() {
    let (f, _dir, path, ro) = setup(
        false,
        &[
            ("t1", &[("m1", 10, &["INBOX", "UNREAD"])]),
            ("t2", &[("m2", 20, &["INBOX", "UNREAD"])]),
        ],
    )
    .await;
    // t1's send is slow: the sender is busy with it while t2 is undone
    Mock::given(method("POST"))
        .and(wpath("/users/me/messages/batchModify"))
        .and(body_partial_json(json!({"ids": ["m1"]})))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(400)))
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
        f.client(),
        SyncOptions::default(),
    );
    core.apply(vec![Op::Archive {
        thread: "t1".into(),
    }]);
    let g2 = core.apply(vec![Op::Archive {
        thread: "t2".into(),
    }]);
    wait_for(&rx, 10, |e| *e == Event::OpsPending(2));
    tokio::time::sleep(Duration::from_millis(100)).await; // t1 is in flight
    core.undo(g2);
    wait_for(
        &rx,
        10,
        |e| matches!(&e, Event::Undone { group, ok: true } if *group == g2),
    );
    // t2 is back, and nothing was ever sent for it
    assert_eq!(labels(&ro, "t2", "m2"), ["INBOX", "UNREAD"]);
    wait_posts(&f, "/users/me/messages/batchModify", 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let bodies = f.posts("/users/me/messages/batchModify").await;
    assert!(
        bodies.iter().all(|b| b["ids"] == json!(["m1"])),
        "the cancelled op never reached Gmail: {bodies:?}"
    );
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn sync_arriving_with_an_op_pending_never_shows_it_undone() {
    let (f, _dir, path, ro) = setup(true, &[("t1", &[("m1", 10, &["INBOX", "UNREAD"])])]).await;
    // the op's send is slow, so a sync pass runs while it is in flight
    Mock::given(method("POST"))
        .and(wpath("/users/me/messages/batchModify"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(500)))
        .mount(&f.server)
        .await;
    // the history event is a stale server write: the server had not seen the
    // archive yet, and someone read the thread remotely
    f.labels().await;
    f.json(
        "history",
        json!({
            "history": [
                {"labelsRemoved": [{"message": {"id": "m1", "threadId": "t1"}, "labelIds": ["UNREAD"]}]}
            ],
            "historyId": "200"
        }),
    )
    .await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.apply(vec![Op::Archive {
        thread: "t1".into(),
    }]);
    wait_for(&rx, 10, |e| *e == Event::OpsPending(1));
    tokio::time::sleep(Duration::from_millis(100)).await; // the send is in flight
    core.sync_now();
    wait_for(
        &rx,
        10,
        |e| matches!(&e, Event::ThreadsChanged { ids, .. } if ids == &["t1".to_string()]),
    );
    // the pending archive is still applied on top of the fresh server state
    assert_eq!(labels(&ro, "t1", "m1"), Vec::<String>::new());
    assert_eq!(ro.pending_count().unwrap(), 1);
    wait_posts(&f, "/users/me/messages/batchModify", 1).await;
    // the confirm lands blind (empty body) and the local state stays applied
    assert_eq!(labels(&ro, "t1", "m1"), Vec::<String>::new());
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_op_retries_5xx_through_the_senders_own_requeue() {
    let (f, _dir, path, ro) = setup(false, &[("t1", &[("m1", 10, &["INBOX", "UNREAD"])])]).await;
    // the sender's own requeue path: each 503 here costs the client nothing
    // (a roomy limiter), so every retry is one post and the sender requeues
    // between them
    Mock::given(method("POST"))
        .and(wpath("/users/me/messages/batchModify"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(2)
        .mount(&f.server)
        .await;
    Mock::given(method("POST"))
        .and(wpath("/users/me/messages/batchModify"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&f.server)
        .await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client().with_limiter_rate(10_000.0),
        SyncOptions::default(),
    );
    core.apply(vec![Op::Archive {
        thread: "t1".into(),
    }]);
    wait_for(&rx, 10, |e| *e == Event::OpsPending(1));
    // three posts: two refused, one through
    wait_posts(&f, "/users/me/messages/batchModify", 3).await;
    tokio::time::sleep(Duration::from_millis(700)).await; // backoff 500ms
    assert_eq!(labels(&ro, "t1", "m1"), ["UNREAD"], "applied and confirmed");
    stop(&core, &rx);
}

struct NoAuth;
#[async_trait]
impl TokenProvider for NoAuth {
    async fn access_token(&self) -> mail_core::Result<String> {
        Err(mail_core::Error::Auth("revoked".into()))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_auth_dead_end_reports_once_and_keeps_the_op_queued() {
    let (f, _dir, path, ro) = setup(false, &[("t1", &[("m1", 10, &["INBOX", "UNREAD"])])]).await;
    let gmail = GmailClient::with_base_url(Arc::new(NoAuth), f.server.uri());
    let (core, rx) = Core::spawn(Store::open(&path).unwrap(), gmail, SyncOptions::default());
    core.apply(vec![Op::Archive {
        thread: "t1".into(),
    }]);
    let seen = wait_for(&rx, 10, |e| *e == Event::AuthRequired);
    // one notification per transition into the dead state: 2 s of retries
    let end = Instant::now() + Duration::from_secs(2);
    let mut extra = 0;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        if let Ok(Event::AuthRequired) = rx.recv_timeout(left.min(Duration::from_millis(50))) {
            extra += 1;
        }
    }
    assert_eq!(extra, 0, "AuthRequired repeats: {seen:?}");
    // the op is queued for after the re-login, and its optimistic effect stays
    assert_eq!(ro.pending_count().unwrap(), 1);
    assert_eq!(labels(&ro, "t1", "m1"), ["UNREAD"]);
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn ops_are_paced_by_the_shared_rate_limiter() {
    let (f, _dir, path, _ro) = setup(
        false,
        &[
            ("t1", &[("m1", 10, &["INBOX", "UNREAD"])]),
            ("t2", &[("m2", 20, &["INBOX", "UNREAD"])]),
            ("t3", &[("m3", 30, &["INBOX", "UNREAD"])]),
        ],
    )
    .await;
    f.batch_modify().await;
    // 120 units per second, batchModify costs 50: the first two fit the
    // burst, the third waits for quota
    let gmail = f.client().with_limiter_rate(120.0);
    let (core, rx) = Core::spawn(Store::open(&path).unwrap(), gmail, SyncOptions::default());
    let t0 = Instant::now();
    core.apply(vec![
        Op::Archive {
            thread: "t1".into(),
        },
        Op::Archive {
            thread: "t2".into(),
        },
        Op::Archive {
            thread: "t3".into(),
        },
    ]);
    wait_for(&rx, 10, |e| *e == Event::OpsPending(3));
    wait_posts(&f, "/users/me/messages/batchModify", 3).await;
    let elapsed = t0.elapsed();
    assert!(
        elapsed >= Duration::from_millis(200),
        "3 batchModify calls at 50 units over 120/s must pace, took {elapsed:?}"
    );
    stop(&core, &rx);
}

#[tokio::test(flavor = "multi_thread")]
async fn ops_do_not_disturb_the_sync_state_events() {
    let (f, _dir, path, ro) = setup(true, &[("t1", &[("m1", 10, &["INBOX", "UNREAD"])])]).await;
    f.labels().await;
    f.json("history", json!({"historyId": "100"})).await;
    f.batch_modify().await;
    let (core, rx) = Core::spawn(
        Store::open(&path).unwrap(),
        f.client(),
        SyncOptions::default(),
    );
    core.apply(vec![Op::Archive {
        thread: "t1".into(),
    }]);
    wait_for(&rx, 10, |e| *e == Event::OpsPending(1));
    core.sync_now();
    let seen = wait_for(&rx, 10, |e| matches!(e, Event::SyncState(SyncState::Idle)));
    assert!(
        !seen
            .iter()
            .any(|(_, e)| matches!(e, Event::OpFailed { .. })),
        "{seen:?}"
    );
    assert_eq!(labels(&ro, "t1", "m1"), ["UNREAD"]);
    stop(&core, &rx);
}
