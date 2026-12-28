use super::*;

fn snapshot() -> Draft {
    let mut d = styled_draft();
    d.cc = vec!["copy@example.com".into()];
    d.bcc = vec!["private@example.com".into()];
    d.subject = "Interrupted draft".into();
    d
}

fn next(rx: &Receiver<Event>) -> Event {
    wait(rx, |e| {
        matches!(
            e,
            Event::DraftsChanged
                | Event::SendQueued { .. }
                | Event::SendFailed { .. }
                | Event::Sent { .. }
                | Event::Stopped
        )
    })
}

#[tokio::test]
async fn empty_create_id_cannot_turn_a_local_snapshot_into_a_deleted_remote() {
    let f = Fake::new().await;
    f.labels().await;
    f.thread_404("t").await;
    f.draft_history("1", "2", None).await;
    Mock::given(method("POST"))
        .and(path("/users/me/drafts"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"id":"","message":{"id":"m","threadId":"t"}})),
        )
        .mount(&f.server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let (h, rx, s) = start(&f, &dir.path().join("db"));
    let d = snapshot();
    h.save_draft(d.clone());
    assert_eq!(next(&rx), Event::DraftsChanged);
    let saved = s.draft_by_id(&d.id).unwrap().unwrap();
    assert_eq!(next(&rx), Event::DraftsChanged);
    sync(&h, &rx);
    assert_eq!(s.draft_by_id(&d.id).unwrap(), Some(saved));
    assert!(s.draft_create_uncertain(&d.id).unwrap());
    assert!(h.shutdown_wait(TIMEOUT));
    assert_eq!(f.calls("POST", "drafts").await.len(), 1);
}

#[tokio::test]
async fn malformed_sent_match_cannot_confirm_an_ambiguous_send() {
    let f = Fake::new().await;
    f.op_fail("messages/send", 500).await;
    f.json("messages", json!({"messages":[{"id":"","threadId":"t"}]}))
        .await;
    let dir = tempfile::tempdir().unwrap();
    let (h, rx, s) = start(&f, &dir.path().join("db"));
    h.set_send_delay(Duration::ZERO);
    let id = h.send(snapshot());
    assert_eq!(next(&rx), Event::DraftsChanged);
    assert!(matches!(next(&rx),Event::SendQueued{id:i,..} if i == id));
    assert_eq!(next(&rx), Event::DraftsChanged);
    assert!(matches!(
        s.outbox_status(id).unwrap(),
        Some(OutboxStatus::Uncertain { .. })
    ));
    assert!(matches!(next(&rx),Event::SendFailed{id:i,..} if i==id));
    assert!(h.shutdown_wait(TIMEOUT));
    assert_eq!(next(&rx), Event::Stopped);
    assert_eq!(f.calls("POST", "messages/send").await.len(), 1);
    assert_eq!(f.calls("GET", "messages").await.len(), 1);
}

#[tokio::test]
async fn mismatched_update_id_cannot_redirect_a_later_draft_send() {
    let f = Fake::new().await;
    f.labels().await;
    f.thread_404("t").await;
    f.draft_history("1", "2", Some("original")).await;
    Mock::given(method("PUT"))
        .and(path("/users/me/drafts/d"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"id":"other","message":{"id":"m","threadId":"t"}})),
        )
        .mount(&f.server)
        .await;
    f.draft_call("POST", "drafts/send", 200, "sent", false)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let (h, rx, s) = start(&f, &dir.path().join("db"));
    sync(&h, &rx);
    let mut d = snapshot();
    d.id = s.list_drafts().unwrap().pop().unwrap().id;
    h.save_draft(d.clone());
    changed(&rx);
    changed(&rx);
    h.set_send_delay(Duration::ZERO);
    let id = h.send(d);
    wait(&rx, |e| matches!(e,Event::Sent{id:i,..} if *i==id));
    assert!(h.shutdown_wait(TIMEOUT));
    let calls = f.calls("POST", "drafts/send").await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["id"], "d");
}

#[tokio::test]
async fn interrupted_create_stays_local_until_recovery_even_after_another_restart() {
    let f = Fake::new().await;
    Mock::given(method("POST"))
        .and(path("/users/me/drafts"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"id":"d","message":{"id":"m","threadId":"t"}}))
                .set_delay(Duration::from_secs(10)),
        )
        .mount(&f.server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    let (h, rx, s) = start(&f, &db);
    let d = snapshot();
    h.save_draft(d.clone());
    assert_eq!(next(&rx), Event::DraftsChanged);
    let saved = s.draft_by_id(&d.id).unwrap().unwrap();
    let deadline = Instant::now() + TIMEOUT;
    while f.calls("POST", "drafts").await.is_empty() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(h.shutdown_wait(TIMEOUT));
    assert_eq!(next(&rx), Event::Stopped);

    let (h, rx, s) = start(&f, &db);
    assert_eq!(next(&rx), Event::DraftsChanged);
    assert!(s.draft_create_uncertain(&d.id).unwrap());
    assert_eq!(s.draft_by_id(&d.id).unwrap(), Some(saved.clone()));
    h.recover_uncertain_draft(&d.id);
    assert_eq!(next(&rx), Event::DraftsChanged);
    assert!(!s.draft_create_uncertain(&d.id).unwrap());
    assert!(h.shutdown_wait(TIMEOUT));
    assert_eq!(next(&rx), Event::Stopped);

    let (h, rx, s) = start(&f, &db);
    h.dismiss_uncertain_draft(&d.id);
    assert_eq!(next(&rx), Event::DraftsChanged);
    assert_eq!(s.draft_by_id(&d.id).unwrap(), Some(saved));
    assert!(h.shutdown_wait(TIMEOUT));
    assert_eq!(f.calls("POST", "drafts").await.len(), 1);
    assert!(f.calls("POST", "messages/send").await.is_empty());
}

#[tokio::test]
async fn persisted_send_before_dispatch_is_held_on_failed_lookup_without_replay() {
    let f = Fake::new().await;
    Mock::given(method("GET"))
        .and(path("/users/me/messages"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&f.server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    let (h, rx, s) = start(&f, &db);
    h.set_send_delay(Duration::from_secs(60));
    let d = snapshot();
    let id = h.send(d.clone());
    assert_eq!(next(&rx), Event::DraftsChanged);
    assert!(matches!(next(&rx),Event::SendQueued{id:i,..} if i == id));
    let saved = s.list_outbox().unwrap().pop().unwrap().2;
    assert!(h.shutdown_wait(TIMEOUT));
    // Simulate the crash boundary immediately after committing the dispatch marker.
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute(
            "UPDATE drafts SET due=0,send_at=0,attempt='send' WHERE id=?",
            [&d.id],
        )
        .unwrap();

    let (h, rx, s) = start(&f, &db);
    assert_eq!(next(&rx), Event::DraftsChanged);
    assert!(matches!(
        s.outbox_status(id).unwrap(),
        Some(OutboxStatus::Uncertain { .. })
    ));
    assert!(matches!(next(&rx),Event::SendFailed{id:i,..} if i==id));
    assert_eq!(s.list_outbox().unwrap().pop().unwrap().2, saved);
    assert!(h.shutdown_wait(TIMEOUT));
    assert_eq!(next(&rx), Event::Stopped);

    let (h, rx, s) = start(&f, &db);
    h.recover_uncertain_draft(&d.id);
    assert_eq!(next(&rx), Event::DraftsChanged);
    assert_eq!(s.draft_by_id(&d.id).unwrap(), Some(saved));
    assert_eq!(s.outbox_status(id).unwrap(), None);
    assert!(h.shutdown_wait(TIMEOUT));
    assert_eq!(f.calls("GET", "messages").await.len(), 1);
    assert!(f.posts("/users/me").await.is_empty());
}

#[tokio::test]
async fn invalid_draft_listing_does_not_delete_a_cached_copy() {
    let f = Fake::new().await;
    f.labels().await;
    f.thread_404("t").await;
    f.draft_history("1", "2", Some("initial")).await;
    let dir = tempfile::tempdir().unwrap();
    let (h, rx, s) = start(&f, &dir.path().join("db"));
    sync(&h, &rx);
    let saved = s.list_drafts().unwrap();
    assert_eq!(saved.len(), 1);
    f.draft_history("2", "3", Some("changed")).await;
    Mock::given(method("GET"))
        .and(path("/users/me/drafts"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"drafts":[{"id":" ","message":{"id":"changed","threadId":"t"}}]}),
        ))
        .with_priority(1)
        .up_to_n_times(1)
        .mount(&f.server)
        .await;
    h.sync_now();
    loop {
        match rx.recv_timeout(TIMEOUT).unwrap() {
            Event::SyncState(SyncState::Error(_)) => break,
            Event::SyncState(SyncState::Idle) => panic!("malformed listing accepted"),
            _ => {}
        }
    }
    assert_eq!(s.list_drafts().unwrap(), saved);
    assert_eq!(s.history_id().unwrap().as_deref(), Some("2"));
    // The next pass must be able to apply the same history batch.
    sync(&h, &rx);
    assert_eq!(s.history_id().unwrap().as_deref(), Some("3"));
    let updated = s.list_drafts().unwrap();
    assert_eq!(updated.len(), 1);
    assert_eq!(updated[0].id, saved[0].id);
    assert_ne!(updated[0].body, saved[0].body);
    assert!(h.shutdown_wait(TIMEOUT));
}
