use app::compose::Field;
use app::reduce::Effect;
use app::state::{Keys, MailboxView, State, Sync};
use keymap::{Action, Code, Key, Mode};
use mail_core::actor::Event;
use mail_core::gmail::Label;
use mail_core::store::{NewMessage, Store};

fn fixture(preset: &str) -> (tempfile::TempDir, Store, State) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    let mut store = Store::open(&path).unwrap();
    store
        .upsert_labels(&[
            Label {
                id: "L1".into(),
                name: "Work".into(),
                kind: "user".into(),
            },
            Label {
                id: "L2".into(),
                name: "Work Notes".into(),
                kind: "user".into(),
            },
            Label {
                id: "IMPORTANT".into(),
                name: "Important".into(),
                kind: "system".into(),
            },
        ])
        .unwrap();
    for (date, (id, labels)) in [
        ("in", "INBOX UNREAD"),
        ("sent", "SENT UNREAD L1"),
        ("star", "STARRED IMPORTANT"),
        ("archived", ""),
        ("hidden", "TRASH UNREAD L1"),
        ("junk", "SPAM UNREAD"),
        ("draft", "DRAFT"),
    ]
    .into_iter()
    .enumerate()
    {
        store
            .upsert_thread(
                id,
                None,
                &[NewMessage {
                    id: format!("msg-{id}"),
                    thread_id: id.into(),
                    internal_date: date as i64,
                    snippet: "fixture preview".into(),
                    subject: "Fixture subject".into(),
                    from: "fixture@example.org".into(),
                    to: String::new(),
                    cc: String::new(),
                    date_header: String::new(),
                    labels: labels.split_whitespace().map(str::to_owned).collect(),
                }],
            )
            .unwrap();
    }
    let mut state = State::new(
        Some(Store::open_readonly(&path).unwrap()),
        None,
        Sync::Local,
        Keys::from_toml(&format!("preset = \"{preset}\"")),
    );
    state.load_unread_sync();
    (dir, store, state)
}

fn send(state: &mut State, keys: &str) {
    for ch in keys.chars() {
        state.handle_key(
            match ch {
                '\n' => Key::plain(Code::Enter),
                '\x1b' => Key::plain(Code::Esc),
                _ => Key::char(ch),
            },
            10,
            false,
        );
    }
}

fn choose(state: &mut State, input: &str) {
    state.apply_action(Action::Palette, 1, false);
    state.palette.as_mut().unwrap().edit = rune::TextEdit::new(input);
    send(state, "\n");
}

#[test]
fn both_presets_switch_scopes_preserve_drafts_and_count_readable_threads() {
    for preset in ["vim", "gmail"] {
        let (_dir, _store, mut state) = fixture(preset);
        send(&mut state, "gs");
        assert_eq!(state.mailbox, MailboxView::Starred);
        assert_eq!(state.listing_selected(), Some("star"));
        send(&mut state, "gtgd");
        assert!(state.writing.drafts);
        send(&mut state, "ga");
        assert!(!state.writing.drafts);
        assert_eq!(state.listing_total(), 4);
        assert_eq!(state.unread_count(), Some(2));
        choose(&mut state, "trash");
        assert_eq!(state.mailbox, MailboxView::Trash);
        assert_eq!(state.listing_selected(), Some("hidden"));
        assert_eq!(state.unread_count(), Some(1));
        choose(&mut state, "spam");
        assert_eq!(state.listing_selected(), Some("junk"));
        send(&mut state, "gi");
        assert_eq!(state.listing_selected(), Some("in"));
    }
}

#[test]
fn palette_distinguishes_overlapping_and_empty_labels_and_command_line_preserves_visual_mode() {
    let (_dir, _store, mut state) = fixture("vim");
    choose(&mut state, "Work");
    assert_eq!(state.listing_selected(), Some("sent"));
    assert_eq!(state.listing_total(), 1);
    choose(&mut state, "Work Notes");
    assert_eq!(state.listing_total(), 0);
    assert_eq!(state.unread_count(), Some(0));
    choose(&mut state, "IMPORTANT");
    assert_eq!(state.listing_selected(), Some("star"));
    state.run_command("view L1");
    assert_eq!(state.listing_selected(), Some("sent"));
    send(&mut state, "V:\x1b");
    assert_eq!(state.mode, Mode::Visual);
    assert_eq!(state.visual_bounds(), Some((0, 0)));
    send(&mut state, "\x1b:");
    state.cmdline = rune::TextEdit::new("strrd");
    send(&mut state, "\n");
    assert_eq!(state.mailbox, MailboxView::Starred);
}

#[test]
fn touched_ids_refresh_marks_selection_and_unread_and_search_restores_the_origin() {
    let (_dir, mut store, mut state) = fixture("vim");
    send(&mut state, "gaGx");
    assert_eq!(state.listing_selected(), Some("in"));
    store
        .apply_label_change("msg-in", &["TRASH".into()], &["INBOX".into()])
        .unwrap();
    state.apply_event(Event::ThreadsChanged {
        ids: vec!["in".into(), "in".into()],
        full_reload: false,
    });
    assert!(state.marked.is_empty());
    assert_eq!(state.listing_total(), 3);
    assert_eq!(state.unread_count(), Some(1));
    assert_ne!(state.listing_selected(), Some("in"));
    send(&mut state, "gt\n");
    assert_eq!(state.reader_thread_id(), Some("sent"));
    state.submit_search("fixture");
    state.dismiss_search();
    assert_eq!(state.mailbox, MailboxView::Sent);
    assert_eq!(state.reader_thread_id(), Some("sent"));
}

#[test]
fn fuzzy_commands_require_a_deliberate_choice_and_editor_cancellation_restores_focus() {
    let (_dir, _store, mut state) = fixture("vim");
    send(&mut state, "gtc");
    state.focus_composer(Field::Body, true);
    choose(&mut state, "snd");
    assert!(state.palette.is_some());
    assert!(state.writing.editor.is_some());
    assert_eq!(state.mailbox, MailboxView::Sent);
    state.handle_key(Key::plain(Code::Down), 10, false);
    assert!(
        state
            .handle_key(Key::plain(Code::Enter), 10, true)
            .1
            .is_empty()
    );
    assert!(state.palette.is_some());
    state.focus_composer(Field::Body, false);
    let effects = state.handle_key(Key::plain(Code::Esc), 10, false).1;
    assert!(effects.contains(&Effect::FocusComposer(Field::Body)));
    state.run_command("view Trash");
    assert_eq!(state.mailbox, MailboxView::Sent);
    assert!(state.writing.editor.is_some());
}
