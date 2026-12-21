//! M2 slice B: acting on mail. Reducer tests against a real Core whose Gmail
//! client points at a refused port: the optimistic local change is visible
//! immediately even though sending never succeeds. No Rune, no window.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use app::fixture;
use app::reduce::{Effect, picker_matches};
use app::state::{Keys, Pane, Pick, State, Sync, TOAST_MS};
use keymap::{Code, Key, Mode, Preset};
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

/// A State over the fixture db with no core: offline/fixture mode.
fn offline(f: &Fx) -> State {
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

fn labels(f: &Fx, thread: &str, msg: &str) -> Vec<String> {
    Store::open_readonly(&f.path)
        .unwrap()
        .get_thread(thread)
        .unwrap()
        .unwrap()
        .messages
        .iter()
        .find(|m| m.id == msg)
        .unwrap()
        .labels
        .clone()
}

fn inbox_len(f: &Fx) -> usize {
    Store::open_readonly(&f.path)
        .unwrap()
        .count_threads("INBOX")
        .unwrap() as usize
}

/// Whether the thread still carries INBOX (on any message).
fn in_inbox(f: &Fx, thread: &str) -> bool {
    Store::open_readonly(&f.path)
        .unwrap()
        .get_thread(thread)
        .unwrap()
        .unwrap()
        .messages
        .iter()
        .any(|m| m.labels.iter().any(|l| l == "INBOX"))
}

#[test]
fn archive_is_optimistic_shows_a_toast_and_undo_reverts() {
    let f = fixture_db(5);
    let (mut s, rx) = online(&f);
    press(&mut s, "a");
    // the toast names the group and the undo key
    let toast = s.toast_text().unwrap();
    assert_eq!(toast, "Archived 1 · u to undo");
    let group = s.toast.as_ref().unwrap().group;
    assert!(group.0 >= 1);
    // the optimistic local change lands through the core's event, even
    // though sending can never succeed
    pump(&mut s, &rx, |s| s.total == 4 && s.ops_pending == 1);
    assert_eq!(inbox_len(&f), 4);
    assert!(!labels(&f, "t00000", "t00000-0").contains(&"INBOX".to_string()));
    // undo: the change is reverted locally, right away. If the sender had
    // already marked the op in flight, the undo leaves a restore row instead
    // of dropping the op, so the queue may still hold one entry.
    press(&mut s, "u");
    assert!(s.toast.is_none(), "the toast goes with the action");
    pump(&mut s, &rx, |s| s.total == 5);
    assert!(s.ops_pending <= 1);
    assert_eq!(inbox_len(&f), 5);
    assert!(labels(&f, "t00000", "t00000-0").contains(&"INBOX".to_string()));
}

#[test]
fn a_count_acts_on_the_selected_thread_and_the_next_ones() {
    let f = fixture_db(6);
    let (mut s, rx) = online(&f);
    press(&mut s, "2j3a");
    assert_eq!(s.toast_text().unwrap(), "Archived 3 · u to undo");
    pump(&mut s, &rx, |s| s.total == 3 && s.ops_pending == 3);
    for id in ["t00002", "t00003", "t00004"] {
        assert!(!in_inbox(&f, id), "{id} should be archived");
    }
    assert!(in_inbox(&f, "t00001"));
}

#[test]
fn archive_in_the_reader_auto_advances_and_the_end_returns_to_the_list() {
    let f = fixture_db(5);
    let (mut s, rx) = online(&f);
    press(&mut s, "la");
    // the next thread opens in the same key press; the prefetched document
    // makes it instant in the real app
    assert_eq!(s.pane, Pane::Reader);
    assert_eq!(
        s.reader.as_ref().unwrap().detail.summary.id,
        "t00001",
        "auto-advance opens the next thread"
    );
    pump(&mut s, &rx, |s| s.total == 4);
    // from the list: the last thread, archived, is the end of the line
    press(&mut s, "hGla");
    assert_eq!(s.pane, Pane::List, "no next thread: back to the list");
    assert!(s.reader.is_none());
    assert_eq!(s.toast_text().unwrap(), "Archived 1 · u to undo");
    pump(&mut s, &rx, |s| s.total == 3);
    // a count in the reader is ignored: the open thread alone
    press(&mut s, "kl3a");
    assert_eq!(
        s.reader.as_ref().unwrap().detail.summary.id,
        "t00003",
        "the neighbour opens after the archive"
    );
    pump(&mut s, &rx, |s| s.total == 2);
}

#[test]
fn spam_marks_the_thread_and_drops_inbox() {
    let f = fixture_db(4);
    let (mut s, rx) = online(&f);
    press(&mut s, "!");
    assert_eq!(s.toast_text().unwrap(), "Marked spam 1 · u to undo");
    pump(&mut s, &rx, |s| s.total == 3);
    let l = labels(&f, "t00000", "t00000-0");
    assert!(l.contains(&"SPAM".to_string()) && !l.contains(&"INBOX".to_string()));
}

#[test]
fn star_toggles_from_the_current_state() {
    let f = fixture_db(4);
    let (mut s, rx) = online(&f);
    press(&mut s, "s");
    assert_eq!(s.toast_text().unwrap(), "Starred 1 · u to undo");
    // starring keeps the thread in the inbox; watch the store for the change
    let starred = || labels(&f, "t00000", "t00000-2").contains(&"STARRED".to_string());
    pump(&mut s, &rx, |_| starred());
    assert!(starred());
    // star lands on the last message, as Gmail does
    assert!(!labels(&f, "t00000", "t00000-0").contains(&"STARRED".to_string()));
    // the second press reads the new state and unstarrs
    press(&mut s, "s");
    assert_eq!(s.toast_text().unwrap(), "Unstarred 1 · u to undo");
    pump(&mut s, &rx, |_| !starred());
    assert!(!starred());
}

#[test]
fn explicit_open_marks_the_conversation_read_and_keeps_unread_messages_expanded() {
    let f = fixture_db(4);
    let id = "t00000";
    let first = "t00000-0";
    Store::open(&f.path)
        .unwrap()
        .apply_label_change(first, &["UNREAD".into()], &[])
        .unwrap();
    let (mut s, rx) = online(&f);
    let unread = || labels(&f, id, first).contains(&"UNREAD".to_string());
    assert!(unread());
    press(&mut s, "jk");
    s.apply_event(Event::ThreadsChanged {
        ids: vec![id.to_string()],
        full_reload: false,
    });
    assert!(unread());
    assert_eq!(
        Store::open_readonly(&f.path)
            .unwrap()
            .pending_count()
            .unwrap(),
        0
    );

    press(&mut s, "\n");
    assert_eq!(s.pane, Pane::Reader);
    pump(&mut s, &rx, |s| {
        s.reader
            .as_ref()
            .is_some_and(|r| !r.detail.summary.unread())
    });
    assert!(!unread());
    assert!(s.reader.as_ref().unwrap().expanded.contains(first));
    assert!(s.toast.is_none());
    assert!(s.core.take().unwrap().shutdown_wait(Duration::from_secs(3)));
}

#[test]
fn toggle_read_marks_read_then_unread_on_the_last_message() {
    let f = fixture_db(4);
    let (mut s, rx) = online(&f);
    // t00000 is unread in the fixture
    let unread = |m: &str| labels(&f, "t00000", m).contains(&"UNREAD".to_string());
    press(&mut s, "m");
    assert_eq!(s.toast_text().unwrap(), "Marked read 1 · u to undo");
    // the toggle reads the state's row, so wait for the re-read to land too
    pump(&mut s, &rx, |s| {
        s.win
            .rows
            .iter()
            .find(|r| r.id == "t00000")
            .is_some_and(|r| !r.unread())
    });
    pump(&mut s, &rx, |_| !unread("t00000-0") && !unread("t00000-2"));
    // unread comes back on the last message only, as Gmail does
    press(&mut s, "m");
    assert_eq!(s.toast_text().unwrap(), "Marked unread 1 · u to undo");
    pump(&mut s, &rx, |s| {
        s.win
            .rows
            .iter()
            .find(|r| r.id == "t00000")
            .is_some_and(|r| r.unread())
    });
    pump(&mut s, &rx, |_| unread("t00000-2"));
    assert!(unread("t00000-2"));
    assert!(!unread("t00000-0"));
}

#[test]
fn the_visual_range_applies_together_and_returns_to_normal() {
    let f = fixture_db(6);
    let (mut s, rx) = online(&f);
    press(&mut s, "V");
    assert_eq!(s.mode, Mode::Visual);
    press(&mut s, "2j");
    // anchor t00000, head t00002: three rows are in the range
    assert!(s.visual_row(0) && s.visual_row(1) && s.visual_row(2));
    assert!(!s.visual_row(3));
    press(&mut s, "a");
    assert_eq!(s.mode, Mode::Normal, "the action leaves visual mode");
    assert!(s.visual.is_none());
    assert_eq!(s.toast_text().unwrap(), "Archived 3 · u to undo");
    pump(&mut s, &rx, |s| s.total == 3);
    assert_eq!(inbox_len(&f), 3);
}

#[test]
fn visual_escape_cancels_without_applying() {
    let f = fixture_db(5);
    let (mut s, _rx) = online(&f);
    press(&mut s, "Vj");
    assert!(s.visual_row(0) && s.visual_row(1));
    press(&mut s, "\u{1b}");
    assert_eq!(s.mode, Mode::Normal);
    assert!(s.visual.is_none());
    assert_eq!(s.total, 5);
    assert!(s.toast.is_none() && s.ops_pending == 0);
}

#[test]
fn the_gmail_marked_set_acts_together_and_clears() {
    let f = fixture_db(6);
    let (mut s, rx) = online_gmail(&f);
    assert_eq!(s.preset, Preset::Gmail);
    press(&mut s, "x");
    assert!(s.marked.contains("t00000"));
    press(&mut s, "jx");
    assert!(s.marked.contains("t00001"));
    press(&mut s, "e");
    assert!(s.marked.is_empty(), "the acted-on marks clear");
    assert_eq!(s.toast_text().unwrap(), "Archived 2 · z to undo");
    pump(&mut s, &rx, |s| s.total == 4);
    // x toggles off: the third press unmarks
    press(&mut s, "xjx");
    press(&mut s, "x");
    assert!(!s.marked.contains("t00002"));
    press(&mut s, "e");
    assert_eq!(s.toast_text().unwrap(), "Archived 1 · z to undo");
}

#[test]
fn a_failed_group_shows_a_notice_and_drops_the_toast() {
    let f = fixture_db(5);
    let (mut s, rx) = online(&f);
    press(&mut s, "a");
    pump(&mut s, &rx, |s| s.total == 4 && s.ops_pending == 1);
    let group = s.toast.as_ref().unwrap().group;
    // what the core sends when the send fails permanently: the revert hint
    // first, then the failure
    s.apply_event(Event::ThreadsChanged {
        ids: vec!["t00000".into()],
        full_reload: false,
    });
    s.apply_event(Event::OpFailed {
        group,
        thread: "t00000".into(),
        reason: "gmail api returned 400: nope".into(),
    });
    assert_eq!(
        s.notice.as_deref(),
        Some("Could not archive: gmail api returned 400: nope")
    );
    assert!(s.toast.is_none());
    // a failure of the undo itself is named too: act again, undo, fail it
    press(&mut s, "a");
    pump(&mut s, &rx, |s| s.ops_pending == 2);
    press(&mut s, "u");
    let undo_group = *s.undo_groups.back().unwrap();
    s.apply_event(Event::OpFailed {
        group: undo_group,
        thread: "t00001".into(),
        reason: "boom".into(),
    });
    assert_eq!(s.notice.as_deref(), Some("Could not undo: boom"));
}

#[test]
fn ops_pending_drives_the_status_text() {
    let f = fixture_db(3);
    let (mut s, _rx) = online(&f);
    s.apply_event(Event::OpsPending(3));
    assert_eq!(s.ops_text(), "3 pending");
    s.apply_event(Event::OpsPending(0));
    assert_eq!(s.ops_text(), "");
}

#[test]
fn the_toast_expires_but_undo_keeps_working() {
    let f = fixture_db(3);
    let (mut s, rx) = online(&f);
    press(&mut s, "a");
    pump(&mut s, &rx, |s| s.total == 2);
    assert!(s.toast_text().is_some());
    s.now_ms += TOAST_MS + 1;
    assert!(
        s.toast_text().is_none(),
        "the toast is gone from the screen"
    );
    // past the toast, u still reverts the unsent op
    press(&mut s, "u");
    pump(&mut s, &rx, |s| s.total == 3);
}

#[test]
fn offline_actions_change_nothing_but_visual_and_picker_work() {
    let f = fixture_db(4);
    let mut s = offline(&f);
    press(&mut s, "a");
    assert_eq!(s.notice.as_deref(), Some("actions unavailable offline"));
    assert!(s.toast.is_none());
    assert_eq!(inbox_len(&f), 4);
    // visual selection still extends (for testing the range machinery)
    press(&mut s, "Vj");
    assert!(s.visual_row(0) && s.visual_row(1));
    press(&mut s, "\u{1b}");
    // the picker opens from the fixture's labels; Enter is refused offline
    press(&mut s, "t");
    assert_eq!(s.mode, Mode::Insert);
    let p = s.picker.as_ref().unwrap();
    assert_eq!(p.pick, Pick::AddLabel);
    // the visual j above moved the head to t00001: it is the target
    assert_eq!(p.targets.as_ref(), ["t00001"]);
    let names: Vec<&str> = p.labels.iter().map(|(_, n)| n.as_str()).collect();
    assert!(names.contains(&"Work") && names.contains(&"Travel") && names.contains(&"Starred"));
    s.picker.as_mut().unwrap().filter = rune::TextEdit::new("tra");
    let rows = s.picker_rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, "Travel");
    press(&mut s, "\n");
    assert_eq!(s.mode, Mode::Normal);
    assert!(s.picker.is_none());
    assert_eq!(s.notice.as_deref(), Some("actions unavailable offline"));
    assert_eq!(inbox_len(&f), 4);
    // undo offline says so too
    press(&mut s, "u");
    assert_eq!(s.notice.as_deref(), Some("actions unavailable offline"));
}

#[test]
fn the_label_picker_applies_the_best_match() {
    let f = fixture_db(4);
    let (mut s, rx) = online(&f);
    press(&mut s, "t");
    assert_eq!(s.mode, Mode::Insert);
    assert_eq!(s.picker.as_ref().unwrap().targets.as_ref(), ["t00000"]);
    s.picker.as_mut().unwrap().filter = rune::TextEdit::new("Rec");
    press(&mut s, "\n");
    assert_eq!(s.mode, Mode::Normal);
    assert!(s.picker.is_none());
    assert_eq!(s.toast_text().unwrap(), "Labeled 1 · u to undo");
    pump(&mut s, &rx, |_| {
        labels(&f, "t00000", "t00000-0").contains(&"Label_12".to_string())
    });
    assert!(labels(&f, "t00000", "t00000-0").contains(&"Label_12".to_string()));
}

#[test]
fn move_labels_and_archives_and_auto_advances_from_the_reader() {
    let f = fixture_db(5);
    let (mut s, rx) = online(&f);
    press(&mut s, "lM");
    let p = s.picker.as_ref().unwrap();
    assert_eq!(p.pick, Pick::MoveToLabel);
    assert_eq!(p.targets.as_ref(), ["t00000"]);
    s.picker.as_mut().unwrap().filter = rune::TextEdit::new("wor");
    press(&mut s, "\n");
    // moved out of the inbox: auto-advance opened the next thread
    assert_eq!(s.pane, Pane::Reader);
    assert_eq!(s.reader.as_ref().unwrap().detail.summary.id, "t00001");
    assert_eq!(s.toast_text().unwrap(), "Moved 1 · u to undo");
    pump(&mut s, &rx, |s| s.total == 4);
    let l = labels(&f, "t00000", "t00000-0");
    assert!(l.contains(&"Label_10".to_string()));
    assert!(!l.contains(&"INBOX".to_string()));
}

#[test]
fn command_line_label_and_move_apply_directly() {
    let f = fixture_db(4);
    let (mut s, rx) = online(&f);
    s.run_command("label Travel");
    pump(&mut s, &rx, |_| {
        labels(&f, "t00000", "t00000-0").contains(&"Label_11".to_string())
    });
    assert_eq!(s.toast_text().unwrap(), "Labeled 1 · u to undo");
    // `:move` also archives; an unknown label is a notice, nothing more
    s.run_command("move Receipts");
    pump(&mut s, &rx, |s| s.total == 3);
    let l = labels(&f, "t00000", "t00000-0");
    assert!(l.contains(&"Label_12".to_string()) && !l.contains(&"INBOX".to_string()));
    s.run_command("label nosuch");
    assert_eq!(s.notice.as_deref(), Some("no label \"nosuch\""));
}

#[test]
fn undo_with_nothing_to_do_says_so() {
    let f = fixture_db(3);
    let (mut s, _rx) = online(&f);
    press(&mut s, "u");
    assert_eq!(s.notice.as_deref(), Some("nothing to undo"));
}

#[test]
fn destructive_actions_ignore_key_repeat() {
    let f = fixture_db(4);
    let (mut s, _rx) = online(&f);
    let (consumed, fx_) = s.handle_key(key('a'), 2000, true);
    assert!(consumed && fx_.is_empty());
    assert!(s.toast.is_none() && s.ops_pending == 0);
    assert_eq!(inbox_len(&f), 4);
    // navigation still repeats
    s.handle_key(key('j'), 2100, true);
    assert_eq!(s.selected.as_deref(), Some("t00001"));
}

#[test]
fn the_picker_filter_is_a_fuzzy_subsequence() {
    let labels = vec![
        ("Label_10".into(), "Work".into()),
        ("Label_11".into(), "Travel".into()),
        ("Label_12".into(), "Receipts".into()),
        ("Label_13".into(), "Mailing lists".into()),
    ];
    // empty filter keeps the store's order
    assert_eq!(picker_matches(&labels, "").len(), 4);
    // a prefix beats a scattered subsequence
    let m = picker_matches(&labels, "ml");
    assert_eq!(m[0].1, "Mailing lists");
    assert_eq!(m.len(), 1);
    let m = picker_matches(&labels, "TRV");
    assert_eq!(m[0].1, "Travel");
    assert!(picker_matches(&labels, "zzz").is_empty());
}

#[test]
fn counted_picker_keeps_the_whole_range_and_clamps_at_the_end() {
    let f = fixture_db(700);
    let mut s = offline(&f);

    press(&mut s, "400t");
    let targets = &s.picker.as_ref().unwrap().targets;
    let expected: Vec<_> = (0..400).map(|i| format!("t{i:05}")).collect();
    assert_eq!(targets.as_ref(), expected);
    press(&mut s, "\u{1b}650j200M");
    let picker = s.picker.as_ref().unwrap();
    let expected: Vec<_> = (650..700).map(|i| format!("t{i:05}")).collect();
    assert_eq!(picker.pick, Pick::MoveToLabel);
    assert_eq!(picker.targets.as_ref(), expected);
}

#[test]
fn visual_bounds_use_absolute_indexes_when_the_anchor_is_off_window() {
    let f = fixture_db(1_000);
    let mut s = offline(&f);
    press(&mut s, "200jVG");

    assert!(s.win.base > 200);
    assert_eq!(s.visual_bounds(), Some((200, 999)));
    assert!(s.visual_row(998));
    assert!(!s.visual_row(199));
    press(&mut s, "t");
    let picker = s.picker.as_ref().unwrap();
    let expected: Vec<_> = (200..1_000).map(|i| format!("t{i:05}")).collect();
    assert_eq!(picker.targets.as_ref(), expected);
}

#[test]
fn rapid_undo_consumes_two_actions_in_reverse_order() {
    let f = fixture_db(5);
    let (mut s, rx) = online(&f);
    press(&mut s, "aja");
    let groups: Vec<_> = s
        .undo_history
        .iter()
        .rev()
        .map(|action| action.group)
        .collect();
    assert_eq!(groups.len(), 2);

    press(&mut s, "uu");
    assert!(s.undo_history.is_empty());
    assert!(s.toast.is_none());
    let mut undone = Vec::new();
    while undone.len() < 2 {
        let event = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        if let Event::Undone { group, ok } = event {
            assert!(ok);
            undone.push(group);
        }
        s.apply_event(event);
    }
    assert_eq!(undone, groups);
    assert_eq!(inbox_len(&f), 5);
}

#[test]
fn undo_skips_an_expired_action() {
    let f = fixture_db(5);
    let (mut s, rx) = online(&f);
    press(&mut s, "a");
    pump(&mut s, &rx, |s| s.total == 4);
    s.undo_history.front_mut().unwrap().at_ms -= mail_core::store::UNDO_WINDOW_MS + 1;

    press(&mut s, "u");
    assert!(s.undo_history.is_empty());
    assert_eq!(s.notice.as_deref(), Some("nothing to undo"));
    assert_eq!(inbox_len(&f), 4);
}

#[test]
fn counted_picker_starts_at_the_selected_id_when_new_mail_arrives() {
    let f = fixture_db(500);
    let mut s = offline(&f);
    let original = s.selected.clone().unwrap();
    let mut writer = Store::open(&f.path).unwrap();
    writer
        .upsert_thread(
            "new",
            None,
            &[mail_core::store::NewMessage {
                id: "new-msg".into(),
                thread_id: "new".into(),
                internal_date: NOW + 1000,
                snippet: String::new(),
                subject: String::new(),
                from: String::new(),
                to: String::new(),
                cc: String::new(),
                date_header: String::new(),
                labels: vec!["INBOX".into()],
            }],
        )
        .unwrap();
    press(&mut s, "400t");
    assert_eq!(s.picker.unwrap().targets[0], original);
}

#[test]
fn older_hint_observes_committed_archive_before_its_own_event() {
    for threads in [5, 250] {
        let f = fixture_db(threads);
        let mut s = offline(&f);
        press(&mut s, "3j");
        let mut writer = Store::open(&f.path).unwrap();
        writer
            .apply_ops(
                1,
                &[mail_core::Op::Read {
                    thread: "t00000".into(),
                }],
            )
            .unwrap();
        writer
            .apply_ops(
                2,
                &[mail_core::Op::Archive {
                    thread: "t00003".into(),
                }],
            )
            .unwrap();

        // The archive committed before the UI drained the earlier read notification.
        s.patch_rows(&["t00000".into()]);
        assert_eq!(s.total, threads - 1);
        assert_eq!(s.selected.as_deref(), Some("t00004"));
        assert!(s.win.pos_of("t00003").is_none());
        press(&mut s, "k");
        assert_eq!(s.selected.as_deref(), Some("t00002"));
        s.patch_rows(&["t00003".into()]);
        assert_eq!(s.selected.as_deref(), Some("t00002"));
        assert_eq!(s.selected_index(), Some(2));
    }
}
