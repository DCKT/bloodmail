//! Composer reducer tests against temporary SQLite and an unreachable Gmail endpoint.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use app::fixture;
use app::reduce::Effect;
use app::state::{Keys, State, Sync};
use keymap::{Code, Key};
use mail_core::actor::{Core, Event};
use mail_core::auth::StaticToken;
use mail_core::gmail::GmailClient;
use mail_core::store::Store;
use mail_core::sync::SyncOptions;

const NOW: i64 = 1_750_000_000_000;

struct Fx {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

fn fixture_db(threads: usize) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    fixture::generate(&path, threads, NOW).unwrap();
    Fx { _dir: dir, path }
}

fn key(c: char) -> Key {
    match c {
        '\n' => Key::plain(Code::Enter),
        '\u{1b}' => Key::plain(Code::Esc),
        c => Key::char(c),
    }
}

/// Feeds characters one by one, 10 ms apart; returns every effect.
fn press(s: &mut State, keys: &str) -> Vec<Effect> {
    let mut fx = Vec::new();
    for (i, c) in keys.chars().enumerate() {
        fx.extend(s.handle_key(key(c), 1000 + i as u64 * 10, false).1);
    }
    fx
}

/// A State whose core owns the same fixture db (writer) and whose Gmail
/// client cannot connect: applies are optimistic and local, sends retry.
fn online(f: &Fx) -> (State, Receiver<Event>) {
    let writer = Store::open(&f.path).unwrap();
    let gmail = GmailClient::with_base_url(Arc::new(StaticToken("x".into())), "http://127.0.0.1:1");
    let (core, rx) = Core::spawn(writer, gmail, SyncOptions::default());
    let mut s = State::new(
        Some(Store::open_readonly(&f.path).unwrap()),
        Some(core),
        Sync::Idle,
        Keys::defaults(),
    );
    s.db_path = Some(f.path.clone());
    s.load_unread_sync();
    (s, rx)
}

fn online_gmail(f: &Fx) -> (State, Receiver<Event>) {
    let writer = Store::open(&f.path).unwrap();
    let gmail = GmailClient::with_base_url(Arc::new(StaticToken("x".into())), "http://127.0.0.1:1");
    let (core, rx) = Core::spawn(writer, gmail, SyncOptions::default());
    let keys = Keys::from_toml("preset = \"gmail\"\n");
    let mut s = State::new(
        Some(Store::open_readonly(&f.path).unwrap()),
        Some(core),
        Sync::Idle,
        keys,
    );
    s.db_path = Some(f.path.clone());
    s.load_unread_sync();
    (s, rx)
}

/// Drains core events into the state until `until` holds (or a timeout: the
/// optimistic change and its OpsPending arrive within milliseconds).
fn pump(s: &mut State, rx: &Receiver<Event>, until: impl Fn(&State) -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !until(s) {
        let Some(left) = end.checked_duration_since(Instant::now()) else {
            panic!(
                "pump timed out; total={} ops={} toast={:?}",
                s.total,
                s.ops_pending,
                s.toast_text()
            );
        };
        if let Ok(ev) = rx.recv_timeout(left.min(Duration::from_millis(100))) {
            s.apply_event(ev);
        }
    }
}
use app::compose::Field;
fn create(s: &mut State, addr: &str, body: &str) {
    press(s, "c");
    s.focus_composer(Field::To, true);
    let e = s.writing.editor.as_mut().unwrap();
    *e.edit_mut(Field::To) = rune::TextEdit::new(addr);
    *e.edit_mut(Field::Body) = rune::TextEdit::new(body);
    s.composer_changed(1000);
}
fn send(s: &mut State) {
    s.handle_key(
        Key::new(
            Code::Enter,
            keymap::Mods {
                cmd: true,
                ..keymap::Mods::NONE
            },
        ),
        1100,
        false,
    );
}
fn drain(s: &mut State, rx: &Receiver<Event>) {
    let core = s.core.clone().unwrap();
    assert!(core.shutdown_wait(Duration::from_secs(5)));
    for ev in rx.try_iter() {
        s.apply_event(ev);
    }
}
#[test]
fn rapid_undo_does_not_send() {
    let f = fixture_db(5);
    let (mut s, rx) = online(&f);
    create(&mut s, "one@example.org", "one");
    send(&mut s);
    assert!(s.writing.editor.is_none());
    press(&mut s, "u");
    drain(&mut s, &rx);
    let db = s.db.as_ref().unwrap();
    assert!(db.list_outbox().unwrap().is_empty());
    assert_eq!(db.list_drafts().unwrap()[0].body, "one");
}
#[test]
fn discard_modal_never_sends() {
    let f = fixture_db(5);
    let (mut s, rx) = online(&f);
    create(&mut s, "one@example.org", "one");
    press(&mut s, "\u{1b}dd");
    assert!(s.writing.decision.is_some());
    send(&mut s);
    drain(&mut s, &rx);
    assert!(s.db.as_ref().unwrap().list_outbox().unwrap().is_empty());
}
#[test]
fn commands_do_not_modify_the_inbox() {
    let f = fixture_db(5);
    let (mut s, rx) = online(&f);
    create(&mut s, "one@example.org", "one");
    press(&mut s, "\u{1b}");
    s.run_command("move Work");
    s.run_command("label Work");
    s.run_command("archive");
    s.run_command("q");
    press(&mut s, "gd");
    s.run_command("move Work");
    s.run_command("label Work");
    drain(&mut s, &rx);
    assert_eq!(s.db.as_ref().unwrap().pending_count().unwrap(), 0);
}
#[test]
fn undo_after_queue_reopens_exact_snapshot() {
    let f = fixture_db(5);
    let (mut s, rx) = online_gmail(&f);
    create(&mut s, "one@example.org", "first");
    send(&mut s);
    pump(&mut s, &rx, |s| s.send_toast().is_some());
    press(&mut s, "z");
    pump(&mut s, &rx, |s| s.writing.editor.is_some());
    assert_eq!(
        s.writing.editor.as_ref().unwrap().edit(Field::Body).text,
        "first"
    );
    drain(&mut s, &rx);
    assert!(s.db.as_ref().unwrap().list_outbox().unwrap().is_empty());
}
#[test]
fn reject_ambiguous_envelope() {
    let f = fixture_db(5);
    let (mut s, rx) = online(&f);
    create(&mut s, "a@example.org <b@example.org>", "body");
    send(&mut s);
    drain(&mut s, &rx);
    assert!(s.db.as_ref().unwrap().list_outbox().unwrap().is_empty());
    let editor = s.writing.editor.as_ref().unwrap();
    assert_eq!(editor.edit(Field::To).text, "a@example.org <b@example.org>");
}
#[test]
fn debounce_keeps_last_version() {
    let f = fixture_db(5);
    let (mut s, rx) = online(&f);
    create(&mut s, "partial", "one");
    s.tick(1499);
    assert!(rx.try_iter().all(|e| !matches!(e, Event::DraftsChanged)));
    *s.writing.editor.as_mut().unwrap().edit_mut(Field::Body) = rune::TextEdit::new("second");
    s.composer_changed(1499);
    s.tick(1999);
    drain(&mut s, &rx);
    let rows = s.db.as_ref().unwrap().list_drafts().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].body, "second");
    assert_eq!(rows[0].to[0].address, "partial");
}

#[test]
fn valid_quoted_display_names_round_trip_and_send() {
    let f = fixture_db(4);
    let (mut s, rx) = online(&f);
    create(
        &mut s,
        "\"Alice @ Work, \\\"HQ\\\"\" <alice@example.org>",
        "hello",
    );
    send(&mut s);
    drain(&mut s, &rx);
    let rows = s.db.as_ref().unwrap().list_outbox().unwrap();
    assert_eq!(
        rows[0].2.to[0].name.as_deref(),
        Some("Alice @ Work, \"HQ\"")
    );
    assert_eq!(rows[0].2.to[0].address, "alice@example.org");
}

#[test]
fn a_delayed_send_failure_keeps_the_current_composer_open() {
    let f = fixture_db(4);
    let (mut s, rx) = online(&f);
    create(&mut s, "first@example.org", "first");
    send(&mut s);
    pump(&mut s, &rx, |s| s.send_toast().is_some());
    let id = s.writing.outbox[0].id;
    create(&mut s, "second@example.org", "second");
    s.apply_event(Event::SendFailed {
        id,
        reason: "server rejected it".into(),
    });
    assert_eq!(
        s.writing.editor.as_ref().unwrap().edit(Field::Body).text,
        "second"
    );
    assert!(
        s.notice
            .as_deref()
            .is_some_and(|notice| notice.contains("server rejected it"))
    );
    drain(&mut s, &rx);
}

#[test]
fn completion_matches_fuzzy_recipients_in_frequency_order() {
    let f = fixture_db(4);
    let (mut s, rx) = online(&f);
    s.writing.contacts = vec![
        mail_core::Mailbox {
            name: Some("Alice Team".into()),
            address: "alice@example.org".into(),
        },
        mail_core::Mailbox {
            name: Some("Alice Two".into()),
            address: "other@example.org".into(),
        },
    ];
    create(&mut s, "person@example.org, alt", "body");
    assert_eq!(s.completion_matches().len(), 2);
    s.choose_completion(0, 1000);
    s.tick(1500);
    drain(&mut s, &rx);
    let drafts = s.db.as_ref().unwrap().list_drafts().unwrap();
    assert_eq!(drafts[0].to[0].address, "person@example.org");
    assert_eq!(drafts[0].to[1].address, "alice@example.org");
}

#[test]
fn debounce_close_and_confirmed_discard_write_the_real_draft_store() {
    use app::compose::Decision;
    use keymap::{Action, Mode};

    let f = fixture_db(4);
    let (mut s, rx) = online(&f);
    assert!(press(&mut s, "c").contains(&Effect::FocusComposer(Field::To)));
    s.focus_composer(Field::To, true);
    assert_eq!(s.mode, Mode::Insert);

    let edit = s.writing.editor.as_mut().unwrap().edit_mut(Field::Subject);
    edit.amend_text("first");
    s.composer_changed(100);
    s.writing
        .editor
        .as_mut()
        .unwrap()
        .edit_mut(Field::Subject)
        .amend_text("latest");
    s.composer_changed(300);
    assert!(!s.tick(799));
    assert!(s.db.as_ref().unwrap().list_drafts().unwrap().is_empty());
    assert!(s.tick(800));
    pump(&mut s, &rx, |s| {
        s.db.as_ref()
            .unwrap()
            .list_drafts()
            .unwrap()
            .iter()
            .any(|draft| draft.subject == "latest")
    });

    s.writing
        .editor
        .as_mut()
        .unwrap()
        .edit_mut(Field::Body)
        .amend_text("unflushed edit");
    s.composer_changed(850);
    s.apply_action(Action::CloseComposer, 1, false);
    assert!(s.writing.editor.is_none());
    s.apply_action(Action::GoDrafts, 1, false);
    pump(&mut s, &rx, |s| {
        s.selected_draft()
            .is_some_and(|row| row.draft.body == "unflushed edit")
    });
    let id = s.selected_draft().unwrap().draft.id.clone();
    s.choose_draft(&id);

    s.handle_key(Key::char('d'), 1_000, false);
    assert!(s.tick(2_000));
    s.handle_key(Key::char('d'), 2_100, false);
    assert!(s.writing.decision.is_none());
    s.handle_key(Key::char('d'), 2_200, false);
    assert_eq!(s.writing.decision, Some(Decision::Discard(id)));
    s.handle_key(Key::plain(Code::Esc), 2_300, false);
    assert!(s.writing.editor.is_some());
    s.handle_key(Key::char('d'), 2_400, false);
    s.handle_key(Key::char('d'), 2_500, false);
    s.handle_key(Key::plain(Code::Enter), 2_600, false);
    assert!(s.writing.editor.is_none());
    pump(&mut s, &rx, |s| s.writing.rows.is_empty());
    assert!(s.db.as_ref().unwrap().list_drafts().unwrap().is_empty());
    drain(&mut s, &rx);
}

#[test]
fn send_restores_countdown_across_restart_and_undo_preserves_a_second_editor() {
    let f = fixture_db(4);
    let (mut s, rx) = online(&f);
    s.core
        .as_ref()
        .unwrap()
        .set_send_delay(Duration::from_secs(60));
    create(
        &mut s,
        "dest@example.test",
        "fresh while autosave is pending",
    );
    let first = s.writing.editor.as_ref().unwrap().draft.id.clone();
    send(&mut s);
    assert!(s.writing.editor.is_none());
    pump(&mut s, &rx, |s| s.send_toast().is_some());
    let (send_id, deadline) = (s.writing.outbox[0].id, s.writing.outbox[0].send_at);
    drain(&mut s, &rx);
    drop(s);

    let (mut s, rx) = online(&f);
    assert!(s.send_toast().unwrap().ends_with("· u to undo"));
    assert_eq!(s.writing.outbox[0].id, send_id);
    assert_eq!(s.writing.outbox[0].send_at, deadline);
    create(&mut s, "second@example.test", "second draft");
    let second = s.writing.editor.as_ref().unwrap().draft.id.clone();
    press(&mut s, "\u{1b}u");
    pump(&mut s, &rx, |s| s.writing.outbox.is_empty());
    let editor = s.writing.editor.as_ref().unwrap();
    assert_eq!(editor.draft.id, second);
    assert_eq!(editor.edit(Field::Body).text, "second draft");
    let restored = s.db.as_ref().unwrap().draft_by_id(&first).unwrap().unwrap();
    assert_eq!(restored.body, "fresh while autosave is pending");
    assert!(s.send_toast().is_none());
    drain(&mut s, &rx);
}

#[test]
fn reply_all_and_forward_reuse_the_builders_and_place_the_cursor_before_quote() {
    let f = fixture_db(4);
    let mut store = Store::open(&f.path).unwrap();
    let raw = b"From: Sender <sender@example.org>\r\nReply-To: Team <reply@example.org>\r\nTo: me@example.com, person@example.org\r\nCc: PERSON@example.org, cc@example.org\r\nMessage-ID: <test@example.org>\r\nSubject: Welcome to rune-mail\r\n\r\nquote body";
    store
        .set_body("t00000-2", &mail_core::mime::parse_raw(raw).unwrap(), raw)
        .unwrap();
    drop(store);
    let (mut s, rx) = online(&f);
    assert!(press(&mut s, "R").contains(&Effect::FocusComposer(Field::Body)));
    let editor = s.writing.editor.as_ref().unwrap();
    assert!(editor.draft.subject.starts_with("Re: "));
    assert_eq!(editor.draft.to[0].address, "reply@example.org");
    assert_eq!(editor.draft.to[1].address, "person@example.org");
    assert_eq!(editor.draft.cc[0].address, "cc@example.org");
    assert_eq!(editor.edit(Field::Body).focus, 0);
    assert!(editor.edit(Field::Body).text.contains("> quote body"));
    s.apply_action(keymap::Action::CloseComposer, 1, false);
    assert!(press(&mut s, "F").contains(&Effect::FocusComposer(Field::To)));
    let editor = s.writing.editor.as_ref().unwrap();
    assert!(editor.draft.subject.starts_with("Fwd: "));
    assert_eq!(editor.edit(Field::Body).focus, 0);
    assert!(editor.edit(Field::Body).text.contains("Forwarded message"));
    drain(&mut s, &rx);
}
