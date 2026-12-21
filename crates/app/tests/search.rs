use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use app::fixture;
use app::reduce::Effect;
use app::search::{RemoteStatus, Status};
use app::state::{Keys, Pane, State, Sync};
use keymap::{Action, Code, Key, Mode, Preset};
use mail_core::actor::{Core, Event, SyncState};
use mail_core::auth::StaticToken;
use mail_core::gmail::GmailClient;
use mail_core::mime::ParsedMessage;
use mail_core::store::{NewMessage, SearchHit, Store};
use mail_core::sync::SyncOptions;

const DATE: i64 = 1_750_000_000_000;
const QUERY: &str = r#"subject:"needle report""#;

struct Fixture {
    _dir: tempfile::TempDir,
    db: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("mail.db");
        fixture::generate(&db, 4, DATE).unwrap();
        let mut writer = Store::open(&db).unwrap();
        for (i, label) in ["INBOX", "SENT"].into_iter().enumerate() {
            let id = format!("result-{i}");
            writer
                .upsert_thread(
                    &id,
                    None,
                    &[NewMessage {
                        id: format!("message-{i}"),
                        thread_id: id.clone(),
                        internal_date: DATE + i as i64,
                        snippet: "fixture preview".into(),
                        subject: "Needle report".into(),
                        from: format!("person-{i}@example.org"),
                        to: "me@example.com".into(),
                        cc: String::new(),
                        date_header: String::new(),
                        labels: vec![label.into(), "UNREAD".into()],
                    }],
                )
                .unwrap();
            let raw = format!(
                "From: person-{i}@example.org\r\nTo: me@example.com\r\nMessage-ID: <{i}@example.org>\r\n\r\nFixture reply"
            );
            writer
                .set_body(
                    &format!("message-{i}"),
                    &ParsedMessage {
                        text: Some("Fixture reply".into()),
                        ..Default::default()
                    },
                    raw.as_bytes(),
                )
                .unwrap();
        }
        Self { _dir: dir, db }
    }

    fn state(&self, preset: Preset) -> State {
        State::new(
            Some(Store::open_readonly(&self.db).unwrap()),
            None,
            Sync::Local,
            Keys::from_toml(&format!("preset = \"{preset}\"")),
        )
    }

    fn online(&self) -> (State, Receiver<Event>) {
        let mut state = self.state(Preset::Vim);
        let gmail = GmailClient::with_base_url(
            Arc::new(StaticToken("fixture".into())),
            "http://127.0.0.1:1",
        );
        let (core, events) = Core::spawn(
            Store::open(&self.db).unwrap(),
            gmail,
            SyncOptions::default(),
        );
        state.core = Some(core);
        (state, events)
    }

    fn hits(&self, query: &str) -> Vec<SearchHit> {
        Store::open_readonly(&self.db)
            .unwrap()
            .search(query, 200)
            .unwrap()
    }
}

fn key(state: &mut State, code: Code) -> Vec<Effect> {
    let (consumed, effects) = state.handle_key(Key::plain(code), 0, false);
    assert!(consumed);
    effects
}

fn request(effects: Vec<Effect>) -> (u64, String) {
    effects
        .into_iter()
        .find_map(|effect| match effect {
            Effect::RunSearch { generation, query } => Some((generation, query)),
            _ => None,
        })
        .expect("search effect")
}

fn remote_request(effects: &[Effect]) -> (u64, &str) {
    effects
        .iter()
        .find_map(|effect| match effect {
            Effect::RunRemoteSearch { generation, query } => Some((*generation, query.as_str())),
            _ => None,
        })
        .unwrap()
}

#[test]
fn remote_partial_failure_retains_deduplicated_local_hits_and_reader_selection() {
    let fixture = Fixture::new();
    let (mut state, _) = fixture.online();
    let old = state.submit_search("old");
    let old_generation = remote_request(&old).0;
    let query = "  subject:\"needle report\"  ";
    let effects = state.submit_search(query);
    let (generation, original) = remote_request(&effects);
    assert_eq!(original, query);
    let (local, _) = request(effects);
    state.complete_search(local, Ok(fixture.hits(query)));
    state.apply_event(Event::RemoteSearchFinished {
        generation: old_generation,
        ids: vec!["s00000".into()],
        failed: false,
    });
    assert_eq!(state.listing_total(), 2);
    state.apply_event(Event::RemoteSearchFinished {
        generation,
        ids: vec![
            "result-1".into(),
            "s00000".into(),
            "s00000".into(),
            "missing".into(),
        ],
        failed: true,
    });
    let results = state.search.results.as_ref().unwrap();
    assert_eq!(results.remote_status, RemoteStatus::Failed);
    assert_eq!(results.local_count(), 2);
    assert_eq!(results.hits.len(), 3);
    state.apply_action(Action::Bottom, 1, false);
    state.apply_action(Action::OpenThread, 1, false);
    assert_eq!(state.reader_thread_id(), Some("s00000"));
    state.apply_action(Action::BackToList, 1, false);
    assert_eq!(state.listing_selected(), Some("s00000"));
    state.dismiss_search();
    state.apply_event(Event::RemoteSearchFinished {
        generation,
        ids: vec!["s00000".into()],
        failed: false,
    });
    assert!(state.search.results.is_none());
    assert!(
        state
            .core
            .take()
            .unwrap()
            .shutdown_wait(Duration::from_secs(5))
    );
}

#[test]
fn remote_hit_survives_reload_and_unrelated_edits_but_leaves_the_inbox_query_on_archive() {
    let fixture = Fixture::new();
    let (mut state, _) = fixture.online();
    let effects = state.submit_search("in:inbox GmailOnly");
    let (generation, _) = remote_request(&effects);
    state.apply_event(Event::RemoteSearchFinished {
        generation,
        ids: vec!["result-0".into()],
        failed: false,
    });
    assert_eq!(state.listing_selected(), Some("result-0"));
    state.apply_event(Event::ThreadsChanged {
        ids: vec![],
        full_reload: true,
    });
    assert_eq!(state.listing_selected(), Some("result-0"));
    assert!(
        state
            .core
            .take()
            .unwrap()
            .shutdown_wait(Duration::from_secs(5))
    );
    let mut store = Store::open(&fixture.db).unwrap();
    store
        .apply_label_change("message-0", &["STARRED".into()], &["UNREAD".into()])
        .unwrap();
    let changed = Event::ThreadsChanged {
        ids: vec!["result-0".into()],
        full_reload: false,
    };
    state.apply_event(changed.clone());
    assert_eq!(state.listing_selected(), Some("result-0"));
    assert_eq!(state.row_at(0).unwrap().unread_count, 0);
    store
        .apply_label_change("message-0", &[], &["INBOX".into()])
        .unwrap();
    state.apply_event(changed);
    assert!(state.listing_selected().is_none());
}

#[test]
fn offline_and_auth_loss_cancel_remote_loading_and_keep_local_results() {
    for event in [Event::AuthRequired, Event::SyncState(SyncState::Offline)] {
        let fixture = Fixture::new();
        let (mut state, _) = fixture.online();
        let effects = state.submit_search(QUERY);
        let (generation, _) = remote_request(&effects);
        let (local, _) = request(effects);
        state.complete_search(local, Ok(fixture.hits(QUERY)));
        assert!(
            state
                .apply_event(event)
                .contains(&Effect::CancelRemoteSearch)
        );
        state.apply_event(Event::RemoteSearchFinished {
            generation,
            ids: vec!["s00000".into()],
            failed: false,
        });
        assert_eq!(state.listing_total(), 2);
        assert_eq!(
            state.search.results.as_ref().unwrap().remote_status,
            RemoteStatus::Failed
        );
        assert!(
            !state
                .submit_search(QUERY)
                .iter()
                .any(|effect| matches!(effect, Effect::RunRemoteSearch { .. }))
        );
        assert!(
            state
                .core
                .take()
                .unwrap()
                .shutdown_wait(Duration::from_secs(5))
        );
    }
}

fn ready(state: &mut State, fixture: &Fixture) {
    let (generation, query) = request(state.submit_search(QUERY));
    state.complete_search(generation, Ok(fixture.hits(&query)));
}

#[test]
fn both_presets_keep_query_and_selection_across_reader_visits() {
    let fixture = Fixture::new();
    for (preset, back) in [(Preset::Vim, 'h'), (Preset::Gmail, 'u')] {
        let mut state = fixture.state(preset);
        let inbox_selection = state.selected.clone();
        assert_eq!(key(&mut state, Code::Char('/')), [Effect::FocusSearch]);
        state.search_focus(true);
        assert_eq!(state.mode, Mode::Insert);
        state.search.prompt.as_mut().unwrap().edit.amend_text(QUERY);
        let (generation, query) = request(key(&mut state, Code::Enter));
        assert_eq!(query, QUERY);
        assert_eq!(
            state.search.results.as_ref().unwrap().status,
            Status::Loading
        );
        state.complete_search(generation, Ok(fixture.hits(&query)));
        assert_eq!(state.listing_selected(), Some("result-1"));
        key(&mut state, Code::Enter);
        assert_eq!(state.pane, Pane::Reader);
        assert_eq!(state.reader.as_ref().unwrap().detail.summary.id, "result-1");
        key(&mut state, Code::Char(back));
        assert_eq!(state.listing_selected(), Some("result-1"));
        key(&mut state, Code::Char('/'));
        assert_eq!(state.search.prompt.as_ref().unwrap().edit.text, QUERY);
        key(&mut state, Code::Esc);
        assert!(state.search.prompt.is_none());
        assert_eq!(state.search.results.as_ref().unwrap().query, QUERY);
        key(&mut state, Code::Esc);
        assert!(state.search.results.is_none());
        assert_eq!(state.selected, inbox_selection);
    }
}

#[test]
fn cancelling_a_prompt_or_dismissing_results_restores_the_original_reader() {
    let fixture = Fixture::new();
    let mut state = fixture.state(Preset::Vim);
    state.click_thread("t00000");
    let before = state.reader.as_ref().unwrap().cursor;
    key(&mut state, Code::Char('/'));
    state.search_focus(true);
    key(&mut state, Code::Esc);
    assert_eq!(state.reader.as_ref().unwrap().detail.summary.id, "t00000");
    assert_eq!(state.reader.as_ref().unwrap().cursor, before);
    ready(&mut state, &fixture);
    assert!(state.reader.is_none());
    key(&mut state, Code::Esc);
    assert_eq!(state.reader.as_ref().unwrap().detail.summary.id, "t00000");
    assert_eq!(state.reader.as_ref().unwrap().cursor, before);
}

#[test]
fn latest_query_wins_and_dismissal_discards_outstanding_completions() {
    let fixture = Fixture::new();
    let mut state = fixture.state(Preset::Vim);
    let (first, _) = request(state.submit_search(QUERY));
    let (second, query) = request(state.run_command("  :search   subject:missing  "));
    assert_eq!(query, "subject:missing");
    assert!(
        state
            .complete_search(first, Ok(fixture.hits(QUERY)))
            .is_empty()
    );
    assert_eq!(
        state.search.results.as_ref().unwrap().status,
        Status::Loading
    );
    state.complete_search(second, Ok(vec![]));
    assert_eq!(state.search.results.as_ref().unwrap().status, Status::Local);
    assert!(state.listing_selected().is_none());

    let (late, _) = request(state.submit_search(QUERY));
    state.dismiss_search();
    assert!(
        state
            .complete_search(late, Ok(fixture.hits(QUERY)))
            .is_empty()
    );
    assert!(state.search.results.is_none());
    assert!(state.run_command("search  ").is_empty());
    assert!(state.notice.as_deref().unwrap().contains("missing"));
}

#[test]
fn refresh_coalesces_events_and_errors_clear_stale_action_targets() {
    let fixture = Fixture::new();
    let mut state = fixture.state(Preset::Vim);
    let (first, _) = request(state.submit_search(QUERY));
    assert!(
        state
            .apply_event(Event::BodyReady("message-0".into()))
            .iter()
            .all(|effect| !matches!(effect, Effect::RunSearch { .. }))
    );
    state.apply_event(Event::ThreadsChanged {
        ids: vec!["result-1".into()],
        full_reload: false,
    });
    let (next, query) = request(state.complete_search(first, Ok(fixture.hits(QUERY))));
    assert!(next > first);
    assert_eq!(query, QUERY);
    assert_eq!(state.listing_total(), 2);
    key(&mut state, Code::Char('x'));
    state.complete_search(next, Err("fixture error".into()));
    assert_eq!(
        state.search.results.as_ref().unwrap().status,
        Status::Error("fixture error".into())
    );
    assert!(state.listing_marked().is_empty());
    assert_eq!(state.listing_total(), 0);
    state.apply_action(Action::Archive, 3, false);
    assert_eq!(state.notice.as_deref(), Some("nothing selected"));
}

#[test]
fn commands_picker_and_counted_actions_use_result_ids_only() {
    let fixture = Fixture::new();
    let (mut state, events) = fixture.online();
    state.marked.insert("t00000".into());
    ready(&mut state, &fixture);
    state.apply_action(Action::Label, 999, false);
    assert_eq!(
        state.picker.as_ref().unwrap().targets.as_ref(),
        ["result-1", "result-0"]
    );
    state.picker_cancel();
    state.run_command("move Work");
    let event = loop {
        let event = events.recv_timeout(Duration::from_secs(5)).unwrap();
        if let Event::ThreadsChanged { ids, .. } = event {
            break ids;
        }
    };
    assert_eq!(event, ["result-1"]);
    assert!(state.marked.contains("t00000"));
    state.apply_action(Action::Archive, u32::MAX, false);
    assert_eq!(state.toast.as_ref().unwrap().threads, 2);
    assert!(
        state
            .core
            .as_ref()
            .unwrap()
            .shutdown_wait(Duration::from_secs(5))
    );
}

#[test]
fn reply_uses_the_non_inbox_search_hit_and_offline_write_stays_disabled() {
    let fixture = Fixture::new();
    let mut state = fixture.state(Preset::Vim);
    assert_ne!(state.selected.as_deref(), Some("result-1"));
    ready(&mut state, &fixture);
    state.apply_action(Action::Archive, 1, false);
    assert_eq!(state.notice.as_deref(), Some("actions unavailable offline"));
    key(&mut state, Code::Char('r'));
    let draft = &state.writing.editor.as_ref().unwrap().draft;
    assert_eq!(draft.thread_id.as_deref(), Some("result-1"));
    assert_eq!(draft.to[0].address, "person-1@example.org");
}

#[test]
fn refresh_removes_old_picker_and_open_reader_targets() {
    let fixture = Fixture::new();
    let (mut state, _) = fixture.online();
    ready(&mut state, &fixture);
    state.apply_action(Action::Label, 1, false);
    let picker = state.picker.as_ref().unwrap();
    let targets = picker.targets.clone();
    let pick = picker.pick;
    let (generation, _) = request(state.refresh_search().into_iter().collect());
    let remaining = fixture
        .hits(QUERY)
        .into_iter()
        .filter(|hit| hit.thread.id == "result-0")
        .collect();
    state.complete_search(generation, Ok(remaining));
    state.picker_choose("Label_10", &targets, pick);
    assert_eq!(state.notice.as_deref(), Some("nothing selected"));

    key(&mut state, Code::Enter);
    assert_eq!(state.reader.as_ref().unwrap().detail.summary.id, "result-0");
    let (generation, _) = request(state.refresh_search().into_iter().collect());
    state.complete_search(generation, Ok(vec![]));
    state.run_command("archive");
    assert_eq!(state.notice.as_deref(), Some("nothing selected"));
    assert!(state.toast.is_none());
    assert!(
        state
            .core
            .as_ref()
            .unwrap()
            .shutdown_wait(Duration::from_secs(5))
    );
}
