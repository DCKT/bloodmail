//! Reducer tests: no Rune, a real fixture database through mail-core.

use std::path::PathBuf;
use std::sync::Arc;

use app::fixture;
use app::reduce::Effect;
use app::state::{BodyState, Keys, Pane, State, Sync};
use keymap::{Code, Key, Mode, Preset};
use mail_core::actor::{Core, Event};
use mail_core::auth::StaticToken;
use mail_core::gmail::GmailClient;
use mail_core::mime::ParsedMessage;
use mail_core::store::Store;
use mail_core::sync::SyncOptions;

const NOW: i64 = 1_750_000_000_000;

struct Fx {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

fn fx(threads: usize) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    fixture::generate(&path, threads, NOW).unwrap();
    Fx { _dir: dir, path }
}

fn state(f: &Fx) -> State {
    let mut s = State::new(
        Some(Store::open_readonly(&f.path).unwrap()),
        None,
        Sync::Local,
        Keys::defaults(),
    );
    s.db_path = Some(f.path.clone());
    s.load_unread_sync();
    s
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

fn sel(s: &State) -> &str {
    s.selected.as_deref().unwrap()
}

#[test]
fn counts_and_jumps_with_keyset_paging() {
    let f = fx(250);
    let mut s = state(&f);
    assert_eq!(s.win.rows.len(), 100);
    assert_eq!(s.total, 250);
    assert_eq!(sel(&s), "t00000");
    press(&mut s, "5j");
    assert_eq!(sel(&s), "t00005");
    press(&mut s, "12j");
    assert_eq!(sel(&s), "t00017");
    press(&mut s, "k");
    assert_eq!(sel(&s), "t00016");
    // 150 down crosses the first page: the next pages load on demand.
    press(&mut s, "150j");
    assert_eq!(sel(&s), "t00166");
    assert!(s.win.end() > 166 && s.win.base == 0);
    press(&mut s, "G");
    assert_eq!(sel(&s), "t00249");
    assert_eq!(s.win.end(), 250);
    assert!(
        s.win.rows.len() <= 400,
        "a jump does not page the whole mailbox"
    );
    press(&mut s, "gg");
    assert_eq!(sel(&s), "t00000");
    assert_eq!(s.win.base, 0);
    press(&mut s, "k");
    assert_eq!(sel(&s), "t00000", "no wrap above the first thread");
}

#[test]
fn pending_sequences_time_out_without_firing() {
    let f = fx(20);
    let mut s = state(&f);
    s.handle_key(key('g'), 1000, false);
    assert_eq!(s.pending_text(), "g");
    assert!(s.engine.deadline().is_some());
    assert!(s.tick(2001));
    assert_eq!(s.pending_text(), "");
    assert_eq!(sel(&s), "t00000");
    press(&mut s, "3");
    assert_eq!(s.pending_text(), "3");
}

#[test]
fn open_and_back_keep_the_selection_and_expand_unread() {
    let f = fx(30);
    let mut s = state(&f);
    press(&mut s, "l");
    assert_eq!(s.pane, Pane::Reader);
    let r = s.reader.as_ref().unwrap();
    assert_eq!(r.detail.summary.id, "t00000");
    // t00000: the last (unread) message is expanded and holds the cursor.
    assert_eq!(r.cursor, 2);
    assert!(r.expanded.contains("t00000-2"));
    assert!(!r.expanded.contains("t00000-0"));
    press(&mut s, "h");
    assert_eq!(s.pane, Pane::List);
    assert!(s.reader.is_none());
    assert_eq!(sel(&s), "t00000");
    press(&mut s, "j\n");
    assert_eq!(s.reader.as_ref().unwrap().detail.summary.id, "t00001");
    press(&mut s, "\u{1b}");
    assert_eq!(s.pane, Pane::List);
}

#[test]
fn reader_next_prev_thread_and_messages() {
    let f = fx(30);
    let mut s = state(&f);
    press(&mut s, "l");
    press(&mut s, "J");
    assert_eq!(s.reader.as_ref().unwrap().detail.summary.id, "t00001");
    assert_eq!(sel(&s), "t00001");
    press(&mut s, "2J");
    assert_eq!(sel(&s), "t00003");
    press(&mut s, "K");
    assert_eq!(sel(&s), "t00002");
    press(&mut s, "h");
    press(&mut s, "gg");
    press(&mut s, "l");
    // message cursor and expansion on the three-message thread
    let c = |s: &State| s.reader.as_ref().unwrap().cursor;
    assert_eq!(c(&s), 2);
    let fx = press(&mut s, "{");
    assert_eq!(c(&s), 1);
    assert!(fx.contains(&Effect::ScrollMessage("t00000-1".into())));
    press(&mut s, "{{{");
    assert_eq!(c(&s), 0);
    press(&mut s, "}");
    assert_eq!(c(&s), 1);
    press(&mut s, "za");
    assert!(s.reader.as_ref().unwrap().expanded.contains("t00000-1"));
    press(&mut s, "za");
    assert!(!s.reader.as_ref().unwrap().expanded.contains("t00000-1"));
    press(&mut s, "zR");
    assert_eq!(s.reader.as_ref().unwrap().expanded.len(), 3);
    press(&mut s, "zM");
    assert_eq!(s.reader.as_ref().unwrap().expanded.len(), 1);
}

#[test]
fn reader_scroll_keys_emit_scroll_effects() {
    let f = fx(5);
    let mut s = state(&f);
    s.reader_h.set(400.0);
    press(&mut s, "l");
    assert_eq!(press(&mut s, "2j"), [Effect::ScrollReaderBy(96.0)]);
    assert_eq!(press(&mut s, "k"), [Effect::ScrollReaderBy(-48.0)]);
    assert_eq!(
        s.handle_key(Key::ctrl('d'), 5000, false).1,
        [Effect::ScrollReaderBy(200.0)]
    );
    assert_eq!(press(&mut s, "G"), [Effect::ScrollReaderBottom]);
    assert_eq!(press(&mut s, "gg"), [Effect::ScrollReaderTop]);
}

#[test]
fn html_only_body_exposes_only_the_text_part() {
    let f = fx(5);
    let mut s = state(&f);
    press(&mut s, "jl");
    let r = s.reader.as_ref().unwrap();
    let body = r.detail.messages[0].body.as_ref().unwrap();
    assert!(
        body.html_unsanitized
            .as_deref()
            .unwrap()
            .contains("RAWMARKUP")
    );
    let shown = app::text::body_text(body.text.as_deref());
    assert_eq!(shown, "Plain text rendering of the newsletter.");
}

#[test]
fn offline_mode_marks_missing_bodies_failed_without_asking_the_core() {
    let f = fx(5);
    let mut s = state(&f);
    press(&mut s, "l");
    press(&mut s, "zR");
    assert_eq!(
        s.bodies.get("t00000-1"),
        Some(&BodyState::Failed { offline: true })
    );
}

#[test]
fn missing_bodies_load_through_the_core_and_show_up_on_body_ready() {
    let f = fx(5);
    let other = tempfile::tempdir().unwrap();
    let writer = Store::open(&other.path().join("core.db")).unwrap();
    let gmail = GmailClient::with_base_url(Arc::new(StaticToken("x".into())), "http://127.0.0.1:1");
    let (core, _events) = Core::spawn(writer, gmail, SyncOptions::default());
    let mut s = state(&f);
    s.core = Some(core.clone());
    press(&mut s, "l");
    let fx_ = press(&mut s, "zR");
    assert!(fx_.contains(&Effect::FetchBody("t00000-1".into())));
    assert_eq!(s.bodies.get("t00000-1"), Some(&BodyState::Loading));
    // The body lands in the database, then the event arrives.
    Store::open(&f.path)
        .unwrap()
        .set_body(
            "t00000-1",
            &ParsedMessage {
                text: Some("Fetched text".into()),
                ..ParsedMessage::default()
            },
            b"",
        )
        .unwrap();
    s.apply_event(Event::BodyReady("t00000-1".into()));
    let r = s.reader.as_ref().unwrap();
    assert!(s.bodies.is_empty());
    assert_eq!(
        r.detail.messages[1].body.as_ref().unwrap().text.as_deref(),
        Some("Fetched text")
    );
    // A failure shows the reason.
    s.apply_event(Event::BodyFailed {
        id: "t00000-0".into(),
        offline: false,
    });
    assert_eq!(
        s.bodies.get("t00000-0"),
        Some(&BodyState::Failed { offline: false })
    );
    core.shutdown();
}

#[test]
fn threads_changed_keeps_the_selection_on_the_same_thread() {
    let f = fx(40);
    let mut s = state(&f);
    press(&mut s, "4j");
    assert_eq!(sel(&s), "t00004");
    let id = fixture::add_new_mail(&f.path, NOW + 5000).unwrap();
    s.apply_event(Event::ThreadsChanged {
        ids: vec![id.clone()],
        full_reload: false,
    });
    assert_eq!(s.win.rows[0].id, id, "new mail lands on top");
    assert_eq!(sel(&s), "t00004");
    assert_eq!(s.selected_index(), Some(5));
    assert_eq!(s.win.rows.len(), 41);
    assert_eq!(s.total, 41);
    let unread = s.unread_count().unwrap();
    // A full reload keeps it too.
    let id2 = fixture::add_new_mail(&f.path, NOW + 6000).unwrap();
    s.apply_event(Event::ThreadsChanged {
        ids: vec![],
        full_reload: true,
    });
    assert_eq!(s.win.rows[0].id, id2);
    assert_eq!(sel(&s), "t00004");
    assert_eq!(s.unread_count().unwrap(), unread + 1);
}

#[test]
fn a_removed_selected_thread_falls_back_to_its_neighbour_and_closes_the_reader() {
    let f = fx(10);
    let mut s = state(&f);
    press(&mut s, "3jl");
    assert_eq!(s.pane, Pane::Reader);
    Store::open(&f.path)
        .unwrap()
        .delete_thread("t00003")
        .unwrap();
    s.apply_event(Event::ThreadsChanged {
        ids: vec!["t00003".into()],
        full_reload: false,
    });
    assert_eq!(s.pane, Pane::List);
    assert!(s.reader.is_none());
    assert_eq!(sel(&s), "t00004");
    assert!(s.notice.is_some());
}

#[test]
fn open_reader_survives_a_re_read_of_its_thread() {
    let f = fx(10);
    let mut s = state(&f);
    press(&mut s, "l{");
    let before = s.reader.as_ref().unwrap().cursor;
    s.apply_event(Event::ThreadsChanged {
        ids: vec!["t00000".into()],
        full_reload: false,
    });
    assert_eq!(s.reader.as_ref().unwrap().cursor, before);
    assert_eq!(s.pane, Pane::Reader);
}

#[test]
fn offline_actions_say_so_and_destructive_ones_ignore_key_repeat() {
    let f = fx(5);
    let mut s = state(&f);
    // Offline (fixture mode) actions are refused and change nothing.
    press(&mut s, "a");
    assert_eq!(s.notice.as_deref(), Some("actions unavailable offline"));
    assert!(s.toast.is_none(), "nothing was applied");
    assert_eq!(s.total, 5);
    s.notice = None;
    let (consumed, fx_) = s.handle_key(key('a'), 3000, true);
    assert!(consumed && fx_.is_empty());
    assert_eq!(s.notice, None, "a repeat does nothing, not even a notice");
    // Navigation keeps repeating.
    s.handle_key(key('j'), 3100, true);
    assert_eq!(sel(&s), "t00001");
}

#[test]
fn help_closes_on_question_mark_and_leaves_escape_to_rune() {
    let f = fx(5);
    let mut s = state(&f);
    press(&mut s, "?");
    assert!(s.help);
    assert!(press_swallowed(&mut s, 'j'), "keys do not reach the list");
    assert_eq!(sel(&s), "t00000");
    press(&mut s, "?");
    assert!(!s.help);
    press(&mut s, "?");
    let (consumed, _) = s.handle_key(key('\u{1b}'), 9000, false);
    assert!(
        !consumed,
        "Esc stays unconsumed so Rune's modal dismissal runs"
    );
    assert!(!s.help);
}

fn press_swallowed(s: &mut State, c: char) -> bool {
    s.handle_key(key(c), 7000, false).0
}

#[test]
fn command_line_sets_keymap_and_resets_pending_input() {
    let f = fx(10);
    let mut s = state(&f);
    let fx_ = press(&mut s, ":");
    assert_eq!(s.mode, Mode::Command);
    assert_eq!(fx_, [Effect::FocusCmdline]);
    // In Command mode letters are not consumed: they go to the text field.
    assert!(!s.handle_key(key('s'), 2000, false).0);
    s.cmdline = rune::TextEdit::new("set keymap=gmail");
    let fx_ = press(&mut s, "\n");
    assert!(fx_.contains(&Effect::Blur));
    assert_eq!(s.mode, Mode::Normal);
    assert_eq!(s.preset, Preset::Gmail);
    assert_eq!(s.notice.as_deref(), Some("keymap: gmail"));
    // gmail: `o` opens, `u` goes back, and `3j` is not a count.
    press(&mut s, "o");
    assert_eq!(s.pane, Pane::Reader);
    press(&mut s, "u");
    assert_eq!(s.pane, Pane::List);
    press(&mut s, "3j");
    assert_eq!(sel(&s), "t00001");
    // Bad commands report instead of failing.
    s.run_command("frobnicate");
    assert!(s.notice.as_deref().unwrap().contains("unknown command"));
    s.run_command("set keymap=vim");
    assert_eq!(s.preset, Preset::Vim);
    assert_eq!(s.run_command("q"), [Effect::Quit]);
}

#[test]
fn escape_closes_the_command_line() {
    let f = fx(3);
    let mut s = state(&f);
    press(&mut s, ":");
    let (consumed, fx_) = s.handle_key(key('\u{1b}'), 100, false);
    assert!(consumed);
    assert_eq!(fx_, [Effect::Blur]);
    assert_eq!(s.mode, Mode::Normal);
    press(&mut s, ":");
    s.focus_lost_command_line();
    assert_eq!(s.mode, Mode::Normal, "the mode follows focus");
}

#[test]
fn keys_toml_errors_fall_back_to_defaults() {
    let k = Keys::from_toml("[normal.list]\nj = \"no_such_action\"\n");
    assert!(k.error.as_deref().unwrap().starts_with("keys.toml:"));
    let f = fx(3);
    let mut s = State::new(
        Some(Store::open_readonly(&f.path).unwrap()),
        None,
        Sync::Local,
        k,
    );
    assert!(s.config_error.is_some());
    press(&mut s, "j");
    assert_eq!(sel(&s), "t00001");
    let ok = Keys::from_toml("preset = \"gmail\"\n[normal.list]\nn = \"move_down\"\n");
    assert!(ok.error.is_none());
    let mut s = State::new(
        Some(Store::open_readonly(&f.path).unwrap()),
        None,
        Sync::Local,
        ok,
    );
    assert_eq!(s.preset, Preset::Gmail);
    press(&mut s, "n");
    assert_eq!(sel(&s), "t00001");
}

#[test]
fn an_empty_or_missing_database_is_a_state_not_a_panic() {
    let mut s = State::new(None, None, Sync::SignedOut, Keys::defaults());
    assert!(s.win.rows.is_empty() && s.selected.is_none());
    for k in "jkGgglJ}za".chars() {
        s.handle_key(key(k), 1, false);
    }
    assert_eq!(s.pane, Pane::List);
    assert_eq!(s.position_text(), "");
}

#[test]
fn sync_events_update_the_status() {
    let mut s = State::new(None, None, Sync::Starting, Keys::defaults());
    use mail_core::actor::{Phase, SyncState};
    s.apply_event(Event::SyncState(SyncState::Syncing {
        phase: Phase::Threads,
    }));
    assert_eq!(s.sync, Sync::Syncing);
    s.apply_event(Event::SyncState(SyncState::Error("boom".into())));
    assert_eq!(s.sync, Sync::Error("boom".into()));
    s.apply_event(Event::AuthRequired);
    assert_eq!(s.sync, Sync::SignedOut);
}

fn with_core(s: &mut State) -> mail_core::actor::CoreHandle {
    let other = tempfile::tempdir().unwrap();
    let writer = Store::open(&other.path().join("core.db")).unwrap();
    let gmail = GmailClient::with_base_url(Arc::new(StaticToken("x".into())), "http://127.0.0.1:1");
    let (core, _events) = Core::spawn(writer, gmail, SyncOptions::default());
    std::mem::forget(other);
    s.core = Some(core.clone());
    core
}

/// Rewrites a thread's messages with new labels or dates, as a sync would.
fn rewrite(path: &std::path::Path, id: &str, f: impl Fn(&mut mail_core::store::NewMessage)) {
    let mut w = Store::open(path).unwrap();
    let t = w.get_thread(id).unwrap().unwrap();
    let msgs: Vec<_> = t
        .messages
        .iter()
        .map(|m| {
            let mut n = mail_core::store::NewMessage {
                id: m.id.clone(),
                thread_id: m.thread_id.clone(),
                internal_date: m.internal_date,
                snippet: m.snippet.clone(),
                subject: m.subject.clone(),
                from: m.from.clone(),
                to: m.to.clone(),
                cc: m.cc.clone(),
                date_header: m.date_header.clone(),
                labels: m.labels.clone(),
            };
            f(&mut n);
            n
        })
        .collect();
    w.upsert_thread(id, None, &msgs).unwrap();
}

fn changed(s: &mut State, ids: &[&str]) {
    s.apply_event(Event::ThreadsChanged {
        ids: ids.iter().map(|i| i.to_string()).collect(),
        full_reload: false,
    });
}

#[test]
fn jumps_cover_the_visible_inbox_without_fetching_both_adjacent_pages() {
    use app::settings::Density;
    let f = fx(1200);
    for (density, visible) in [(Density::Comfortable, 10), (Density::Compact, 13)] {
        let mut s = state(&f);
        s.settings.density = density;
        s.on_visible(0..visible);
        for (keys, target, top) in [
            ("G", 1199, 1200 - visible),
            ("gg", 0, 0),
            ("700j", 700, 701 - visible),
            ("400k", 300, 300),
        ] {
            press(&mut s, keys);
            assert_eq!(s.selected_index(), Some(target));
            assert!(s.win.rows.len() <= 2 * (visible + 4));
            assert!(!s.on_visible(top..top + visible));
            for i in top..top + visible {
                assert_eq!(s.win.get(i).unwrap().id, format!("t{i:05}"));
            }
        }
        let start = s.win.base;
        let end = s.win.end();
        assert!(s.on_visible(start + 1..start + 1 + visible));
        assert!(s.win.base < start);
        assert_eq!(s.win.end(), end);
        let new_start = s.win.base;
        assert!(s.on_visible(end - visible - 1..end - 1));
        assert_eq!(s.win.base, new_start);
        assert!(s.win.end() > end);
        for i in new_start..s.win.end() {
            assert_eq!(s.win.get(i).unwrap().id, format!("t{i:05}"));
        }
        assert_eq!(sel(&s), "t00300");
    }
}

#[test]
fn a_big_mailbox_is_windowed_and_jumps_do_not_page_everything() {
    let f = fx(1200);
    let mut s = state(&f);
    press(&mut s, "G");
    assert_eq!(sel(&s), "t01199");
    assert_eq!((s.win.base, s.win.rows.len()), (1100, 100));
    press(&mut s, "gg");
    assert_eq!(
        (s.win.base, s.win.rows.len()),
        (0, 100),
        "a jump replaces the window"
    );
    press(&mut s, "700j");
    assert_eq!(sel(&s), "t00700");
    assert!(s.win.rows.len() <= 500);
    press(&mut s, "400k");
    assert_eq!(sel(&s), "t00300");
    assert_eq!(s.selected_index(), Some(300));
    // Scrolling away from the window with the wheel (on_visible_rows) pages or jumps.
    assert!(s.on_visible(900..912));
    assert!(s.win.get(905).is_some());
    // New mail above a window that does not start at 0 shifts its base, not its rows.
    let before = s.win.base;
    let id = fixture::add_new_mail(&f.path, NOW + 9000).unwrap();
    changed(&mut s, &[&id]);
    assert_eq!(s.win.base, before + 1);
    assert_eq!(s.total, 1201);
    assert_eq!(s.index_of("t00300"), Some(301));
    assert_eq!(
        sel(&s),
        "t00300",
        "selection stays on its thread outside the window"
    );
    assert_eq!(s.selected_index(), Some(301));
}

#[test]
fn a_selected_thread_whose_key_moves_far_down_stays_selected() {
    let f = fx(250);
    let mut s = state(&f);
    press(&mut s, "4j");
    rewrite(&f.path, "t00004", |m| m.internal_date = 5);
    changed(&mut s, &["t00004"]);
    assert_eq!(sel(&s), "t00004");
    assert_eq!(s.selected_index(), Some(249), "now the oldest");
    assert!(
        s.win.pos_of("t00004").is_some(),
        "the window was extended to reach it"
    );
    let ids: Vec<_> = s.win.rows.iter().map(|r| r.id.clone()).collect();
    let set: std::collections::HashSet<_> = ids.iter().collect();
    assert_eq!(set.len(), ids.len(), "no duplicate rows");
}

#[test]
fn j_and_k_step_from_where_an_archived_thread_sat() {
    let f = fx(20);
    let mut s = state(&f);
    press(&mut s, "5jl");
    assert_eq!(s.reader.as_ref().unwrap().detail.summary.id, "t00005");
    rewrite(&f.path, "t00005", |m| m.labels.retain(|l| l != "INBOX"));
    changed(&mut s, &["t00005"]);
    assert_eq!(s.pane, Pane::Reader, "still readable");
    assert_eq!(s.total, 19);
    press(&mut s, "J");
    assert_eq!(sel(&s), "t00006", "no thread skipped");
    // And K from a second archived reader goes to the one above.
    rewrite(&f.path, "t00006", |m| m.labels.retain(|l| l != "INBOX"));
    changed(&mut s, &["t00006"]);
    press(&mut s, "K");
    assert_eq!(sel(&s), "t00004");
}

fn long_thread(f: &Fx, n: usize) {
    let mut w = Store::open(&f.path).unwrap();
    let msgs: Vec<_> = (0..n)
        .map(|k| mail_core::store::NewMessage {
            id: format!("big-{k:02}"),
            thread_id: "big".into(),
            internal_date: NOW + 100_000 + k as i64,
            snippet: format!("msg {k}"),
            subject: "Big".into(),
            from: "A <a@x.org>".into(),
            to: "me@x.org".into(),
            cc: String::new(),
            date_header: String::new(),
            labels: vec!["INBOX".into()],
        })
        .collect();
    w.upsert_thread("big", None, &msgs).unwrap();
}

fn fetches(fx: &[Effect]) -> Vec<&str> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::FetchBody(id) => Some(id.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn body_requests_are_throttled_queued_in_order_and_failed_ones_retried() {
    let f = fx(5);
    long_thread(&f, 30);
    let mut s = state(&f);
    let core = with_core(&mut s);
    assert_eq!(sel(&s), "big");
    let fx0 = press(&mut s, "l");
    // Only the last message is expanded at open.
    assert_eq!(fetches(&fx0), ["big-29"]);
    let fx1 = press(&mut s, "zR");
    assert_eq!(
        fetches(&fx1),
        ["big-00", "big-01", "big-02"],
        "4 in flight in total"
    );
    let queued = |s: &State| {
        s.bodies
            .values()
            .filter(|b| **b == BodyState::Queued)
            .count()
    };
    assert_eq!(queued(&s), 26);
    // A failure frees a slot: the next in display order goes out.
    let fx2 = s.apply_event(Event::BodyFailed {
        id: "big-00".into(),
        offline: false,
    });
    assert_eq!(fetches(&fx2), ["big-03"]);
    assert_eq!(
        s.bodies.get("big-00"),
        Some(&BodyState::Failed { offline: false })
    );
    // Expanding the failed message again retries it (it holds the cursor after `gg`-less zM/za).
    {
        let r = s.reader.as_mut().unwrap();
        r.cursor = 0;
    }
    press(&mut s, "za");
    let fx3 = press(&mut s, "za");
    // Retried, but all four slots are busy: it waits at the front of the queue.
    assert!(fetches(&fx3).is_empty());
    assert_eq!(s.bodies.get("big-00"), Some(&BodyState::Queued));
    let fx4 = s.apply_event(Event::BodyFailed {
        id: "big-01".into(),
        offline: false,
    });
    assert_eq!(
        fetches(&fx4),
        ["big-00"],
        "display order: the retried message goes first"
    );
    core.shutdown();
}

#[test]
fn failed_offline_bodies_are_asked_again_when_the_connection_returns() {
    use mail_core::actor::{Phase, SyncState};
    let f = fx(5);
    let mut s = state(&f);
    let core = with_core(&mut s);
    press(&mut s, "l");
    s.apply_event(Event::SyncState(SyncState::Offline));
    s.apply_event(Event::BodyFailed {
        id: "t00000-2".into(),
        offline: true,
    });
    // Only messages without a body are requested; t00000-1 is collapsed, expand it.
    press(&mut s, "zR");
    s.apply_event(Event::BodyFailed {
        id: "t00000-1".into(),
        offline: true,
    });
    let fx_ = s.apply_event(Event::SyncState(SyncState::Syncing {
        phase: Phase::Listing,
    }));
    assert_eq!(fetches(&fx_), ["t00000-1"]);
    core.shutdown();
}

#[test]
fn help_lets_command_chords_through() {
    let f = fx(3);
    let mut s = state(&f);
    press(&mut s, "?");
    assert!(!s.handle_key(Key::cmd('c'), 1, false).0);
    assert!(s.help, "still open");
    assert!(s.handle_key(key('j'), 2, false).0);
}

#[test]
fn a_thread_change_and_a_body_event_for_the_open_thread_refresh_once() {
    let f = fx(5);
    let mut s = state(&f);
    press(&mut s, "l");
    let rev = |s: &State| {
        s.reader
            .as_ref()
            .unwrap()
            .msg_rev
            .get("t00000-1")
            .copied()
            .unwrap_or(0)
    };
    Store::open(&f.path)
        .unwrap()
        .set_body(
            "t00000-1",
            &ParsedMessage {
                text: Some("late".into()),
                ..ParsedMessage::default()
            },
            b"",
        )
        .unwrap();
    s.apply_events(vec![
        Event::BodyReady("t00000-1".into()),
        Event::ThreadsChanged {
            ids: vec!["t00000".into()],
            full_reload: false,
        },
    ]);
    assert_eq!(rev(&s), 1, "one re-read, one revision");
    // A backfill event that changes nothing visible leaves the state clean.
    s.dirty = false;
    let rows_rev = s.rows_rev;
    changed(&mut s, &["t00003"]);
    assert!(!s.dirty);
    assert_eq!(s.rows_rev, rows_rev);
}

fn unread_snapshot(f: &Fx) -> Vec<String> {
    Store::open_readonly(&f.path)
        .unwrap()
        .unread_thread_ids("INBOX")
        .unwrap()
}

#[test]
fn changes_arriving_while_the_unread_set_loads_are_not_lost() {
    let f = fx(40);
    let mut s = State::new(
        Some(Store::open_readonly(&f.path).unwrap()),
        None,
        Sync::Local,
        Keys::defaults(),
    );
    assert_eq!(s.unread_count(), None);
    let snapshot = unread_snapshot(&f);
    let id = fixture::add_new_mail(&f.path, NOW + 5000).unwrap();
    changed(&mut s, &[&id]);
    assert_eq!(s.unread_count(), None, "still loading");
    assert!(!s.set_unread(snapshot.clone()));
    assert_eq!(s.unread_count(), Some(snapshot.len() + 1));
    assert!(s.unread_touched.is_empty());
}

#[test]
fn a_full_reload_during_the_unread_load_asks_for_another_load() {
    let f = fx(40);
    let mut s = State::new(
        Some(Store::open_readonly(&f.path).unwrap()),
        None,
        Sync::Local,
        Keys::defaults(),
    );
    s.reload_list();
    let snapshot = unread_snapshot(&f);
    fixture::add_new_mail(&f.path, NOW + 5000).unwrap();
    s.apply_event(Event::ThreadsChanged {
        ids: vec![],
        full_reload: true,
    });
    assert!(s.set_unread(snapshot), "the snapshot predates the reload");
    assert_eq!(s.unread_count(), None);
    assert!(!s.set_unread(unread_snapshot(&f)));
    assert_eq!(s.unread_count(), Some(unread_snapshot(&f).len()));
}

#[test]
fn j_on_the_last_thread_and_k_on_the_first_stop_with_a_notice() {
    let f = fx(3);
    let mut s = state(&f);
    press(&mut s, "l");
    press(&mut s, "K");
    assert_eq!(s.notice.as_deref(), Some("first thread"));
    assert_eq!(sel(&s), "t00000");
    press(&mut s, "2J");
    assert_eq!(sel(&s), "t00002");
    s.reader.as_mut().unwrap().cursor = 0;
    press(&mut s, "J");
    assert_eq!(s.notice.as_deref(), Some("last thread"));
    assert_eq!(
        s.reader.as_ref().unwrap().cursor,
        0,
        "the reader stayed as it was"
    );
}

#[test]
fn a_stopped_core_ends_pending_body_loads() {
    let f = fx(5);
    let other = tempfile::tempdir().unwrap();
    let writer = Store::open(&other.path().join("core.db")).unwrap();
    let gmail = GmailClient::with_base_url(Arc::new(StaticToken("x".into())), "http://127.0.0.1:1");
    let (core, _events) = Core::spawn(writer, gmail, SyncOptions::default());
    let mut s = state(&f);
    s.core = Some(core);
    press(&mut s, "l");
    press(&mut s, "zR");
    s.apply_event(Event::Stopped);
    let b = &s.bodies;
    assert!(
        b.values()
            .all(|b| *b != BodyState::Loading && *b != BodyState::Queued),
        "{b:?}"
    );
    assert_eq!(b.get("t00000-1"), Some(&BodyState::Stopped));
}

#[test]
fn preset_switch_preserves_reader_and_search_and_rebuilds_effective_overrides() {
    let f = fx(5);
    let mut s = State::new(
        Some(Store::open_readonly(&f.path).unwrap()),
        None,
        Sync::Local,
        Keys::from_toml("[gmail.normal.list]\nj='none'\nn='move_down'"),
    );
    press(&mut s, "Vj");
    s.handle_key(Key::cmd('k'), 2000, false);
    press(&mut s, "\u{1b}");
    assert_eq!(s.mode, Mode::Visual);
    assert_eq!(s.visual_bounds(), Some((0, 1)));
    press(&mut s, ":");
    s.cmdline = rune::TextEdit::new("set keymap=gmail");
    press(&mut s, "\n");
    assert_eq!(s.preset, Preset::Gmail);
    assert_eq!(s.mode, Mode::Normal);
    assert!(s.visual.is_none());
    press(&mut s, "j");
    assert_eq!(sel(&s), "t00001");
    press(&mut s, "n");
    assert_eq!(sel(&s), "t00002");

    press(&mut s, "o");
    let effects = s.submit_search("welcome");
    let generation = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::RunSearch { generation, .. } => Some(*generation),
            _ => None,
        })
        .unwrap();
    let hits = s.db.as_ref().unwrap().search("welcome", 10).unwrap();
    s.complete_search(generation, Ok(hits));
    press(&mut s, "o");
    assert_eq!(s.reader_thread_id(), Some("t00000"));
    s.handle_key(Key::cmd('k'), 2000, false);
    s.palette.as_mut().unwrap().edit = rune::TextEdit::new("Switch to Vim");
    press(&mut s, "\n");
    assert_eq!(s.preset, Preset::Vim);
    assert_eq!(s.reader_thread_id(), Some("t00000"));
    assert_eq!(s.listing_selected(), Some("t00000"));
    assert_eq!(s.search.results.as_ref().unwrap().query, "welcome");
    s.dismiss_search();
    assert_eq!(s.reader_thread_id(), Some("t00002"));
}

#[test]
fn preset_commands_stay_out_of_editor_and_recovery_and_resolve_palette_collisions_explicitly() {
    use app::compose::Decision;
    use app::palette::Target;
    let f = fx(5);
    Store::open(&f.path)
        .unwrap()
        .upsert_labels(&[mail_core::gmail::Label {
            id: "Label_switch".into(),
            name: "Switch to Gmail".into(),
            kind: "user".into(),
        }])
        .unwrap();
    let mut s = state(&f);
    s.handle_key(Key::cmd('k'), 2000, false);
    s.palette.as_mut().unwrap().edit = rune::TextEdit::new("Switch to Gmail");
    press(&mut s, "\n");
    assert!(s.palette.is_some());
    assert_eq!(s.preset, Preset::Vim);
    s.choose_completion_target(Target::Preset(Preset::Gmail));
    assert_eq!(s.preset, Preset::Gmail);
    assert_eq!(sel(&s), "t00000");

    press(&mut s, "c");
    s.handle_key(Key::cmd('k'), 2100, false);
    assert!(
        s.completion_rows()
            .iter()
            .all(|row| !matches!(row.target, Target::Preset(_)))
    );
    s.close_palette();
    s.run_command("set keymap=vim");
    assert_eq!(s.preset, Preset::Gmail);
    assert!(s.writing.editor.is_some());
    let mut s = state(&f);
    s.run_command("set keymap=gmail");
    s.writing.decision = Some(Decision::Recover("fixture-draft".into()));
    s.handle_key(Key::cmd('k'), 2200, false);
    s.run_command("set keymap=vim");
    assert!(s.palette.is_none());
    assert_eq!(
        s.writing.decision,
        Some(Decision::Recover("fixture-draft".into()))
    );
    assert_eq!(s.preset, Preset::Gmail);
}

#[test]
fn help_navigation_captures_mail_keys_and_toggles_on_the_effective_override() {
    use app::help::Scroll;
    let f = fx(5);
    let mut s = State::new(
        Some(Store::open_readonly(&f.path).unwrap()),
        None,
        Sync::Local,
        Keys::from_toml("[normal.list]\n'?'='none'\nH='help'"),
    );
    press(&mut s, "H");
    assert!(s.help);
    assert_eq!(
        s.handle_key(Key::plain(Code::PageDown), 2100, true),
        (true, vec![Effect::ScrollHelp(Scroll::Pages(1))])
    );
    assert_eq!(
        press(&mut s, "j"),
        vec![Effect::ScrollHelp(Scroll::Lines(1))]
    );
    assert_eq!(sel(&s), "t00000");
    press(&mut s, "?");
    assert!(s.help);
    press(&mut s, "H");
    assert!(!s.help);
}

#[test]
fn inbox_slots_preserve_viewport_and_reveal_a_moved_visible_selection() {
    let f = fx(120);
    let mut s = state(&f);
    press(&mut s, "55j");
    s.on_visible(50..62);
    let new = fixture::add_new_mail(&f.path, NOW + 9000).unwrap();
    let effects = s.apply_event(Event::ThreadsChanged {
        ids: vec![new],
        full_reload: false,
    });
    assert!(effects.contains(&Effect::ShiftListRows(1)));
    assert_eq!(sel(&s), "t00055");

    rewrite(&f.path, "t00055", |m| m.internal_date = NOW + 10_000);
    let effects = s.apply_event(Event::ThreadsChanged {
        ids: vec!["t00055".into()],
        full_reload: false,
    });
    assert!(effects.contains(&Effect::ScrollList("t00055".into())));
    assert_eq!(s.selected_index(), Some(0));

    s.on_visible(50..62);
    rewrite(&f.path, "t00055", |m| m.internal_date = 0);
    let effects = s.apply_event(Event::ThreadsChanged {
        ids: vec!["t00055".into()],
        full_reload: false,
    });
    assert!(!effects.contains(&Effect::ScrollList("t00055".into())));
    assert_eq!(sel(&s), "t00055");
}

#[test]
fn delayed_hint_keeps_last_page_selection_inside_the_inbox() {
    let f = fx(1200);
    let mut s = state(&f);
    press(&mut s, "G");
    assert_eq!(s.win.base, 1100);
    rewrite(&f.path, "t01199", |m| m.labels.retain(|l| l != "INBOX"));
    // An earlier event reaches the UI after the archive committed.
    changed(&mut s, &["t00000"]);
    assert_eq!(s.total, 1199);
    assert_eq!(s.win.end(), s.total);
    assert_eq!(sel(&s), "t01198");
    press(&mut s, "k");
    assert_eq!(sel(&s), "t01197");
    changed(&mut s, &["t01199"]);
    assert_eq!(sel(&s), "t01197");
    assert_eq!(s.selected_index(), Some(1197));
}

#[test]
fn delayed_hint_preserves_a_surviving_selection_when_the_first_loaded_row_leaves() {
    let f = fx(600);
    let mut s = state(&f);
    press(&mut s, "350j");
    assert_eq!(s.win.base, 300);
    rewrite(&f.path, "t00300", |m| m.labels.retain(|l| l != "INBOX"));
    changed(&mut s, &["t00000"]);
    assert_eq!(s.total, 599);
    assert_eq!(sel(&s), "t00350");
    assert_eq!(s.selected_index(), Some(349));
    assert_eq!(s.win.get(300).unwrap().id, "t00301");
    changed(&mut s, &["t00300"]);
    assert_eq!(s.selected_index(), Some(349));
}
