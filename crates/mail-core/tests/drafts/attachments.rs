use super::*;
use mail_core::{Attachment, mime};

#[tokio::test]
async fn imported_files_survive_edit_restart_undo_and_retry() {
    let f = Fake::new().await;
    f.labels().await;
    f.thread_404("t").await;
    let original = mail_builder::MessageBuilder::new()
        .from("me@example.com")
        .to("you@example.com")
        .subject("Files")
        .text_body("original")
        .attachment("application/octet-stream", "same.bin", vec![0, 255, 17])
        .attachment("application/octet-stream", "same.bin", vec![24, 0, 128])
        .write_to_vec()
        .unwrap();
    Mock::given(method("GET"))
        .and(path("/users/me/messages/import"))
        .and(query_param("format", "raw"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "import", "raw": URL_SAFE_NO_PAD.encode(original)
        })))
        .with_priority(1)
        .mount(&f.server)
        .await;
    f.draft_history("1", "2", Some("import")).await;
    f.draft_call("POST", "drafts/send", 503, "", true).await;
    f.draft_call("POST", "drafts/send", 200, "sent", false)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    let (h, rx, s) = start(&f, &db);
    sync(&h, &rx);
    // Simulate an older client which stored no files for the same Gmail version.
    let original_id = s.list_drafts().unwrap().pop().unwrap().id;
    assert!(h.shutdown_wait(TIMEOUT));
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute(
            "UPDATE drafts SET content=json_remove(content,'$.attachments') WHERE id=?",
            [&original_id],
        )
        .unwrap();
    f.draft_history("2", "3", Some("import")).await;
    let (h, rx, s) = start(&f, &db);
    sync(&h, &rx);
    let mut draft = s.list_drafts().unwrap().pop().unwrap();
    assert_eq!(draft.id, original_id);
    assert_eq!(draft.attachments.len(), 2);
    assert_eq!(draft.attachments.remove(0).bytes(), &[0, 255, 17]);
    draft.body = "edited".into();
    let source = dir.path().join("selected.txt");
    std::fs::write(&source, b"before").unwrap();
    draft
        .attachments
        .push(Attachment::new("été 100%.txt", std::fs::read(&source).unwrap()).unwrap());
    std::fs::write(&source, b"after").unwrap();
    h.set_send_delay(Duration::from_secs(60));
    let id = h.send(draft.clone());
    wait(&rx, |e| matches!(e, Event::SendQueued{id:i,..} if *i==id));
    assert!(h.shutdown_wait(TIMEOUT));

    let (h, rx, s) = start(&f, &db);
    h.cancel_send(id);
    changed(&rx);
    let restored = s.list_drafts().unwrap().pop().unwrap();
    assert_eq!(restored.attachments, draft.attachments);
    h.set_send_delay(Duration::ZERO);
    let send = h.send(restored);
    wait(&rx, |e| matches!(e, Event::Sent{id,..} if *id==send));
    assert!(h.shutdown_wait(TIMEOUT));
    let calls = f.calls("POST", "drafts/send").await;
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], calls[1]);
    let raw = URL_SAFE_NO_PAD
        .decode(calls[0]["message"]["raw"].as_str().unwrap())
        .unwrap();
    let parsed = mime::parse_raw(&raw).unwrap();
    assert_eq!(parsed.text.unwrap().trim(), "edited");
    assert_eq!(parsed.attachment_names, ["same.bin", "été 100%.txt"]);
    assert_eq!(
        mime::attachment_bytes(&raw, 0, "same.bin").unwrap(),
        [24, 0, 128]
    );
    assert_eq!(
        mime::attachment_bytes(&raw, 1, "été 100%.txt").unwrap(),
        b"before"
    );
}
