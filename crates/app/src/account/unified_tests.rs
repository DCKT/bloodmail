use super::{Phase, State, Sync};
use crate::{
    build::{Done, Job, Worker},
    unified::qualified,
};
use crate::{fixture, state::Keys, unified::Session};
use keymap::Action;
use mail_core::{actor::Core, sync::SyncOptions};
use mail_core::{auth::StaticToken, gmail::GmailClient};
use mail_core::{mime::ParsedMessage, store::Store};
use std::sync::Arc;
use std::{sync::mpsc::channel, time::Duration};

const A: &str = "me@alpha.invalid";
const B: &str = "me@beta.invalid";
// Both inboxes use the same Gmail IDs. Stagger dates to interleave their rows.
fn setup() -> (tempfile::TempDir, State) {
    setup_with_attachment(false)
}

fn setup_with_attachment(attach: bool) -> (tempfile::TempDir, State) {
    let d = tempfile::tempdir().unwrap();
    let db = |owner: &str, delta: i64| {
        let path = d.path().join(owner);
        fixture::generate(&path, 4, 1_750_000_000_000 + delta).unwrap();
        let mut writer = Store::open(&path).unwrap();
        let raw = format!(
            "From: Sender <sender@example.org>\r\nTo: {owner}, person@example.org\r\nMessage-ID: <test@example.org>\r\nSubject: Welcome to rune-mail\r\n\r\nquote {owner}"
        );
        let raw = if attach {
            format!(
                "MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=test\r\n\r\n\
                 --test\r\nContent-Type: text/plain\r\n\r\nSee attached\r\n\
                 --test\r\nContent-Type: application/octet-stream\r\n\
                 Content-Disposition: attachment; filename=shared.bin\r\n\r\n{owner}\r\n--test--\r\n"
            )
        } else {
            raw
        };
        writer
            .set_body(
                "t00000-2",
                &mail_core::mime::parse_raw(raw.as_bytes()).unwrap(),
                raw.as_bytes(),
            )
            .unwrap();
        writer.set_account(owner).unwrap();
        let store = Store::open_readonly(&path).unwrap();
        let gmail =
            GmailClient::with_base_url(Arc::new(StaticToken("x".into())), "http://127.0.0.1:1");
        let core = Core::spawn_with(writer, gmail, SyncOptions::default(), |_| {});
        Session {
            path,
            store,
            core: Some(core),
        }
    };
    let a = db(A, 0);
    let b = db(B, -1000);
    let mut s = State::new(Some(a.store), a.core, Sync::Idle, Keys::defaults());
    s.db_path = Some(a.path);
    s.account.owner = Some(A.into());
    s.account.visible = true;
    s.account.phase = Phase::Connected;
    s.unified.sessions.insert(B.into(), b);
    s.unified.enabled = true;
    s.reload_list();
    assert_eq!(s.total, 8);
    assert_eq!(
        s.row_at(1).unwrap().id,
        crate::unified::qualified(B, "t00000")
    );
    (d, s)
}
// Commands submitted before shutdown commit before the writer releases its lock.
fn stop(s: &State) {
    for owner in [A, B] {
        assert!(
            s.mailbox_core(Some(owner))
                .unwrap()
                .shutdown_wait(Duration::from_secs(5))
        );
    }
}
fn count(s: &State, owner: &str) -> usize {
    s.mailbox_store(Some(owner))
        .unwrap()
        .pending_count()
        .unwrap()
}

#[test]
fn undo_across_equal_group_numbers() {
    let (_d, mut s) = setup();
    s.apply_action(Action::Archive, 1, false);
    s.handle_key(keymap::Key::char('j'), 1000, false);
    s.apply_action(Action::Archive, 1, false);
    s.apply_action(Action::Undo, 1, false);
    stop(&s);
    assert_eq!((count(&s, A), count(&s, B)), (1, 0));
}

#[test]
fn counted_archive_undo_reaches_both_writers() {
    let (_d, mut s) = setup();
    s.apply_action(Action::Archive, 2, false);
    assert_eq!(s.undo_history.back().unwrap().routes.len(), 2);
    s.apply_action(Action::Undo, 1, false);
    stop(&s);
    assert_eq!((count(&s, A), count(&s, B)), (0, 0));
}

#[test]
fn reply_all_uses_the_source_address_and_stores_raw_gmail_ids() {
    let (_d, mut s) = setup();
    s.handle_key(keymap::Key::char('j'), 1000, false);
    s.apply_action(Action::ReplyAll, 1, false);
    let draft = &s.writing.editor.as_ref().unwrap().draft;
    assert_eq!(draft.thread_id.as_deref(), Some("t00000"));
    assert!(draft.body.contains(B));
    assert_eq!(draft.to.len(), 2);
    assert!(draft.to.iter().all(|who| who.address != B));
    s.close_composer();
    stop(&s);
    assert_eq!(
        s.mailbox_store(Some(B))
            .unwrap()
            .list_drafts()
            .unwrap()
            .len(),
        1
    );
    assert!(
        s.mailbox_store(Some(A))
            .unwrap()
            .list_drafts()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn archiving_a_secondary_thread_leaves_the_primary_untouched() {
    let (_d, mut s) = setup();
    s.handle_key(keymap::Key::char('j'), 1000, false);
    s.apply_action(Action::Archive, 1, false);
    stop(&s);
    assert_eq!((count(&s, A), count(&s, B)), (0, 1));
}

#[test]
fn opening_and_forwarding_use_the_secondary_writer() {
    let (_d, mut s) = setup();
    s.handle_key(keymap::Key::char('j'), 1000, false);
    s.apply_action(Action::OpenThread, 1, false);
    s.apply_action(Action::Forward, 1, false);
    assert!(s.writing.editor.is_some(), "{:?}", s.notice);
    s.close_composer();
    stop(&s);
    assert_eq!((count(&s, A), count(&s, B)), (0, 1));
    assert!(
        s.mailbox_store(Some(A))
            .unwrap()
            .list_drafts()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        s.mailbox_store(Some(B))
            .unwrap()
            .list_drafts()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn html_body_routed_per_slot() {
    let d = tempfile::tempdir().unwrap();
    let (tx, rx) = channel();
    let worker = Worker::spawn(d.path().join("a"), false, move |done| {
        tx.send(done).unwrap()
    });
    for (i, key) in ["a", "b"].iter().enumerate() {
        let owner = format!("{key}@example.invalid");
        let path = d.path().join(key);
        fixture::generate(&path, 3, 1_750_000_000_000).unwrap();
        let mut store = Store::open(&path).unwrap();
        store.set_account(&owner).unwrap();
        let marker = format!("{key}MarkerZ");
        store
            .set_body(
                "t00000-2",
                &ParsedMessage {
                    text: Some(marker.clone()),
                    html: None,
                    attachment_names: vec![],
                },
                b"",
            )
            .unwrap();
        worker.submit(Job::Build {
            slot: i,
            rev: 1,
            id: qualified(&owner, "t00000"),
            path: Some(path),
            fails: vec![],
        });
        let Done::Built { built, html } = rx.recv_timeout(Duration::from_secs(3)).unwrap() else {
            panic!("no document")
        };
        assert!(html.contains(&marker));
        assert_eq!(built.msgs[2], qualified(&owner, "t00000-2"));
    }
}

#[test]
fn mailto_uses_selected_sender_and_drops_cancelled_link() {
    let (_d, mut s) = setup();
    s.open_mailto("mailto:first@example.org");
    s.close_palette();
    s.open_mailto("mailto:second@example.org?subject=Review");
    assert!(s.writing.editor.is_none());
    s.choose_completion_target(crate::palette::Target::ComposeFrom(B.into()));
    assert_eq!(s.writing.owner.as_deref(), Some(B));
    let draft = &s.writing.editor.as_ref().unwrap().draft;
    assert_eq!(draft.to[0].address, "second@example.org");
    assert_eq!(draft.subject, "Review");
    stop(&s);
}

#[test]
fn attachments_use_the_selected_mailbox_even_when_ids_and_names_match() {
    let (_d, mut s) = setup_with_attachment(true);
    s.handle_key(keymap::Key::char('j'), 1000, false);
    s.apply_action(Action::OpenThread, 1, false);
    s.handle_key(keymap::Key::char('A'), 1100, false);
    let (path, message, ordinal, name) = s.attachment_request().unwrap();
    assert_eq!(&path, s.mailbox_path(Some(B)).unwrap());
    assert_eq!(message, "t00000-2");
    assert_eq!(name, "shared.bin");
    let raw = Store::open_readonly(&path)
        .unwrap()
        .get_raw(&message)
        .unwrap()
        .unwrap();
    let bytes = mail_core::mime::attachment_bytes(&raw, ordinal, &name).unwrap();
    assert_eq!(bytes, B.as_bytes());
    stop(&s);
}

#[test]
fn signatures_follow_the_selected_mailto_sender_and_preserve_prefill() {
    use crate::compose::Field;
    for signed in [true, false] {
        let (_d, mut s) = setup();
        s.signatures.insert(A.into(), "Alpha".into());
        if signed {
            s.signatures.insert(B.into(), "Beta".into());
        }
        assert!(s.signature_owner(None).is_none());
        s.open_mailto("mailto:recipient@example.org?subject=Review&body=caf%C3%A9");
        s.choose_completion_target(crate::palette::Target::ComposeFrom(B.into()));
        let editor = s.writing.editor.as_ref().unwrap();
        assert_eq!(
            editor.draft.body,
            if signed {
                "café\n\n-- \nBeta"
            } else {
                "café"
            }
        );
        assert_eq!(editor.edit(Field::Body).focus, "café".len());
        stop(&s);
    }
}

#[test]
fn signatures_precede_the_secondary_mailbox_quote_once() {
    use crate::compose::Field;
    for action in [Action::Reply, Action::ReplyAll, Action::Forward] {
        let (_d, mut s) = setup();
        s.signatures.insert(A.into(), "Alpha".into());
        s.signatures.insert(B.into(), "Beta".into());
        s.handle_key(keymap::Key::char('j'), 1000, false);
        s.apply_action(action, 1, false);
        let editor = s.writing.editor.take().unwrap();
        assert!(editor.draft.body.starts_with("\n\n-- \nBeta\n\n"));
        assert!(editor.draft.body.contains("quote "));
        assert_eq!(editor.edit(Field::Body).focus, 0);
        let draft = editor.draft;
        s.signatures.insert(B.into(), "Changed".into());
        s.begin_composer(draft.clone(), Field::Body, false);
        assert_eq!(s.writing.editor.as_ref().unwrap().draft.body, draft.body);
        stop(&s);
    }
}

#[test]
fn signature_for_forwarded_files_uses_the_captured_sender() {
    use crate::compose::Field;
    let (_d, mut s) = setup_with_attachment(true);
    s.signatures.insert(A.into(), "Alpha".into());
    s.signatures.insert(B.into(), "Beta".into());
    let db = s.mailbox_store(Some(B)).unwrap();
    let message = db
        .get_thread("t00000")
        .unwrap()
        .unwrap()
        .messages
        .into_iter()
        .find(|m| m.id == "t00000-2")
        .unwrap();
    let raw = db.get_raw(&message.id).unwrap().unwrap();
    let mut draft = mail_core::Draft::forward(&message);
    draft.attachments =
        mail_core::mime::forward_attachments(&raw, &message.body.unwrap().attachment_names)
            .unwrap();
    // Mirror the forward worker completion after decoding the captured message.
    assert!(s.set_writing_owner(Some(B.into())));
    s.begin_composer(draft.clone(), Field::To, true);
    let editor = s.writing.editor.as_ref().unwrap();
    assert_eq!(editor.draft.body, format!("\n\n-- \nBeta{}", draft.body));
    assert!(!draft.attachments.is_empty());
    assert_eq!(editor.draft.attachments, draft.attachments);
    stop(&s);
}

#[test]
fn signature_only_new_mail_still_requires_a_recipient() {
    use crate::compose::Field;
    let (_d, mut s) = setup();
    s.signatures.insert(B.into(), "Beta".into());
    s.compose_from(B.into());
    let editor = s.writing.editor.as_ref().unwrap();
    assert_eq!(editor.draft.body, "\n\n-- \nBeta");
    assert_eq!(editor.edit(Field::Body).focus, 0);
    s.send_composer();
    assert_eq!(s.notice.as_deref(), Some("Add a recipient before sending"));
    assert!(s.writing.editor.is_some());
    stop(&s);
}
